# routectl Configuration Reference

TOML configuration schema reference: every knob, how the layered
overlays merge, what's reserved.

> **In a hurry:** run `routectl init` (guided setup wizard), or copy
> [`examples/config.toml`](../examples/config.toml)
> for a full reference config -- it passes `routectl config check` as
> shipped, and its credentials are references you still have to supply
> (print one anytime with `routectl config example`). Then jump to
> [Getting started](#getting-started-provider--model--alias),
> [claude-code as a gateway
> client](#claude-code-as-a-gateway-client), or
> [PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) for upstream-specific
> tuning.

## Contents

**Basics**
- [Getting started: provider + model + alias](#getting-started-provider--model--alias)
- [Top-level shape](#top-level-shape)
- [Provider entries (`[providers.X]`)](#provider-entries-providersx)
- [Config schema version (`version`)](#config-schema-version-version)
- [Unknown keys](#unknown-keys)
- [Retired config keys](#retired-config-keys)
- [Editor autocomplete (JSON Schema)](#editor-autocomplete-json-schema)
- [Listener auth + routing](#listener-auth--routing)
- [Validating config](#validating-config)

**Providers**
- [Per-provider runtime gates](#per-provider-runtime-gates) (RPM, circuit breaker, timeouts) -
  [local refusals](#local-refusals)
- [Per-provider capability filter](#per-provider-capability-filter)
- [Gemini](#gemini-gemini-gemini-cloud-code) -
  [ChatGPT / Codex](#chatgpt--codex-provider) -
  [xAI (Grok)](#xai-grok-provider)
- Bedrock: [formats](#bedrock-formats-bedrock-invoke-bedrock-converse) -
  [beta-flag controls](#bedrock-and-anthropic-api-beta-flag-controls) -
  [body fields](#bedrock-body-fields) -
  [mantle Anthropic lane](#bedrock-mantle-anthropic-lane) -
  [mantle OpenAI lanes](#bedrock-mantle-openai-lanes) -
  [thinking turned off](#thinking-turned-off-on-an-openai-format-provider)
- anthropic-messages: [context_management](#context_management-anthropic-messages-only) -
  [forwarded credential](#forwarded-credential)

**Models and routing**
- [Model routing (`[aliases]`)](#model-routing-aliases)
- [Model directory (`[models]`)](#model-directory-models)
- [Per-model knobs](#per-model-knobs) (removed model keys, output ceiling)
- [history_reasoning](#history_reasoning-reasoning-echo-back)
- [Retry and fallback defaults](#retry-and-fallback-defaults)
- [Proactive context-window gate (`[window_gate]`)](#proactive-context-window-gate-window_gate)
- [Learned token-estimate correction](#learned-token-estimate-correction)
- [Pace placement on seat pools](#pace-placement-on-seat-pools)

**Caching and cost**
- [Prompt-cache auto-emission (`[cache]`)](#prompt-cache-auto-emission-cache)
- [Context reduction (`[reduction]`)](#context-reduction-reduction)
  ([kill switch + recovery](#kill-switch-reduction-enabled-is-the-live-off-switch))
- [Model prices (`[models.X.pricing]`)](#model-prices-modelsxpricing)
- [Refreshing the price table (`routectl prices refresh`)](#refreshing-the-price-table-routectl-prices-refresh)
- [Retired: `routectl catalog`](#retired-routectl-catalog)
- [Learned capability tempo (`[capability]`)](#learned-capability-tempo-capability)
- [Which OpenAI-format models drop sampling settings (`reasoning_dialect`)](#which-openai-format-models-drop-sampling-settings-reasoning_dialect)

**Operating the daemon**
- [Log knobs (environment only)](#log-knobs-environment-only)
- [Usage accounting (`[usage]`)](#usage-accounting-usage)
- [Live wire check](#live-wire-check)
- [Reading usage (`routectl usage`)](#reading-usage-routectl-usage)
- [Diagnostics (doctor / probe)](#diagnostics-routectl-doctor-and-routectl-provider-probe)
- [Inspecting a request offline (`prompt-size`)](#inspecting-a-request-offline-routectl-prompt-size)
- [Inspecting the effective config](#inspecting-the-effective-config-config-show---effective)
- [Editing config from the CLI](#editing-config-from-the-cli-config-set--config-unset)
- [Adding a provider (`provider add`)](#adding-a-provider-provider-add)
- [MITM front-proxy (`[mitm]`)](#mitm-front-proxy-mitm)

**Client integrations**
- [claude-code as a gateway client](#claude-code-as-a-gateway-client)

**Advanced: overlay merge internals**
- [Field-assignment table](#field-assignment-table)
- [header_extras merge](#header_extras-merge) /
  [payload_extras merge](#payload_extras-merge)
  ([client extras by dialect](#client-extras-follow-the-clients-dialect)) /
  [Conversation id sent upstream](#conversation-id-sent-upstream) /
  [Reserved-header buckets](#reserved-header-buckets)
- [Worked example: three-source anthropic-beta compose](#worked-example-three-source-anthropic-beta-compose)

## Getting started: provider + model + alias

Three blocks route your first request. A **provider** says how to
reach an upstream (transport + auth), a **model** names one upstream
model on that provider, and an **alias** maps the model string your
client sends to that model (or to a fallback chain of them):

```toml
version = 5           # config schema version; routectl refuses an older
                      # or versionless file (write a new one with
                      # `routectl init`)

[providers.anthropic-api-key]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "env://ANTHROPIC_API_KEY"
auth       = "x-api-key"

[models.heavy]
provider = "anthropic-api-key"
upstream = "claude-opus-5-6"

[aliases]
"claude-opus-*" = "heavy"
default = "heavy"     # catch-all for unmatched model strings
```

An alias key must differ from the model nickname it points at: alias
resolution walks keys through the alias table before reaching a model, so
`heavy = "heavy"` reads as a one-hop cycle and is refused.

The entry is named `anthropic-api-key`, not the bare family name
`anthropic`. A provider and a pool cannot share a name, and neither can a
pool and a model nickname. A model nickname may equal a provider name
only when the model uses that provider. An entry holding the plain family
name therefore makes `[pools.anthropic]` unnameable, and a later
`routectl login anthropic` then has nowhere to put a second subscription
account.

A provider entry writes its keys in one order: `format` (the API it
speaks), then exactly one of `base_url` or `cloud` (where requests go),
then `credential` (which secret) and `auth` (how it goes on the wire).
[Provider entries](#provider-entries-providersx) lists every value of
those keys, which keys apply to which format, and the rules an entry must
meet. `config check`, starting the router and a reload report the
problems they find together instead of stopping at the first: every
independent finding and every broken shape rule of a provider entry,
plus the first further refusal for that entry. Fixing that one can
reveal the next. A message names the provider and the key and never
prints the credential or the base URL.

Save as `~/.config/routectl/config.toml` (or
`$XDG_CONFIG_HOME/routectl/config.toml`) on every OS, including macOS, then
`routectl config check` and `routectl serve`. `XDG_CONFIG_HOME` is used only
when it is an absolute path, and the home folder is `HOME` when that is an
absolute path; an empty or relative value counts as unset. On Windows without
an absolute `HOME` that is `%USERPROFILE%\.config\routectl\config.toml`
unless `XDG_CONFIG_HOME` is an absolute path. When neither variable (nor
`USERPROFILE` on Windows) is an absolute path, there is no default config:
a command that reads it stops with `could not resolve an absolute config
folder; set HOME or pass --config`, and nothing under the working directory
is read. When neither `--config` nor `ROUTECTL_CONFIG` names the config and
the new `config.toml` is missing, routectl checks the old folders on every
OS, in order: `%APPDATA%\routectl` when `APPDATA` is an absolute path, then
`~/Library/Application Support/routectl` when `HOME` is an absolute path.
The first that holds a `config.toml` or cannot be inspected stops every
command that reads or writes the config until you move its files or pass
`--config` (or set `ROUTECTL_CONFIG`); `logout`, `refresh`, `whoami`,
`config example`, `prices refresh` and `doctor` still run, and `doctor`
lists the old folder. A `credential` is always a reference:
`env://VAR`, `file:///abs/path` (owner-only, 0600),
`oauth://<vendor>` (populated by `routectl login <vendor>`), an AWS
form, or `forwarded` (see
[Provider entries](#provider-entries-providersx)); inline `literal:`
values are rejected at parse and resolve. To add a
provider from the command line (with secret capture) use
`routectl provider add --format <format>` or
`routectl provider add --login <vendor>` (see
[Adding a provider](#adding-a-provider-provider-add)); the rest of this document is the full
reference for everything the wizard does not cover.

## Top-level shape

A routectl config is a single TOML file with the following top-level
sections:

```toml
version = 5           # config schema version; see "Config schema version"

[server]              # listener: host, port, body limit
[server.auth]         # listener auth tokens (when binding non-loopback)

[providers.X]         # one upstream: format, base_url or cloud,
[providers.Y]         # credential, auth, then tuning (see "Provider
                      # entries"); one block per upstream

[pools.X]             # a group of interchangeable provider entries (OAuth
                      # accounts) dispatch spreads across: members,
                      # seat_selection, accepts_new_logins, plus the
                      # five tuning keys its members inherit (see
                      # "Pool tuning keys"). Optional.

[models.X]            # per-model behavior: provider ref, upstream id,
                      # reasoning defaults, header/payload extras
[models.Y]            # one block per addressable model nickname

[aliases]             # wire-string -> model nickname routing
                      # one flat table, single value or list per key

[retry]               # workspace-wide retry + fallback policy

[cache]               # prompt-cache auto-emission policy
                      # (auto_emit_top_level_breakpoint,
                      # normalize_tools). Optional; both default on.

[reduction]           # dispatch-time context-reduction policy
                      # (enabled). Optional; default on.

[window_gate]         # proactive context-window gate switch
                      # (enabled). Optional; default off.

[capability]          # learned-capability policy: enabled,
                      # decay_hours, inferred_window_hours, essential,
                      # and [capability.overrides]. Optional.

[usage]               # usage-accounting subsystem: db_path,
                      # retention_days, and the background usage
                      # poll switch (poll). Optional.

[mitm]                # MITM front-proxy: local TLS-terminating
                      # listener fronting api.anthropic.com.
                      # Optional; presence gates the feature on
                      # (absence = zero proxy startup).
```

[`examples/config.toml`](../examples/config.toml) passes `routectl config
check` exactly as shipped, but it is NOT boot-ready: every credential in
it is a REFERENCE. An `env://` reference resolves once the named
environment variable is set, an `oauth://` reference once the matching
`routectl login` has run, and `aws://chain` through the AWS SDK default
credential chain (an unresolved ref is a warning, never an error). Copy
and edit; do not re-derive.

## Provider entries (`[providers.X]`)

Every `[providers.X]` entry answers the same questions with the same keys,
written in this order:

1. `format` -- the API the upstream speaks.
2. Exactly one of `base_url` (an explicit endpoint) or `cloud` (a cloud
   whose endpoint routectl derives).
3. `credential` -- the one credential reference.
4. `auth` -- how that credential goes on the wire.
5. Companions, only where the format needs them: `account_id_ref`,
   `cloud_project_id`.
6. Tuning keys, each optional with a default.

The four identity keys (`format`, the carrier, `credential`, `auth`) are
always written; nothing defaults them. An unknown key is refused (see
[Unknown keys](#unknown-keys)).

```toml
[providers.openrouter]
format     = "openai-chat"
base_url   = "https://openrouter.ai/api/v1"
credential = "env://OPENROUTER_API_KEY"
auth       = "bearer"

[providers.bedrock-east]
format     = "bedrock-converse"
cloud      = { name = "aws", region = "us-east-1" }
credential = "aws://profile/bedrock"
auth       = "aws-sigv4"
```

### `format`

| `format` | API | Carriers | `auth` values | Family token |
|---|---|---|---|---|
| `anthropic-messages` | Anthropic Messages | `base_url`; `cloud` (AWS Bedrock's managed Anthropic surface) | `base_url`: `x-api-key`, `bearer`; `cloud`: `bearer`, `aws-sigv4` | `anthropic-api` |
| `openai-chat` | OpenAI-compatible Chat Completions | `base_url`; `cloud` (Bedrock's managed OpenAI surface) | `base_url`: `bearer`; `cloud`: `bearer`, `aws-sigv4` | `openai-compat` |
| `openai-responses` | OpenAI Responses (the OpenAI API, or ChatGPT Codex on `chatgpt.com`) | `base_url`; `cloud` (Bedrock's managed OpenAI surface) | `base_url`: `bearer`; `cloud`: `bearer`, `aws-sigv4` | `openai-responses` |
| `bedrock-invoke` | AWS Bedrock InvokeModel (Anthropic Messages body) | `cloud` only | `bearer`, `aws-sigv4` | `bedrock` |
| `bedrock-converse` | AWS Bedrock Converse | `cloud` only | `bearer`, `aws-sigv4` | `bedrock` |
| `gemini` (under development, not ready to use) | Google Gemini `generateContent` with an API key | `base_url` only | `x-goog-api-key` | `gemini` |
| `gemini-cloud-code` (under development, not ready to use) | Gemini through the Cloud Code surface | `base_url` only | `bearer` | `gemini` |

A format with an `auth` value its carrier does not accept is refused,
naming the accepted values. A format over a carrier it does not list, or
whose provider is not compiled into the binary, is refused as not
available over that carrier in this build.

The family token is not a config key. It is the provider kind routectl
derives from `format` and stores with each usage row, learned capability,
calibration lane and price lookup, and it is what diagnostics print as
the provider `kind`. Several formats share one token. Learned capabilities
belong to the entry name and its token, so switching an entry between
`bedrock-invoke` and `bedrock-converse` keeps them, while a reload that
moves the entry to a format with another token drops them (the
`owner_sweep` line in [LOGGING.md](LOGGING.md)). Usage rows keep the
token they were written with.

**Formats that are not ready.** `gemini` and `gemini-cloud-code` are
under development, not ready to use: the config accepts them and
requests route to them, but neither has been validated against its live
upstream. The managed xAI login on `openai-chat` (see
[xAI (Grok) provider](#xai-grok-provider)) is under development, not
ready to use, for the same reason: it parses and routes, but has not been
validated against its live upstream for this release.

### `base_url` and `cloud`

Set exactly one; both or neither is refused.

`base_url` is a plain http(s) URL: a host and an optional path prefix
(a trailing `/` is fine), with no `user@` userinfo, no `?query` and no
`#fragment`. Request paths are appended to it. Write it in its
canonical form, the same text the client dials:

- no whitespace before or after the URL, inside the quotes;
- printable ASCII only: no spaces, tabs, backslashes or non-ASCII
  letters (give an internationalized host in its `xn--` form);
- no explicit default port (`:443` on https, `:80` on http);
- no `.` or `..` path segments, and no percent-escapes in the host.

Beyond one trailing `/`, only the letter case of the scheme and host may
differ from what is dialed. It must be `https://`, or `http://` on a
loopback host only (see
[`base_url` scheme requirement](#field-assignment-table)). No format has a
default: write the endpoint even for the vendor's public API.

`cloud` names a cloud by `name` plus that cloud's location keys, and
routectl derives the endpoint host and the signing scope from them. The
one cloud this build accepts is `aws`, located by `region`:

```toml
[providers.bedrock-west]
format     = "bedrock-invoke"
cloud      = { name = "aws", region = "us-west-2" }
credential = "aws://chain"
auth       = "aws-sigv4"
```

`region` must be a canonical AWS region (see
[AWS region values](#aws-region-values)). For `bedrock-invoke` and
`bedrock-converse` the endpoint is Bedrock runtime; for the other three
formats it is Bedrock's managed surface (see
[Bedrock mantle Anthropic lane](#bedrock-mantle-anthropic-lane) and
[Bedrock mantle OpenAI lanes](#bedrock-mantle-openai-lanes)).

Other clouds are planned as further `name` values, each with its own
location keys (not settled yet). They are NOT supported: this build
refuses any `name` other than `aws`, so the shapes below show the
direction only and are not config to copy:

```text
# Not supported yet; refused at load.
cloud = { name = "google-vertex", <Vertex location keys> }
cloud = { name = "azure", <Azure location keys> }
```

### `credential`

One string, always a reference, never the secret itself:

| Value | Meaning |
|---|---|
| `env://VAR` | The value of an environment variable. |
| `file:///abs/path` | The contents of a file (refused on Unix unless owner-only, `chmod 600`). |
| `oauth://<vendor>` or `oauth://<vendor>#<label>` | A routectl-managed login stored by `routectl login <vendor> [--label <label>]`. The bare form is the vendor's default seat; `#<label>` picks one labeled seat. |
| `aws://profile/<name>` | A named profile from the shared AWS config. |
| `aws://chain` | The AWS SDK default credential chain (environment, profile, SSO, container and instance roles). |
| `forwarded` | The client's own credential, passed through (see [Forwarded credential](#forwarded-credential)). |

`literal:` values are refused, and so is an `oauth://` reference to a
vendor routectl does not know. An AWS access key pair goes in a profile or
the environment and is reached through `aws://profile/<name>` or
`aws://chain`. A Bedrock API key is an ordinary `env://` or `file://`
reference with `auth = "bearer"`.

### `auth`

| Value | On the wire |
|---|---|
| `x-api-key` | `x-api-key: <credential>` |
| `bearer` | `Authorization: Bearer <credential>` |
| `x-goog-api-key` | `x-goog-api-key: <credential>` |
| `aws-sigv4` | AWS SigV4 request signing with the `aws://` credential |

### Rules an entry must meet

Each rule is checked before any credential is read, at `config check`,
daemon start, hot reload and on every config edit. A refusal names the
provider and the keys, never the base URL or the credential.

- `aws-sigv4` is used exactly when the credential is `aws://profile/<name>`
  or `aws://chain`.
- `forwarded` is accepted only with `format = "anthropic-messages"`,
  `auth = "bearer"` and an https `base_url` whose host is exactly
  `api.anthropic.com`, with no userinfo and no explicit non-default port.
- `gemini-cloud-code` (under development, not ready to use) takes only a
  managed `oauth://antigravity[#label]` login.
- A managed `oauth://<vendor>` login is accepted only on its vendor's own
  lane: the vendor's format, `auth = "bearer"`, and an https `base_url` on
  one of the vendor's first-party hosts with no userinfo and no explicit
  non-default port (see
  "Managed token host containment" under
  [Why route claude-code through routectl](#why-route-claude-code-through-routectl)).
  The same check covers `account_id_ref`.
- A key that applies to one format only (table below) is refused on any
  other format, even when written as `false`, an empty string or an empty
  list.
- `base_url` is a plain URL as described above.

**Client identity.** routectl presents a vendor's generated client
identity (the Claude Code header pack, user agent, session ids and body
cloak for Anthropic; the codex CLI headers and ids for Codex; the
Antigravity identity for Cloud Code) only when the entry's `credential`
is that vendor's managed login (`oauth://anthropic`, `oauth://codex` or
`oauth://antigravity`, any label) AND the entry is the vendor's own lane
as defined above. An API key or a pasted token in `env://` or `file://`
never gets one, even on the vendor's host, and neither does the managed
xAI login. Set `user_agent` or `header_extras` yourself where such an
upstream needs them.

### Companions

- `account_id_ref` (`openai-responses` only) -- a reference to the
  ChatGPT account id, for a `base_url` on the Codex host. Optional with an
  `oauth://codex` login (read from the login), required with a static
  credential there, refused anywhere else. An `oauth://codex#<label>`
  reference reads the account id recorded for that seat at login. An
  `oauth://` reference to a vendor routectl does not know is refused. See
  [ChatGPT / Codex provider](#chatgpt--codex-provider).
- `cloud_project_id` (`gemini-cloud-code` only, a format that is under
  development, not ready to use): the Cloud Code project id. See
  [Gemini](#gemini-gemini-gemini-cloud-code).

### Which keys apply to which format

| Key | Formats |
|---|---|
| `anthropic_version`, `forward_client_headers`, `context_management`, `cloak_mode`, `cloak_strict_mode` | `anthropic-messages` |
| `codex_version`, `account_id_ref` | `openai-responses` |
| `cloud_project_id` | `gemini-cloud-code` (under development, not ready to use) |
| `header_extras`, `payload_extras`, `user_agent`, `cache_capability`, `reduction_enabled`, `circuit_failures`, `circuit_cooldown_ms`, `rpm_limit`, `request_timeout_ms`, `stream_first_byte_timeout_ms` | every format |

Each key is described in its own section: `anthropic_version` defaults
to `2023-06-01` (see [Field-assignment table](#field-assignment-table));
`forward_client_headers` and the cloak keys under
[claude-code as a gateway client](#claude-code-as-a-gateway-client);
[context_management](#context_management-anthropic-messages-only);
[`codex_version`](#codex_version-client-identity-override);
[header_extras](#header_extras-merge) and
[payload_extras](#payload_extras-merge);
[`cache_capability`](#per-provider-capability-cache_capability);
[`reduction_enabled`](#per-provider-switch-reduction_enabled); the five
runtime keys under [Per-provider runtime gates](#per-provider-runtime-gates).

## Config schema version (`version`)

```toml
version = 5
```

- **`version`** (u32, required): the config schema version this file is
  written against. The current version is `5` (`CURRENT_CONFIG_VERSION` in
  `crates/routectl-router/src/config/validate.rs`), and it is the only
  version this build reads.

The version is checked in a preflight that reads the key straight off the
raw TOML text, BEFORE the typed deserialize runs, so a file written for
another schema is refused by its version instead of surfacing as a
confusing `unknown field` error. Three verdicts fail closed:

- **Too old** (`version` below 5):

  ```text
  config version 4 is no longer supported; v5 required. Move the old file aside, run `routectl init` to write a new one, and see https://github.com/meepolabs/routectl/blob/v<version>/docs/CONFIGURATION.md#config-schema-version-version for the current schema. Nothing was written.
  ```

- **Missing** (no `version` key at all, which is every config written for
  routectl v0.9.0 or earlier):

  ```text
  config version missing; v5 required. Move the old file aside, run `routectl init` to write a new one, and see https://github.com/meepolabs/routectl/blob/v<version>/docs/CONFIGURATION.md#config-schema-version-version for the current schema. Nothing was written.
  ```

`<version>` is the version of the binary that printed the message, so the
link opens this page as it was in that release.

- **Too new** (`version` above what this build supports): load fails
  naming a binary upgrade, so a config written by a newer routectl is
  never partially interpreted by an older one.

The same preflight runs at every entry point that reads the file:
`serve`, `config check`, `doctor` (its `version` section FAILs with the
same remediation), `init`, and every config edit (`config set` /
`config unset`, `provider add`, the `routectl login` config offer). It
never writes to the file, and there is no command that rewrites an older
file to the current schema. `version` is hot-reloadable: a live swap to a
file the preflight refuses is REJECTED with a WARN
(`config reload failed; keeping previous config`) and the running router
keeps serving the config it already loaded.

The preflight only ever speaks about the `version` key. TOML that does not
parse at all, or a `version` that is present but is not a plain
non-negative integer, falls through to the normal typed deserialize so the
precise syntax or type error is the one reported.

**Replacing an older config.** Move the refused file aside (keep it as a
reference), run `routectl init` to write a version 5 file, then carry your
settings over by hand using this reference. `init` refuses to edit a file
it cannot load, which is why the old file has to move first. What each
schema version retired, and where its replacement lives:

- **v1 -> v2:** the `[cache_pricing]` table; set a model's prices under
  `[models.X.pricing]` (see [Retired config keys](#retired-config-keys)).
- **v2 -> v3:** the raw-status retry allow/deny escape hatch; use
  per-class policy (see
  [Same-target retry counts](#same-target-retry-counts-retryclasses)).
- **v3 -> v4:** a bare `oauth://<provider>` ref means the default seat
  alone, and the provider-level `seat_selection` moves onto a
  `[pools.<name>]` block (see
  [Version 4 makes pools explicit](#version-4-makes-pools-explicit)).
- **v4 -> v5:** the capability lists; use `[capability.overrides]` and
  pass-through (see
  [Version 5 retires the capability lists](#version-5-retires-the-capability-lists)).

**Upgrading and rolling back a running daemon.** The binary and the file
move together: this build refuses the old file, and an older build may
not read the new one. Move the old file aside, install the new binary,
write the new file with `routectl init`, then restart the daemon onto the
new binary. Until that restart, a daemon still running the old binary
never sees a valid swap from this procedure: a hot reload that fails
keeps the config it already loaded. Rolling back means restoring the old
file together with the previous binary; swapping the binary back alone
leaves it facing a file it may refuse.

### Version 5 retires the capability lists

Config version 5 removes every per-provider and per-model capability
list. What they did is now covered by `[capability.overrides]`, by
pass-through, or by the router's own learned and seeded verdicts:

| Retired key | What replaces it |
| --- | --- |
| `[providers.X] unsupported_features` | `[capability.overrides.<provider>] unsupported` |
| `[models.X] unsupported_features` | `[capability.overrides."<provider>:<nickname>"] unsupported` |
| `[providers.X] allowed_betas` (anthropic-api) | nothing: client betas pass through, minus the flags the router withholds from the lane |
| `[bedrock] allowed_betas` | nothing: client betas pass through, minus the flags the router withholds from the lane |
| `[bedrock] allowed_body_fields` | nothing: every body field passes through except `mcp_servers` and an orphan `tool_choice` |
| `[bedrock]` table | nothing: it held only the two lists above |

When carrying an older file's lists over by hand:

- An `unsupported_features` list becomes
  `[capability.overrides.<spec>].unsupported`, where `<spec>` is the
  provider name for a provider list and `"<provider>:<nickname>"` for a
  model list.
- An allowlist names what may be sent; it does not convert into the list
  of what must not be, so decide per flag. Dropping a beta list accepts
  pass-through: client betas are forwarded except the ones the router
  withholds from the lane. For a beta that must never be sent, write a
  `[capability.overrides]` entry like the one after this list.
- A body-field list has no successor; leave it out.

This entry keeps one beta from ever being sent to the provider named
`bedrock-west`:

```toml
[capability.overrides.bedrock-west]
unsupported = ["beta:context-1m-2025-08-07"]
```

A version 5 file that still carries one of these keys is refused at load;
see [Retired config keys](#retired-config-keys) for the message and the
full list.

## Unknown keys

Every table with a fixed set of keys refuses a key it does not define, at
`config check`, at startup, at hot reload (the running router keeps serving
its previous config) and on every config edit. That covers the top level,
`[server]`, `[server.auth]`, `[providers.X]` with its `cloud` and
`cache_capability` tables, `[pools.X]`, `[models.X]` and its `pricing`
table, `[retry]`, `[usage]`, `[cache]`, `[reduction]`, `[capability]`, each
`[capability.overrides.X]`, `[window_gate]` and `[mitm]`. The refusal names
the key and its table, never the value:

```text
unknown key `max_atempts` in `[retry]`
```

The key is shown only when it is made of lower-case letters and `_` and is
at most 40 characters long, or when it is exactly a name the config defines
elsewhere, such as `cache_write_5m_per_mtok` or `server-error`. Any other key
reads `unknown key (name withheld)`, still with its table and line number,
because it could be a secret pasted in the wrong place. An entry name in the
table path that is not a bare key is shown as `<quoted name>`, as in
[Retired config keys](#retired-config-keys).

An error about a value of the wrong type gives the line and column and follows
the same rule for the key on that line: it names the key when every dotted part
can be shown. Otherwise it says that the key is not shown:

```text
value rejected (type/value mismatch) in table `aliases`; the key is not shown, in case it is a secret
```

When the line holds no key, such as a plain array value on its own line, the
message ends before the `;`. In both cases the table is named when the value
stands in one, without any name you chose; a value at the top level has none.
A table given where a setting takes one word from a fixed list, such as
`format = {}`, gets a shorter message, for some only the line and column.

Some tables take names you choose, so a misspelling there is not caught as an
unknown key:

- `payload_extras`, on a provider or a model: any key and any value.
- `header_extras`, on a provider or a model: any header name, with a string
  value.
- Entry names: aliases, and the `X` in `[providers.X]`, `[models.X]`,
  `[pools.X]` and `[capability.overrides.X]`. A name that refers to another
  entry is still checked.

Two maps restrict their names. A key of `[retry.classes]` must be one of the
failure classes in
[Same-target retry counts](#same-target-retry-counts-retryclasses), and a key
of `[models.X.pricing] cache_write_per_mtok` must be a duration such as
`"30m"`.

A key that this release retired gets the message in the next section instead.

## Retired config keys

A config that still carries a retired key is refused at load, hot reload
(the running router keeps serving), `config check`, `doctor` and every
config edit, before the typed parse. One refusal lists every retired key
in the file, sorted by key path, one line each:

```text
`models.gpt.effort_levels` is retired: refused effort levels are learned per lane; delete it
```

Only the key path is shown, never its value. An entry name that is not a
bare key (letters, digits, `_` and `-`) is shown as `<quoted name>`,
since a quoted name can hold any text. `config set` on a retired
key, or on a path under a retired table, prints the same line. Delete the
keys by hand; nothing converts them. A key is written as its dotted path:
`bedrock` is the whole `[bedrock]` table, and `<name>` stands for any
entry name, so `models.<name>.effort_levels` is `effort_levels` in any
`[models.X]` block. A key retired only for one value is listed in the
table below with that value (`` `<path> = "<value>"` ``); any other value
stays valid, and the refusal still shows only the key path. Some rows
name the `gemini` and `gemini-cloud-code` formats, which are under
development, not ready to use.

| Retired key | What replaces it |
| --- | --- |
| `bedrock` | nothing replaces it: client betas and body fields pass through, minus what the router withholds from the lane |
| `cache.k_gated_emission` | nothing replaces it: automatic cache markers no longer depend on measured reuse |
| `cache_pricing` | set prices under `[models.X.pricing]` |
| `calibration` | the learned token-estimate correction always applies |
| `capability.staleness_hint_days` | diagnostics use a fixed 14-day hint |
| `fidelity` | prefix-impacting pre-flight repair is never admitted; class and quorum are fixed |
| `log` | set ROUTECTL_TRACE_HEADERS / ROUTECTL_TRACE_BODY_BYTES / ROUTECTL_LOG_REDACT_PROMPTS in the environment |
| `mitm.credential_source` | a forwarded credential is a per-provider choice: add `[providers.anthropic-forwarded]` with `format = "anthropic-messages"`, `base_url = "https://api.anthropic.com"`, `credential = "forwarded"` and `auth = "bearer"` |
| `mitm.mitm_host` | pinned to https://api.anthropic.com |
| `mitm.tested_cc_version` | routectl pins the Claude Code version it mints; nothing replaces the check |
| `mitm.upstream_origin` | pinned to https://api.anthropic.com |
| `models.<name>.additional_request_fields` | use payload_extras |
| `models.<name>.effort_levels` | refused effort levels are learned per lane |
| `models.<name>.max_thinking_budget` | client thinking budgets are forwarded |
| `models.<name>.reported_model` | the response model field echoes the requested model |
| `models.<name>.selectable` | delete the block or comment it out |
| `models.<name>.supports_adaptive_thinking` | client thinking is forwarded; effort alone adds no thinking |
| `models.<name>.unsupported_features` | use `[capability.overrides."<provider>:<nickname>"] unsupported` |
| `models.<name>.visible_routectl_provider` | responses carry no provider field |
| `pools.<name>.seat_selection = "round-robin"` | use sticky-least-loaded |
| `providers.<name>.allowed_betas` | nothing replaces it: client betas pass through, minus the flags the router withholds from the lane |
| `providers.<name>.anthropic_beta` | pin the flag in header_extras "anthropic-beta" |
| `providers.<name>.api_key_ref` | write the reference as `credential` |
| `providers.<name>.api_shape` | the Bedrock API is the format: `invoke` (the default) is `format = "bedrock-invoke"`, `converse` is `format = "bedrock-converse"` |
| `providers.<name>.auth_kind` | set `auth`: `api-key` is `x-api-key` on `anthropic-messages` over `base_url` and `bearer` everywhere else; `oauth-bearer` and `chatgpt-oauth` are `bearer`; `bedrock-mantle` is `cloud = { name = "aws", region = "<region>" }` with `auth = "bearer"` for a key or `auth = "aws-sigv4"` for an `aws://` credential |
| `providers.<name>.auth_mode` | set `format`: `api-key` is `format = "gemini"` with `auth = "x-goog-api-key"`, `cloud-code` is `format = "gemini-cloud-code"` with `auth = "bearer"` and `credential = "oauth://antigravity[#label]"` |
| `providers.<name>.auto_emit_per_block_breakpoints` | use the global [cache] auto_emit_top_level_breakpoint switch |
| `providers.<name>.auto_emit_top_level_breakpoint` | use the global [cache] auto_emit_top_level_breakpoint switch |
| `providers.<name>.bedrock_mantle` | set `cloud = { name = "aws", region = "<region>" }` in place of `base_url`; a `bearer-key` `key_ref` becomes `credential` with `auth = "bearer"`, a profile is `credential = "aws://profile/<name>"` and the default chain `credential = "aws://chain"`, both with `auth = "aws-sigv4"` |
| `providers.<name>.class_overrides` | per-class retry counts live in `[retry.classes]`; a status keeps its built-in class |
| `providers.<name>.cloak` | set `cloak_mode` and `cloak_strict_mode` on the entry itself |
| `providers.<name>.cloak_sensitive_words` | the sensitive-word scanner is removed; nothing replaces it |
| `providers.<name>.cloak_tool_rename` | tool names are normalized to mcp__ only |
| `providers.<name>.credential_source` | `forwarded` is `credential = "forwarded"` with `auth = "bearer"` on `format = "anthropic-messages"` and `base_url = "https://api.anthropic.com"`; `own` is the entry's own `credential` |
| `providers.<name>.creds` | write one `credential`: a `bearer-key` `key_ref` with `auth = "bearer"`, or `aws://profile/<name>` or `aws://chain` with `auth = "aws-sigv4"`; static key pairs move to a profile or the environment (read by `aws://chain`) |
| `providers.<name>.kind` | set `format` and `auth`: `anthropic-api` is `anthropic-messages` with `x-api-key` (`bearer` for an `oauth://` login or over `cloud`), `openai-compat` is `openai-chat` with `bearer`, `openai-responses` stays and takes `bearer`, `gemini` is `gemini` with `x-goog-api-key` (`auth_mode = "cloud-code"`: `gemini-cloud-code` with `bearer`), `bedrock` is `bedrock-invoke` (`api_shape = "converse"`: `bedrock-converse`) over `cloud` with `aws-sigv4` for an `aws://` credential or `bearer` for a key |
| `providers.<name>.max_thinking_entry_bytes` | the thinking-cache entry cap is fixed at 1 MiB |
| `providers.<name>.region` | set `cloud = { name = "aws", region = "<region>" }` |
| `providers.<name>.seat_selection` | set `seat_selection` on the `[pools.<name>]` block that groups the accounts |
| `providers.<name>.unsupported_features` | use `[capability.overrides.<provider>] unsupported` |
| `registry` | set prices under `[models.X.pricing]` |
| `retry.classes.<name>.fallback` | chains and pools fall back; an unknown failure stays terminal |
| `retry.classes.<name>.retry` | write the count as `[retry.classes] <class> = <n>` |
| `retry.retry_allowlist` | per-class retry counts live in `[retry.classes]`; write `[retry.classes] <class> = <n>` |
| `retry.retry_denylist` | per-class retry counts live in `[retry.classes]`; write `[retry.classes] <class> = <n>` |
| `retry.retry_on_429` | set `[retry.classes] rate-limited = <n>` |
| `retry.retry_on_5xx` | set `[retry.classes] server-error = <n>` and `overloaded = <n>` |
| `retry.retry_on_network` | set `[retry.classes] timeout = <n>` and `network-error = <n>` |
| `seat_quota` | pace placement always applies on sticky-least-loaded pools |
| `server.allow_disable_fallbacks` | the x-routectl-disable-fallbacks header is always honored |
| `server.strict_translation` | lossy seams forward and count |
| `trim` | nothing replaces it: the advisory trim is removed |
| `usage.enabled` | usage recording is always on |
| `wire_check` | sampling is fixed: first 8 per lane and version, then 1 in 100; 24 h status window; set ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN in the environment to change the 1-in-100 rate |

The one value the retired `wire_check` table set that can still change is
the 1-in-100 rate: `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN` in the environment
that launches `routectl serve` (a whole number from 1 up; see
[Live wire check](#live-wire-check)).

## Editor autocomplete (JSON Schema)

routectl commits a JSON Schema for the `config.toml` surface at
[`routectl.schema.json`](../routectl.schema.json) in the repo root. Point
a schema-aware TOML editor at it for field completion, hover
descriptions, and type checking as you edit. routectl does not test any
editor extension; what follows is how the Even Better TOML VS Code
extension is set up at the time of writing. Either add a first-line
directive to the config file itself:

```toml
#:schema ./routectl.schema.json
```

or map the file to the schema in your editor settings
(`evenBetterToml.schema.associations`).

The schema is generated from routectl's own config types (`cargo run
--bin gen_schema` regenerates it). A test in `cargo test -p
routectl-router`, compiled only when the `bedrock`, `openai-responses`
and `gemini` features are all on (the default), fails when the committed
file differs from what those types generate. `cargo build` does not run
that test.
Its root carries an `x-routectl-config-version` marker naming the config
schema version it was generated against. The schema does NOT pin the
`version` field to a single value, so an editor will not flag an older
`version`; the load-time preflight is what refuses it (see
[Config schema version](#config-schema-version-version)).

## Listener auth + routing

```toml
[server]
host = "127.0.0.1"
port = 8787
max_body_bytes = 33554432       # 32 MiB default; larger bodies are rejected with HTTP 413

[server.auth]
tokens = ["env://ROUTECTL_LISTENER_TOKEN", "file:///etc/routectl/listener-token"]

# Unified [aliases] table: wire-string -> model nickname.
# Suffix-globs (`*`) collapse per-version sprawl. Single-string
# values are one-entry chains; list values are fallback chains.
# `default = "..."` is a special key for the catch-all.
[aliases]
"claude-opus-*"   = "heavy"
"claude-sonnet-*" = "default"
"claude-haiku-*"  = "fast"
default           = "default"

# Alternative: client sets `x-routectl-alias: heavy` and the model
# field is ignored. Header always wins over the aliases map.
```

`tokens` entries are secret-refs (`env://`, `file://`) resolved at
startup. An `oauth://` ref to a vendor routectl does not know is refused at
`config check`, startup, reload and every config edit, by the entry's
position, counted from 1. An inline `literal:` ref is refused when the
listener starts.
The error recommends `--api-key-stdin`, the hidden prompt, or
`env://VAR`; it does not name `file://`. Bind non-loopback only
with `--unsafe-public` on the CLI.

On a non-loopback bind, routectl refuses to start unless at least one
`[server.auth].tokens` entry is configured. The startup error names
the bind address:

```text
refusing to serve on public bind `<addr>` without [server.auth].tokens; configure listener auth before exposing routectl on a non-loopback address
```

Loopback binds (127.x.x.x, ::1, ::ffff:127.0.0.1) are exempt so the
default local-dev workflow requires no auth.

With no listener token, the `/v1/*` routes serve only a request that
names `localhost`, `127.0.0.1` or `[::1]` (on any port) in its `Host`
header and in its request target.
A request naming any other host gets HTTP 403 and never reaches a
provider. This stops a web page in your browser that points its own
site name at `127.0.0.1` from using your accounts. A harness that
reaches routectl through another name (a LAN host name, a container
name, an `/etc/hosts` alias, a forwarding proxy) gets the same 403. Point
it at `http://127.0.0.1:8787`, or set `[server.auth].tokens` and give the
harness the token: with a token configured, the token decides and
`/v1/*` does not check the host. An SSH tunnel to a loopback-bound
routectl keeps working when the harness names `localhost`, `127.0.0.1`
or `[::1]`.

The 403 body is the route's API format error, type `permission_error`,
on `/v1/messages` and `/v1/messages/count_tokens`:

```json
{"type": "error", "error": {"type": "permission_error", "message": "this request names a host other than localhost, 127.0.0.1 or [::1], which routectl refuses when no listener token is configured; connect through one of those names or set [server.auth].tokens"}}
```

and on `/v1/chat/completions`, `/v1/responses` and `/v1/models`:

```json
{"error": {"type": "permission_error", "message": "this request names a host other than localhost, 127.0.0.1 or [::1], which routectl refuses when no listener token is configured; connect through one of those names or set [server.auth].tokens"}}
```

`serve` says at start which mode it runs in: `listener auth off; /v1
serves only requests naming localhost, 127.0.0.1 or [::1]` with no token,
`listener auth enabled` with one. Each refusal is counted, and a sample
is logged as a WARN with `surface="ingress"`; see
[LOGGING.md](LOGGING.md#rejected-authority-claims-anti-dns-rebinding).

**Incompatible with the `[mitm]` Remote Control feature:** Remote
Control is under development, not ready to use. Enabling
`[server.auth].tokens` alongside `[mitm]` breaks Remote Control. The
MITM proxy re-injects the Anthropic inference request into routectl's
own listener carrying the client's claude.ai session token, verbatim,
as `Authorization` -- listener auth would reject that token since it
is not one of the configured `[server.auth]` tokens. See
[REMOTE-CONTROL.md](REMOTE-CONTROL.md) "Limitation: Remote Control
requires listener auth OFF".

### Request routes

routectl exposes three ingress dialects, all behind listener auth (and
the `max_body_bytes` cap):

- `POST /v1/chat/completions` -- OpenAI Chat Completions requests.
- `POST /v1/messages` (+ `POST /v1/messages/count_tokens`) -- Anthropic
  Messages requests.
  - `thinking.display` -> **forwarded verbatim**. routectl holds no
    allowlist of values, so a value a newer client sends (`"updates"`,
    say, beside `"summarized"` and `"omitted"`) is not refused locally:
    any string value reaches the wire unchanged and upstream rules on it,
    with one **DEBUG** line when the value is one routectl does not model
    canonically. A NON-string `display` is still a **local HTTP 400**
    (`invalid_request_error`), since the carrier that preserves the
    literal is a string and there is no shape to forward. An absent
    `display` key stays absent on the wire -- routectl never injects a
    default, since Anthropic's own default is model-dependent. See
    [WIRE-GOTCHAS.md](WIRE-GOTCHAS.md) for the wire-shape quirks under a
    suppressing value and [PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) for how
    Bedrock Converse forwards it (including the beta `"updates"` needs).
- `POST /v1/responses` -- OpenAI Responses API requests (the shape a
  Codex client sends). routectl is stateless, so the Responses
  server-side conversation state is handled deterministically:
  - `previous_response_id` -> **HTTP 400** (`invalid_request_error`).
    The reference points at a prior turn routectl never stored;
    answering anyway would be a silent wrong answer. Configure the
    client to send the full conversation `input` each turn.
  - `conversation` (any non-null value) -> **HTTP 400**
    (`invalid_request_error`), for the same reason: it names a
    conversation routectl never stored.
  - `background: true` -> **HTTP 400** (`invalid_request_error`). It asks
    the server to keep the response for later retrieval, which a
    stateless proxy cannot do. `background: false` or absent is accepted.
  - The 400 message names the member it refused (the first of
    `previous_response_id`, `conversation`, `background` the request
    sets) and asks the client to send the full conversation instead.
  - `store: true` without a `previous_response_id` -> **accepted**. The
    current turn is self-contained so the answer is correct; the
    persistence intent is ignored and logged at WARN once per process (a
    later retrieval-by-id against this stateless proxy will find nothing).
  - `store: false` / absent -> normal stateless path.

On every inference route (including `count_tokens`), a transcript whose
tool calls and tool results carry ids but are not correctly paired is
**forwarded unchanged** to the target. Each tool call must be answered by
exactly one result, matched on its id, in the result turns that follow it
before the next non-result turn or the end of the request; parallel
results may arrive in any order. A tool result with an empty or absent
id that follows a tool call turn is mispaired the same way, since it
cannot name the call it answers. Among the provider formats only Gemini
(under development, not ready to use), whose
translation needs each result's call, refuses such a pairing defect
locally (`tool-pairing`) and the chain moves to the next target; when no
other target remains the client gets a **local HTTP 400**
(`invalid_request_error` on the Anthropic envelope, `validation_error` on
the OpenAI one) naming the defect class and the offending message index,
never a tool id or tool content. Separately, an `anthropic-messages` or
`bedrock-invoke` entry refuses locally (`tool-call-id-missing`) a tool
result turn whose tool-call id is missing or empty (for example an OpenAI
`role: tool` message or a Responses `function_call_output`), since it
builds that result's block from the id, and the chain likewise moves on. A
`tool_result` block a client sends on `/v1/messages` is relayed as is, so
an empty or absent `tool_use_id` there reaches the upstream. Either way,
when the id-less result follows a tool call turn, the pairing defect is
recorded as well. An
upstream 400 or 422 answering a mispaired transcript is scoped like any
other native 400 or 422 (see [Same-target retry counts](#same-target-retry-counts-retryclasses)):
it is not retried on the same target, and the endpoint (or, when the
rejection names a model limit, the model) is excluded for the rest of
the request. Where the request may fall back (a completion or stream
whose failure class falls back, and fallback not disabled by a truthy
`x-routectl-disable-fallbacks` header) the walk moves on to a remaining target the exclusion does not
cover; otherwise this error is returned at once. A walk that runs out of
targets returns the error the exhausted-chain ranking chooses (see
[Same-target retry counts](#same-target-retry-counts-retryclasses)), which
may be an earlier one. It is not field-repaired and teaches no
learned capability. The one exception, on completions and streams only:
when the rejection names a change routectl itself made to the request,
routectl undoes that change and retries the same target: once for an
auto-placed cache marker, and once for each `payload_extras` setting, as far as
the request's limit on repairs allows. routectl does not repair a malformed
transcript by synthesizing or dropping turns.

`GET /v1/models` lists every exact `[aliases]` key and every `[models]`
nickname, each once. It leaves out the `default` key and every key that
contains `*`, since a client cannot select those. `GET /health` is the
only route outside the auth layer (so liveness probes work under
`--unsafe-public`).

Each `/v1/models` entry also carries `context_length` -- the id's
resolved target's [`context_window`](#context-window-and-output-ceiling),
the same figure the proactive window gate acts on, so a client and the
router never disagree about a model's window. For a chain alias it is
the FIRST configured target's window. The field is OMITTED (never
`null`, never `0`) when that target sets no `context_window`, and when
that target's credential is an `oauth://` login routectl does not
currently report as activated.

One case returns a different list: with a `credential = "forwarded"`
provider configured, a `/v1/models` request that arrives through the
`[mitm]` front-proxy carrying the client's own credential is passed to
the upstream, and the upstream's model list is returned in place of the
local one. When that upstream call fails, the local list is returned.

**`max_body_bytes`** (u32, default 33554432 -- 32 MiB)

Caps the inbound HTTP body size on every route behind listener auth:
`/v1/chat/completions`, `/v1/messages`, `/v1/messages/count_tokens`,
`/v1/responses`, `/v1/models` and `/control/capability/purge`. Bodies exceeding the limit are rejected by
axum's `DefaultBodyLimit` layer before routectl parses them; the client
receives HTTP 413 Payload Too Large with a dialect-correct error
envelope. The pre-v0.8 hardcoded ceiling was 4 MiB, which was too tight
for live-traffic sessions carrying large multi-turn or multimodal
payloads. Changing this knob takes effect only after a restart (the
`DefaultBodyLimit` layer is wired at server startup, not per-reload).
A value of `0` is refused at load; omit the key for the 32 MiB default.

```toml
[server]
max_body_bytes = 67108864   # 64 MiB -- raise for multimodal or long-history sessions
```

**`x-routectl-disable-fallbacks` request header**

A client may send `x-routectl-disable-fallbacks: 1` (also accepts `true`
or `yes`) to pin a single request to the first provider in the alias
chain with no fallback. This is useful for testing and per-provider
triage. The header is always honored; no config key turns it off. The
`x-routectl-alias` header (model routing) is separate.

## Model routing (`[aliases]`)

`[aliases]` is one flat table mapping the wire `model` string a client
sends to a `[models.X]` nickname, or to an ordered fallback chain of
nicknames. A single string is a one-entry chain; a list is a chain walked
in order.

```toml
[aliases]
"claude-opus-*"   = "heavy"                 # suffix-glob key
"claude-haiku-*"  = ["fast", "fast-backup"] # fallback chain
"gpt-4o"          = "compat-4o"             # exact key
default           = "heavy"                 # catch-all
```

**Key grammar.** A key is either an exact string or a prefix followed by a
single trailing `*`. Anything else is rejected at `config check`: a bare
`"*"` (use `default` instead), an embedded asterisk (`"foo-*-bar"`), and
multiple asterisks are all errors naming the offending key verbatim.

**Resolution order** for an incoming wire model:

1. exact key in `[aliases]`
2. longest-prefix suffix-glob key
3. direct `[models.X]` nickname (the wire model IS a nickname)
4. the `default` key
5. otherwise an unknown-alias error

**Shadowing:** when a string is both an alias key and a model nickname,
the ALIAS wins -- that is what lets an operator put a fallback chain
behind an existing nickname (`foo = ["foo-primary", "foo-backup"]`). Glob
keys shadow direct nicknames too. The `default` catch-all is consulted
LAST, after a direct-nickname hit, so a known nickname is never captured
by the default.

**Chain entries may themselves be alias keys.** They expand inline,
depth-first, preserving the operator's stated order: with
`A = ["B", "C"]` and `B = ["X", "Y"]`, `A` resolves to `[X, Y, C]`.
A chain may name any `[models]` nickname.

**Nesting limit.** One path may cross at most 8 steps from alias to
alias. The alias a client asks for is depth zero, and only alias-to-alias
steps count: model nicknames and the number of fallbacks do not. A glob
key counts when an entry names its literal pattern. Startup, `config
check` and a config reload refuse a deeper config, an alias cycle, an
unknown target and an empty chain; a refused reload keeps the previous
config serving. The depth error names the alias the too-long path starts
from, the limit and the path. To fix it, point one alias on that path at a
later one.

**Header override.** A client may send `x-routectl-alias: <key>`, which
wins over the body's `model` field entirely. `[aliases]` is
hot-reloadable: an edit applies to the next request with no restart.

## Model directory (`[models]`)

Each `[models.X]` entry binds a logical nickname (the table key) to one
transport and one upstream model id. `[aliases]` references entries by
nickname; nothing else in the config does.

```toml
[models.heavy]
provider   = "anthropic-api-key"          # required; a [providers] or
                                          # [pools] key
upstream   = "claude-opus-5-6"            # required; the upstream wire id
```

- **`provider`** (string, required) -- the `[providers.X]` entry or
  `[pools.X]` block this model dispatches through. Validated at startup
  against both tables, which share one namespace.
- **`upstream`** (string, required) -- the model id forwarded to the
  upstream verbatim. For Bedrock this is the inference-profile id (e.g.
  `us.anthropic.claude-haiku-5-5`); for OpenAI-shaped
  egresses it is the wire `model` field.

Every `[models]` entry is servable and is listed by `GET /v1/models`. To
keep an entry out while wiring it, delete the block or comment it out.

**Reserved names.** Model nicknames, pool seats, and provider entries
share one runtime-state namespace (circuit breaker, rate limit, probes,
learned capability state), so the rules below apply to every `[models]`
and `[providers]` key, referenced or not. `config check`,
`serve`, and hot reload all refuse a config that breaks any of them:

- `#` is reserved. It separates a pool nickname from its member in a
  seat's state key, so neither a model nickname nor a provider name may
  contain it.
- A model nickname may not equal the name of a DIFFERENT provider entry.
  A model named after its own provider (`[models.openrouter]` with
  `provider = "openrouter"`, the shape `routectl init` writes) is still
  valid.
- A provider name is at most 128 bytes (UTF-8). An oversized one is
  refused; the error states the length without echoing the name.

Everything else on `[models.X]` is a per-model behavior knob -- reasoning
declaration, output caps, header and payload extras --
documented under [Per-model knobs](#per-model-knobs), with the full merge
semantics in the [field-assignment table](#field-assignment-table).
`[models]` is hot-reloadable.

## Field-assignment table

| Field                          | Lives on            | Merge semantics                                                        |
|--------------------------------|---------------------|------------------------------------------------------------------------|
| `provider`                     | `[models.X]`        | required; refs a `[providers]` or `[pools]` key                        |
| `upstream`                     | `[models.X]`        | required                                                               |
| `reasoning_dialect`            | `[models.X]`        | model-only (NO provider fallback)                                      |
| `history_reasoning`            | `[models.X]`        | model-only (NO provider fallback)                                      |
| `stream_first_byte_timeout_ms` | `[models.X]`        | model > provider > pool > global > default (`0` on a model is ignored) |
| `context_window`               | `[models.X]`        | Option<u32>, `0` refused; total context window for the window gate and `/v1/models` `context_length` |
| `max_output_tokens`            | `[models.X]`        | Option<u32>, `0` refused; `max_tokens` sent when the client omits it (anthropic-api, bedrock-invoke), else 64000 |
| `pricing`                      | `[models.X]`        | Option<table>, per-Mtok prices, each field optional; non-finite or negative refused; per-field precedence in [Model prices](#model-prices-modelsxpricing) |
| `header_extras`                | BOTH                | model wins on key collision; `anthropic-beta` comma-unions (see below) |
| `payload_extras`               | BOTH                | deep recursive merge; model wins on leaf collision                     |
| `format`, `base_url` or `cloud`, `credential`, `auth` | `[providers.X]` | provider-only; required (see [Provider entries](#provider-entries-providersx)) |
| `account_id_ref`, `cloud_project_id` | `[providers.X]` | provider-only companions; one format each (see [Provider entries](#provider-entries-providersx)) |
| `anthropic_version`            | `[providers.X]`     | provider-only, `anthropic-messages` only; default `2023-06-01`         |
| `user_agent`                   | `[providers.X]`     | provider-only; a value that is not a valid HTTP header value is refused at load |
| `runtime` (RPM, breaker, timeouts) | `[providers.X]`, `[pools.X]` | provider > pool; the two timeouts then fall back to `[retry]`          |
| `max_body_bytes`               | `[server]`                      | u32 bytes, default 33554432 (32 MiB); caps inbound body size; HTTP 413 on excess; restart required |
| `auto_emit_top_level_breakpoint` | `[cache]` global              | bool, default true; master switch for dispatch-path auto-cache (see `[cache]`)                    |
| `normalize_tools`              | `[cache]` global                | bool, default true; stable-sorts the tool array on the OAuth Anthropic path for cache stability (see `[cache]`) |
| `cache_capability`             | `[providers.X]`                 | see [Per-provider capability](#per-provider-capability-cache_capability) |
| `enabled`                      | `[reduction]` global            | bool, default true; master switch for dispatch-path context reduction (see `[reduction]`)         |
| `reduction_enabled`            | `[providers.X]`                 | `Option<bool>`, default None (inherits global); `false` disables reduction for this provider      |
| `enabled`                      | `[window_gate]` global          | bool, default false; master switch for the proactive context-window gate (see `[window_gate]`)    |
| `enabled`                      | `[capability]` global           | bool, default true; master switch for the learned-capability subsystem (see `[capability]`)       |
| `decay_hours`                  | `[capability]` global           | u64, default 48; hours a learned negative acts before a re-probe (see `[capability]`)             |
| `inferred_window_hours`        | `[capability]` global           | u64, default 1; window a pending inferred signal waits for confirmation (see `[capability]`)      |

**`base_url` scheme requirement.** `base_url` must use `https://` (or
`http://` for loopback hosts only: an IPv4 loopback literal such as
`127.0.0.1`, `[::1]`, an IPv4-mapped loopback such as `[::ffff:127.0.0.1]`,
or the exact name `localhost`). Any other DNS name -- even one beginning
with `127.` -- requires `https://`. Link-local addresses
(IPv4 `169.254.0.0/16` and IPv6 `fe80::/10`) are rejected at provider
build time regardless of scheme to prevent SSRF and cloud-metadata
credential leaks. The startup error names the provider and says its
`base_url` targets a link-local address; it does not print the address.

**Outbound proxies.** Provider traffic to a non-loopback base URL honors the
standard proxy environment (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
`NO_PROXY`, and their lower-case forms). Traffic to a loopback base URL --
the same hosts the cleartext exemption above accepts -- is always sent
directly, over `http://` and `https://` alike: it carries the provider
credential, so it must not leave the machine.

## header_extras merge

The router's `apply_layered_overlays` helper composes provider and
model `header_extras` per request:

1. Clone provider's `header_extras` into a working map.
2. Iterate model's `header_extras`:
   - auth-reserved keys drop (see "Reserved-header buckets" below). The
     config advisory `auth-reserved header warning` names the model and
     header once at `serve` startup and once per accepted config reload;
     each request logs the drop only at DEBUG
   - managed-reserved keys DEBUG + drop
   - every other key model-wins on collision (last-writer-wins)
3. List-valued post-pass on `LIST_VALUED_HEADERS` (`anthropic-beta`):
   comma-split + union + dedup + comma-rejoin in visit order
   `req.anthropic_beta -> provider value -> model value`. The unioned
   list is written to `req.anthropic_beta`, and `anthropic-beta` is then
   removed from the merged header map so it is not sent twice. Both
   readers (the Anthropic Messages wire header and the Bedrock
   `anthropic_beta` body array) take the composed list from
   `req.anthropic_beta`.

## payload_extras merge

Deep recursive merge with model > provider. Object values at the same
key merge recursively; scalar / array collisions take the model value
with a DEBUG log naming the key. The merged result lands on
`req.provider_extras`; each egress's existing `merge_provider_extras`
path picks it up.

Existing `req.provider_extras` (from the Anthropic ingress's
forward-compat sweep) is preserved -- the merge layers
provider + model ON TOP. A provider-side `payload_extras = { foo = "p" }`
wins over a swept ingress value at the same key; a model-side value
wins over both.

`parallel_tool_calls` takes `true` or `false`. Any other value loads: on an
`openai-chat` or `openai-responses` entry it is sent as written, and a client's
request for one tool call at a time does not replace it. The
`payload_extras warning` advisory names the provider or model entry and the
kind of value (a string, a number, a list, an object), never the value itself,
once at `serve` startup and once per accepted config reload;
`routectl config check` shows the same line.

**When the provider refuses a value from `payload_extras`**, routectl handles
it like a client's own setting, for every client format. This holds on every
format but `bedrock-converse` and `gemini`:

- **The field is refused.** routectl leaves the whole field out, a client's
  value under it included, and sends the request again once. When that
  succeeds it remembers the refusal for this provider entry and upstream
  model, and later requests go out without the field. Of a nested setting such
  as `zz_map.a` only that member goes; its neighbours stay. A few names are left
  out on each request instead of remembered, see below.
- **A value of a field the provider knows is refused.** routectl sends the
  request again with what the client set there, or without the field. Nothing
  is remembered, so every request costs one extra call until you change the
  value. An effort level in `output_config` on `anthropic-messages` and
  `bedrock-invoke` is the exception: it is replaced by the nearest one the
  provider lists, and that is remembered as for a client's own level. On the
  Messages and Chat formats of Bedrock Mantle and on `openai-chat` a refused
  effort level is handled like any other value. `openai-responses` takes no
  effort level from `payload_extras`.
- **The refusal names an entry of a list, or a member through its object's
  `type`** (`zz_map.enabled.a` for `zz_map = { type = "enabled", a = 1 }`). The
  whole list, or that member, is taken back in the same way on each request,
  and nothing is remembered.
- **How long it is remembered.** An unknown field and a replaced effort level
  are tried again after [`decay_hours`](#learned-capability-tempo-capability),
  not at a restart. Only `parallel_tool_calls = false` on `openai-chat` is also
  tested again after a restart. On that format only a request for one tool call
  at a time tests it, so `true` stays left out. See
  [which refusals change the order](#which-learned-refusals-change-the-order-of-a-chain).
- **To have it sent again sooner**, run
  `routectl capability purge '<provider>#<upstream>' 'field:zz_map.a'` with the
  setting's name after `field:`. A provider that still refuses it teaches it
  again.
- **To have it always sent**, list `field:zz_map.a` under `force_supported` in
  [`[capability.overrides]`](#learned-capability-tempo-capability). Each
  refusal is then repaired and costs one extra call.
- **Several refused settings** in one request are each handled this way, as far
  as the request's limit on repairs allows.

This also holds for a setting you use as a restriction, such as a limit on data
retention or on where a request may be routed: when the provider refuses it, it
is left out and the request is served without it. `force_supported` does not
prevent that. There is one exception to this rule for refused `payload_extras`
values: an `inference_geo` other than `"global"` is never removed because it was
refused. Which targets are sent the field at all is in
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#inference_geo-refused-for-a-subscription-login).

A remembered refusal shows on the Models tab, in `routectl doctor` and in the
log. On the Models tab a removed field reads "Refused" and "Normally removed
before sending", as long as the setting is configured for every model of that
provider entry and upstream; a replaced effort level reads "Refused" and
"Normally changed before sending". A refused value shows only in the log.

A refusal on a token count also counts, for client and config settings alike,
and `routectl capability purge` lifts it. A server on this machine is repaired
the same way and nothing is remembered. A refused field is taken back on each
request and not remembered when its own name contains a dot, when it sits under a
key made of digits, when it is named `context_management`, `advisor`,
`tool_changes` or `reasoning_replay`, at any depth, and when it is
`output_config.effort` refused as a field, not for its level. When the refused
name fits a setting and another field of the request, the provider's error is
returned. So it is, for a client's field as well, when the refused name is longer
than 64 bytes or holds anything but ASCII letters, digits, `_`, `-`, dots and
list positions such as `[0]`. On `bedrock-converse` a refused unknown field is
returned as the provider's error, and on `gemini` every refused setting is.
`openai-responses` always sends `parallel_tool_calls`, `true` when nothing else
is set, so a provider that refuses the field itself still refuses the request.

The log names each such setting once, never its value: see
[Refused `payload_extras` setting](LOGGING.md#refused-payload_extras-setting-warn).

`store` has no effect on an `openai-responses` entry: every request goes
upstream with `store: false`, whatever the client, the provider's
`payload_extras` or the model's `payload_extras` set. On an entry with a
`base_url` the key still loads, and routectl notes the ignored value at
`debug` on each request; on the AWS `cloud` a provider-level `store` is
refused at config load (see [`openai-responses` mantle
lane](#openai-responses-mantle-lane)). `store` is a request parameter:
what a provider keeps is up to the provider's own data policy.

### Client extras follow the client's dialect

The swept client fields are spelled for the client's own wire, so an
egress forwards them only when the client speaks that egress's
vocabulary:

| Egress | Forwards client extras from |
|---|---|
| `anthropic-api` (Mantle's Anthropic lane included), Bedrock Invoke, the Bedrock Converse bag | the Anthropic Messages ingress |
| `openai-compat` (Mantle's OpenAI-compatible lane included) | the OpenAI Chat Completions ingress |
| `openai-responses` | its own fixed allowlist of keys, whatever the ingress; `prompt_cache_options` and `prompt_cache_retention` only from the Responses ingress, and on the AWS `cloud` only as a captured value (`prompt_cache_retention` `"in_memory"` or `"24h"`, `prompt_cache_options` `{"mode": "explicit"}` with an optional `"ttl": "30m"`), any other value withheld whole. From the Responses ingress, an entry whose `base_url` is not on the ChatGPT Codex host also forwards any other key except one routectl writes itself; the Codex host and the AWS `cloud` withhold every other key and count the request once as `unknown_member_withheld`. Any other key from another ingress counts the request once as `foreign_dialect_extra` |
| `gemini` (under development, not ready to use) | no ingress: only the operator layer |

Gemini is under development, not ready to use. Where the rest of this
section names it, it describes what the code does today.

A library caller that builds its own `ChatRequest` keeps forwarding its
`provider_extras` to every egress; Responses treats it as it treats the
Responses ingress. For any other request, an egress keeps only the
keys it handles itself (a key it manages, which its merge drops as
before, or one it translates, such as `output_config` on openai-compat)
and the operator's `payload_extras` with the operator's value. Every
other client extra is dropped, and a request that dropped any is counted
once as the `foreign_dialect_extra` drop class on that lane, with the
sanitized key names (never the values) at `debug`. On openai-compat a
`metadata` object from a client of another dialect is the exception: it
is the client identity block, and counts as `client_fingerprint_stripped`
instead.

The same rule covers the members a client puts below the top level that
routectl does not model: on a message, a content part, a custom tool or a
system block, and on a Responses `function_call` or `reasoning` input
item. For a client of the egress's own dialect (or a library caller)
they are forwarded on the node they came on, beside the typed members,
which win on a name clash. Tools have two exceptions. `openai-compat`
sends a custom tool in the Anthropic form (`name` at the top level) as a
Chat function, so that tool's unmodeled members (a `custom` body beside
the `name` included) and its `defer_loading` are dropped whoever sent
them, and count as below. Bedrock Converse and `gemini` leave out the
unmodeled members of a library caller's tool, without a count.

Every other egress has no slot for them: on
`anthropic-api`, Bedrock Invoke, Bedrock Converse, `openai-compat`,
`openai-responses` and `gemini` they are dropped, and a request that
dropped any counts once as `foreign_dialect_extra` on that lane (on
every lane but `gemini`, one count with any top-level key it dropped;
on `gemini` the top-level keys count as their own `ingress_extra_withheld`
policy action). Each dropped top-level key and member is declared
removed at its own path. A Responses client's members, a function tool's
included, are withheld in two more cases, counted once per request as
`unknown_member_withheld` instead: on an `openai-responses` entry over the
AWS `cloud`, which forwards no carried member, and, on any destination,
the members of
a `function_call` or `reasoning` item that does not ship with the
identity the client gave it.

The operator layer is never affected: a key set in `payload_extras` is
sent whatever the client's dialect. To send a field a client of another
dialect cannot reach the upstream with (a Chat client's `top_k` to
Claude, say), set it in `payload_extras`.

Gemini forwards the operator layer alone for all ingress traffic, so a
swept client value never reaches it, even underneath an operator value
at the same key. See the
[Gemini `payload_extras`](#gemini-gemini-gemini-cloud-code) entry.

Whatever the source, openai-compat never sends `mcp_servers`: its
entries can carry a token issued for a remote MCP server, so the field
is removed from the finished body, operator `payload_extras` included,
and counted once per request as the `credential_bearing_field_withheld`
policy action. Bedrock drops it the same way (see
[Bedrock body fields](#bedrock-body-fields)). Gemini, by contrast, still
sends an `mcp_servers` the operator put in its `payload_extras`.

On an openai-compat streaming request, `stream_options.include_usage` is
set to `true` after the merge, so the upstream ends the stream with the
usage chunk routectl's accounting reads. A client value other than
`true` (or a `stream_options` that is not an object) is overridden and
counted once per request as the `client_stream_include_usage_overridden`
policy action. Only an operator `payload_extras` value for
`stream_options.include_usage` is sent as configured.

## Conversation id sent upstream

A few upstreams receive a conversation id from routectl, so requests from
one conversation can be grouped there. Which upstream gets one is fixed in
the code by the provider entry's `format` and the host of its `base_url`;
there is no config key to turn it on or off. The host must match exactly:
an `https` `base_url` with no port other than the default, no userinfo
and no extra subdomain. Every other host, and every entry on the AWS
`cloud` (Bedrock Mantle, on either OpenAI lane), gets nothing added.

| Host | `format` | Sent as | When |
|---|---|---|---|
| `opencode.ai` | `openai-chat` | header `x-opencode-session` | every chat-completion request |
| `chatgpt.com` (the Codex surface) | `openai-responses` | body field `prompt_cache_key` | only when the request has a conversation key |
| `api.openai.com` | `openai-responses` | body field `prompt_cache_key` | only when the request has a conversation key |
| `api.openai.com` | `openai-chat` | body field `prompt_cache_key` | only when the request has a conversation key |
| `openrouter.ai` | `openai-chat` | body field `session_id` | only when the request has a conversation key |

The value is the lowercase hex SHA-256 (64 characters) of the
conversation key routectl resolves from the client request, never the
client's raw value. On the Anthropic Messages ingress that key is the
`x-claude-code-session-id` header, else the body's `metadata.session_id`.
On the two OpenAI ingresses it is the first of the headers `x-session-id`,
`session_id`, `agent-session-id`, `x-task-id` and `session-id` that
carries a usable value, else the body's `prompt_cache_key`.

**When the harness sends no conversation id**, routectl derives a
conversation key from the conversation's opening: the system prompt and the
first user message, leaving out cache annotations and the per-request
billing block.
Every turn of one conversation has the same opening, so every turn gets the
same key. routectl uses that key everywhere it uses a client's key: to keep
the conversation on one account of a pool, as the usage ledger's session,
and, as its SHA-256, for the conversation id in the table above. A derived
key counts as a conversation key in every row.

- Two conversations with an identical opening share a key.
- A harness that compacts a conversation by rewriting its opening starts a
  new key from that turn.
- The key is salted with a random secret made once per install and kept
  owner-only (`0600`) in `conversation_key_salt` in the config folder
  (`$XDG_CONFIG_HOME/routectl`, else `~/.config/routectl`). routectl reads
  it once at startup and creates it when it is missing. When it is a regular
  file of the wrong size, routectl replaces it. When it is a symlink or not a
  regular file, routectl leaves it in place and derives no key for that run.
  Deleting the file changes every derived key once,
  from the next start.
- If the salt file cannot be read, or cannot be created, routectl derives
  no key for that run and logs one warning at startup.
- A conversation id from the client still wins: routectl derives nothing
  for a request that carries one.

Some requests stay keyless: availability probes (`max_tokens` at or
below [`probe_max_tokens`](#retry-and-fallback-defaults)), token counts
(`/v1/messages/count_tokens`), requests with no user message, and every
request when there is no salt.
For a keyless request, `opencode.ai` still gets `x-opencode-session`: a
random id of the same 64-hex shape, new on every upstream call. The rows
marked "only when the request has a conversation key" get nothing added.

Only chat requests carry a conversation id. The model-list request
`routectl provider probe` sends has no conversation and gets none, on
`opencode.ai` too.

A value already set wins, and routectl then adds nothing:

- `x-opencode-session` set in the operator's
  [`header_extras`](#header_extras-merge) replaces routectl's value.
- A body field already in the request routectl builds, whether a client
  field the egress forwards (see
  [client extras by dialect](#client-extras-follow-the-clients-dialect))
  or the operator's [`payload_extras`](#payload_extras-merge), is sent
  as it is.
- For `openrouter.ai`, routectl also adds no `session_id` when the body
  already carries `prompt_cache_key`, or when the operator's
  `header_extras` names an `x-session-id` header (in any letter case).

The `chatgpt.com` row is the Codex behavior routectl already had: Codex
requests are unchanged.

## Reserved-header buckets

| Bucket                | Keys                                                | Action on `header_extras` entry             |
|-----------------------|-----------------------------------------------------|---------------------------------------------|
| `AUTH_HEADERS`        | `authorization`, `x-api-key`, `anthropic-version`, `chatgpt-account-id`, any `x-amz-*` | drop; see below for which line logs it |
| `MANAGED_HEADERS`     | `host`, `content-type`, `content-length`            | DEBUG + drop (wire-shape protection)        |
| `LIST_VALUED_HEADERS` | `anthropic-beta`                                    | comma-split-union-rejoin across all sources |

`anthropic-beta` is NOT in `MANAGED` (pre-v0.6 it was). Operators set
per-provider and per-model values via `header_extras`; the list-valued
post-pass unions them with the ingress lift.

Auth secrets belong in `credential` / `auth` on the provider, not
`header_extras`. An auth-reserved key never reaches the wire, but where
it is configured decides how the drop is logged:

- `[models.X] header_extras` with `authorization`, `x-api-key` or
  `anthropic-version`: the dispatch merge drops it. The
  `auth-reserved header warning` advisory names it once at `serve`
  startup and once per accepted config reload, and each request logs
  the drop only at DEBUG.
- `[providers.X] header_extras` with any auth-reserved key, and
  `[models.X] header_extras` with `chatgpt-account-id` or an `x-amz-*`
  key: the dispatch merge keeps it, no startup advisory names it, and
  the egress drops it with a WARN on every request (`ignoring
  auth-reserved header from header_extras`). The `x-amz-` prefix is
  reserved because the Bedrock SigV4 signature covers those headers.

## Worked example: three-source `anthropic-beta` compose

claude-code sends `betas: ["foo"]` as an SDK option. The TypeScript
SDK translates that to the `anthropic-beta: foo` HTTP header. The
Anthropic ingress lifts the header into `req.anthropic_beta = ["foo"]`
(unchanged in v0.6.0). Then:

```toml
[providers.anthropic-default]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "env://ROUTECTL_ANTHROPIC"
auth = "bearer"
header_extras = { "anthropic-beta" = "claude-code-20250219,oauth-2025-04-20" }

[models.anthropic-opus]
provider = "anthropic-default"
upstream = "claude-opus-4-7"
header_extras = { "anthropic-beta" = "context-1m-2025-08-07" }
```

The dispatch-layer compose runs the list-valued post-pass in visit
order:

- `req.anthropic_beta = ["foo"]` (ingress)
- provider `anthropic-beta` -> `"claude-code-20250219,oauth-2025-04-20"`
- model `anthropic-beta` -> `"context-1m-2025-08-07"`

A model that enables a larger window this way and should stay reachable
as a fallback after a context-window failure on the same upstream id
also declares that window (`context_window`; see
[Retry and fallback defaults](#retry-and-fallback-defaults)).

Result: `req.anthropic_beta = ["foo", "claude-code-20250219",
"oauth-2025-04-20", "context-1m-2025-08-07"]`. The Anthropic-API
egress reads `req.anthropic_beta` and emits ONE
`anthropic-beta: foo,claude-code-20250219,oauth-2025-04-20,context-1m-2025-08-07`
HTTP header. Bedrock egresses carry the same canonical list in the body's
`anthropic_beta` array, minus any flag the router withholds from the
lane (see below).

## Bedrock and Anthropic API beta-flag controls

routectl keeps no allowlist of `anthropic_beta` flags or body fields: a
flag or field Anthropic adds reaches the upstream without a routectl
release or a config change. What still shapes the wire is the operator
floor, the flags the router withholds from a Bedrock lane, the two
unconditional Bedrock body-field drops, and the capability betas a
request's own body implies. Config version 5 retired the earlier
`[bedrock]` and `[providers.X]` allowlists; see
[Version 5 retires the capability lists](#version-5-retires-the-capability-lists).

### Bedrock: which client betas reach AWS

Every client flag reaches AWS except the ones the router decides that
lane must not send, which the Bedrock egress drops. Per lane and flag,
strongest first:

1. **The operator floor sends.** Any flag
   [pinned](#pinning-a-bedrock-beta-floor) through provider or model
   `header_extras["anthropic-beta"]` is always sent and never withheld.
2. **A non-Anthropic model on Converse withholds every client flag.** On
   `format = "bedrock-converse"`, a model whose upstream id is provably not
   Anthropic (`openai.*`, `amazon.nova-*`, `meta.llama*`, ..., with or
   without a region prefix, or a `foundation-model/` ARN embedding one)
   refuses the `anthropic_beta` field itself, so no client flag is sent
   to it. An inference-profile ARN proves no vendor and falls through to
   the steps below.
3. **A capability override decides.** An entry on the flag's
   `beta:<flag>` key under
   [`[capability.overrides]`](#capabilityoverrides-is-the-durable-decision-surface)
   sends it (`force_supported`) or withholds it (`unsupported`). A beta
   flag never routes a target away; it is only withheld.
4. **A learned beta verdict decides** (only with `[capability] enabled`).
   A flag the lane rejected is withheld; once its negative lapses it is
   sent once as a re-probe, and an accepted re-probe records a positive
   that sends it from then on.
5. **The shipped seed withholds.** Three flags AWS rejects on every
   request (`advanced-tool-use-2025-11-20`, `advisor-tool-2026-03-01`,
   `prompt-caching-scope-2026-01-05`) are withheld on every `bedrock`
   lane, even with `[capability] enabled = false`, unless an operator
   lifted the seed for that lane (below).

A request on a forwarded credential withholds nothing: the client owns
that credential and its beta choices. Each withheld flag is logged at
`debug` on both `bedrock-invoke` and `bedrock-converse`, and each carrier
counts the withhold once per request as the `anthropic_beta_rejected_by_bedrock`
drop class. The non-Anthropic Converse model of step 2 is the exception:
its client flags go with every other client field the bag withholds from
it, so the request counts once as `anthropic_format_unrepresentable`
instead (see [Bedrock body fields](#bedrock-body-fields)).

For a client flag the router let through, the router repairs the
upstream's rejection itself, on both carriers and for streaming,
non-streaming, and token-count calls. Bedrock answers with a
`ValidationException` naming the flags (``Unexpected value(s) `<flag>`,
... for the `anthropic-beta` header. ...``, which Converse prefixes with
`The model returned the following errors: `). When it does, the router's
learning engine re-sends the request once on the same target without
exactly those flags. The repair applies only to that exact message on a
400, and only when every named flag came from the client: it never
removes an operator-floor flag (including a `header_extras`-pinned one),
skips a rejection that names no flags (`invalid beta flag`), skips one
naming a flag the request's own body requires (the Converse
`thinking.display` `"updates"` beta, which the egress would re-add),
skips a flag already withheld, and does nothing on a forwarded
credential. It is one of the at most five repairs a request may draw,
shared with field repair, and a target repairs a beta
rejection once. The re-send is logged at `debug`, with flag names only.
The same repair runs on an `anthropic-api` provider, Mantle's Anthropic
lane included, where the rejection arrives as an `invalid_request_error`
with the same message; see
[Anthropic API: client betas pass through](#anthropic-api-client-betas-pass-through).

**Learned beta verdicts.** Once an attempt sent without the repaired flags
succeeds, the router records each of them as a learned negative on that
lane (`<provider>#<upstream>`, capability `beta:<flag>`), so later
requests withhold it without another 400. These are ordinary learned
capability facts: they are written to the capability ledger and survive
a restart, decay on the `[capability] decay_hours` window (48 hours by
default) and then revalidate with one re-probe, show in `routectl doctor`
as `beta:<flag>` cells with action `withhold`, and are dropped with
`routectl capability purge <provider#upstream> beta:<flag>`. A lane
holds at most 32 learned beta entries. A new one past that evicts the
entry seen the fewest times, and among equals the one learned most
recently, so established entries outlast a burst of new flags. An entry
a purge in progress holds is never the one evicted; when every entry is
held that way, the new one is not recorded. Nothing is learned from a token-count repair, a
forwarded-credential request, a flag under a `force_supported` override,
or with `[capability] enabled = false`. The live wire check reports a
rejection the repair answered as `repaired_lossy` once the repaired
attempt succeeds (the client asked for the flag), and as unrepaired
otherwise.

**Lifting the seed on one lane.** If your account accepts a seeded flag,
`routectl capability purge <provider#upstream> beta:<flag>` lifts the
seed for that lane: the daemon commits a `cleared` row to its capability
ledger, and the flag is sent from then on, across restarts. The lift is
accepted only for a lane some configured model routes to, and it lasts
until the upstream rejects the flag again on that lane (the rejection is
learned as usual and the seed's withhold returns with it) or the lane's
provider entry is removed or moves to a `format` with another family
token (see [`format`](#format)).
To send a flag permanently, use a `force_supported` override on
`beta:<flag>` instead.

**Library consumers.** The seed and the learned verdicts live in the
router, which hands each request its withheld set. Code that calls the
Bedrock provider directly, without the router, gets no withheld set and
so no longer has the seed applied, and no beta rejection is repaired:
the repair belongs to the router too. Such code must drop rejected
flags itself (or route through the router).

### Bedrock body fields

Every body field reaches Bedrock -- the assembled Invoke body and the
Converse `additionalModelRequestFields` bag alike, including the
quarterly-added Anthropic fields routectl's forward-compat sweep forwards
without modelling them -- except two, which are always dropped with no
operator knob:

- **`mcp_servers`** never ships. Bedrock rejects it on both carriers,
  and its entries can carry a connector credential meant for a remote MCP
  server. It is removed as the last mutation of each carrier's body,
  whichever source supplied it.
- **An orphan `tool_choice`** -- one left with no non-empty `tools` list,
  a pairing Anthropic rejects -- is removed from the Invoke body that
  ships.

Both drops log at `debug`, by field name only. Two more rules decide
what reaches the bag or body:

- **Client fields follow the client's dialect.** A swept client field
  reaches Invoke and the Converse bag only from an Anthropic Messages
  client (or a library caller); one a Chat or Responses client sent is
  dropped and counted as `foreign_dialect_extra` (see
  [Client extras follow the client's dialect](#client-extras-follow-the-clients-dialect)).
  On Converse, `output_config` is a key routectl composes, so a client's
  `output_config` object is not merged whole: its `format` member is
  merged into the composed `output_config`, beside any effort, and wins
  over a `response_format` conversion.
- **A non-Claude model on Converse gets only what the operator set.** For
  a model whose upstream id is provably not Anthropic (see
  [which client betas reach AWS](#bedrock-which-client-betas-reach-aws)),
  the bag keeps only the operator's own `payload_extras` keys, with the
  operator's value (a client value merged under one ships as the
  operator's), and the operator's `anthropic-beta` pins. Everything else
  is withheld, because such a model refuses Anthropic bag keys: thinking
  (so a Chat or Responses client's reasoning too), `output_config` (its
  effort and its structured-output format alike), client betas, a
  top-level `cache_control`, and every other client field, `top_k` or
  `context_management` included. The request counts once as the
  `anthropic_format_unrepresentable` drop class, and no beta the withheld
  fields would imply is added. To set a model-specific field for such a
  model, put it in `payload_extras`. An inference-profile ARN proves no
  vendor, so its bag is forwarded whole. To keep structured-output
  requests away from such a model, list `structured_output` under
  `unsupported` in
  [`[capability.overrides]`](#capabilityoverrides-is-the-durable-decision-surface).

An operator body field for Bedrock goes in the provider or model
`payload_extras`: it merges onto the top level of the Invoke body and
into the Converse bag, except a key routectl writes itself. On Invoke
that refused set is every field the `anthropic-api` egress manages, and
the body's `anthropic_version` is always `bedrock-2023-05-31`. On
Converse it is the canonical request keys plus the bag keys `thinking`
and `output_config` and the Converse body fields `inferenceConfig`,
`toolConfig` and `additionalModelResponseFieldPaths`.

The client's `metadata` block (its `user_id` / `account_uuid`) never
reaches AWS on Bedrock Invoke, Bedrock Converse, the
[Bedrock mantle Anthropic lane](#bedrock-mantle-anthropic-lane), or the
mantle `openai-chat` lane of the
[Bedrock mantle OpenAI lanes](#bedrock-mantle-openai-lanes).
On the first three the operator's own `metadata` is sent in its place:
the provider or model `payload_extras` value. Of that value,
only what the request still carries when it is sent ships: a member a
retry removed or reverted stays out. On Converse a request whose
client `metadata` differs from that operator value counts once as the
`client_fingerprint_stripped` policy action.

On the mantle `openai-chat` lane the client's `metadata` is withheld as on
any `openai-compat` upstream (see the dialect rule for client extras), and
the top-level `user` that an Anthropic Messages client's
`metadata.user_id` fills is withheld too. Either withhold, or both, counts
once per request as the `client_fingerprint_stripped` policy action. A
Chat Completions client's own `user` is still sent, and an
`openai-compat` upstream outside AWS still receives `user`.

In routectl's recorded captures, Bedrock answered a body field its
schema did not accept with a 400 naming the field (`Extra inputs are not
permitted`). When you see that answer, route requests that carry the
field elsewhere, or have the client stop sending it.

### Pinning a Bedrock beta floor

A flag in a Bedrock provider's or model's
`header_extras["anthropic-beta"]` (comma-separated) is always sent on
requests destined for that provider or model, regardless of what the
caller sent. It rides where Bedrock reads betas: the top-level
`anthropic_beta` array on `bedrock-invoke`, the
`additionalModelRequestFields` bag on `bedrock-converse`. The pin is unioned
after the client's flags, each flag appears once on the wire (a client
flag repeating a pinned flag is not sent twice), and no withholding or
repair ever removes a pinned flag.

Use this to guarantee a required beta flag is always present (for
example, a model that requires `computer-use-2025-01-24` to operate
correctly).

```toml
[providers.bedrock-computer]
format        = "bedrock-invoke"
cloud         = { name = "aws", region = "us-west-2" }
credential    = "aws://chain"
auth          = "aws-sigv4"
header_extras = { "anthropic-beta" = "computer-use-2025-01-24" }
```

### Anthropic API: client betas pass through

An `anthropic-api` provider forwards every client `anthropic-beta` flag to
the upstream except the ones the router withholds from the lane: an
`unsupported` override on the flag's `beta:<flag>` key under
[`[capability.overrides]`](#capabilityoverrides-is-the-durable-decision-surface)
(a `force_supported` one sends it), and a learned or seeded `beta:` verdict
where the lane has one (only Bedrock lanes carry the shipped seed; a
`beta:` negative is learned on any lane whose rejection names the client
flags, see below). The
floor is never withheld: the operator floor (provider and model
`header_extras["anthropic-beta"]`) always ships, as do the own-OAuth flags
below and the [capability betas](#capability-betas-are-always-unioned); a
client flag the floor also carries keeps its client position. A request on
a forwarded credential withholds nothing. Each withheld flag is logged at
`debug` (see [LOGGING.md](LOGGING.md)).

A `beta:<flag>` override matches the client flag case-insensitively
(ASCII): `beta:context-1m-2025-08-07` withholds a client
`Context-1M-2025-08-07`, and an `unsupported` / `force_supported` pair that
differs only in the flag's case is a contradictory override and fails
validation. Matching never rewrites the flag: a forwarded flag keeps the
client's spelling, and learned and seeded `beta:` verdicts stay
case-sensitive.

Because the floor is never withheld, an `unsupported` override on a flag
the egress re-adds has no effect wherever that re-add fires, and `routectl
config check` warns about it, naming the spec, the flag and every reason it
ships. The comparison ignores ASCII case, and only a re-add the cell's
targets can reach is reported:

- The provider's `header_extras["anthropic-beta"]` pin, on every
  `anthropic-api` provider (a forwarded one included).
- A model's own `header_extras["anthropic-beta"]` pin. A
  `"<provider>:<nickname>"` cell checks that model; a provider cell checks
  every model that dispatches to the provider, directly or through a
  `[pools]` block, except a model whose own `"<provider>:<nickname>"` cell
  also names the flag (that cell decides it).
- `structured-outputs-2025-12-15`, re-added whenever the request carries
  `output_config.format`; not on a `credential = "forwarded"` provider,
  whose client betas pass through verbatim.
- On an `auth = "bearer"` provider whose `base_url` host is
  `api.anthropic.com` and whose credential is its own (not `forwarded`):
  `oauth-2025-04-20` (OAuth gate, always).
- On a provider presenting the Claude Code identity (a managed
  `oauth://anthropic` login on `api.anthropic.com`, see
  [Provider entries](#rules-an-entry-must-meet)) only:
  `effort-2025-11-24` (re-added whenever the request carries
  `output_config.effort`) and the Claude Code floor listed below (re-added
  on requests routectl classifies as non-Claude-Code -- normally those
  without a Claude Code session header -- or on every request under
  `cloak_mode = "always"`; never under `cloak_mode = "never"`).

  An `x-api-key` provider or one on another host is not warned about
  these, and there the override does withhold the flag. A forwarded
  provider is not warned either, but there no `beta:` override withholds
  anything: the client's beta set is forwarded as sent.

Two removals run after every re-add and are reflected in the warning:
`context-management-2025-06-27` is never reported on a provider with
`context_management = true`, which strips it from the header whatever
supplied it; and `redact-thinking-2026-02-12` is reported with the exception
"unless the request carries `thinking.display`" (except on a forwarded
provider, where no removal runs). The warning is advisory: the config still
loads and the exit code is unchanged.

When an `anthropic-api` upstream, Mantle's Anthropic lane included,
answers a 400 `invalid_request_error` whose message is ``Unexpected
value(s) `<flag>`, ... for the `anthropic-beta` header. ...``, the router
repairs and learns it exactly as on Bedrock: one re-send without the
named client flags, never a floor or body-implied flag, then a learned
`beta:<flag>` negative once an attempt without them succeeds (see
[which client betas reach AWS](#bedrock-which-client-betas-reach-aws)
for the full rules).

At ingress, client flags from the body and the `anthropic-beta` header are
split on commas, trimmed and deduplicated; a flag holding any byte outside
visible ASCII is dropped, and a request with more than 64 distinct flags is
rejected with 400. A request that drops any flag logs exactly one warning,
carrying the number of dropped flags and the length of the longest one, never
the flag values; this holds when the same request is also rejected for the cap.

On a provider presenting the Claude Code identity, routectl also injects,
on requests it classifies as non-Claude-Code, a 9-flag model-agnostic floor
(`default_claude_code_anthropic_betas()`: `claude-code-20250219`,
`oauth-2025-04-20`, `interleaved-thinking-2025-05-14`,
`context-management-2025-06-27`, `prompt-caching-scope-2026-01-05`,
`structured-outputs-2025-12-15`, `fast-mode-2026-02-01`,
`redact-thinking-2026-02-12`, `token-efficient-tools-2026-03-28`); those
nine are operator-equivalent pins.
`redact-thinking-2026-02-12` is removed again, whatever supplied it, when the
request body carries `thinking.display`: Anthropic lets the redaction win over
the display mode, so the two never ship together (except on a forwarded
credential, whose client betas pass through verbatim).

The floor carries ONLY model-agnostic flags. Model-gated ones
(`context-1m-2025-08-07`, `effort-2025-11-24`,
`thinking-token-count-2026-05-13`, `mid-conversation-system-2026-04-07`,
`advisor-tool-2026-03-01`) are NOT injected, because forcing them 400s models
that do not support them. They travel as ordinary client-driven flags, sent
when the caller sends them.

### Capability betas are always unioned

Two flags are force-added whenever the request's ASSEMBLED body carries
the field that flag gates, after every other beta step, so nothing that
runs earlier can remove them:

| Body field | Beta force-added | Lanes |
| --- | --- | --- |
| `output_config.format` (structured outputs) | `structured-outputs-2025-12-15` | `anthropic-api` (`anthropic-beta` header) only |
| `output_config.effort` (adaptive thinking) | `effort-2025-11-24` | a provider presenting the Claude Code identity only |

Neither is a client-opted beta: each is a routectl-derived capability
signal implied by the feature the request is already using. A 2026-08-11
live capture on `api.anthropic.com` (one lane, one seat, one model)
accepted `output_config.format` both with and without
`structured-outputs-2025-12-15`, so the structured-outputs union there is
retained as belt-and-braces rather than a proven hard requirement; the
`output_config.effort` case on `api.anthropic.com` remains unmeasured.
Bedrock gains neither flag: a 2026-10-21 measurement on Invoke and
Converse accepted both fields without either flag, and a 2026-11-10
capture returned exactly the schema-shaped reply without the
structured-outputs flag on Invoke (Claude Sonnet 5.5 and Haiku 4.5) and
Converse (Claude Sonnet 5.5). Other Bedrock models, and Converse beyond
Sonnet 5.5, are unmeasured. A client-sent `structured-outputs-2025-12-15`
still reaches Bedrock like any other client flag. Dropping either flag is
therefore not a reliable way to constrain a request -- an older account or
model tier may still gate the field.

Both carve-outs are ONE-WAY -- the body's field adds the flag; a
caller-supplied flag with no matching field is passed through untouched
(routectl never manufactures the field to match a flag).

An operator who wants to deny either feature should deny the FEATURE --
list its capability key (`structured_output` for `output_config.format`)
under `unsupported` in
[`[capability.overrides]`](#capabilityoverrides-is-the-durable-decision-surface)
so requests using it are never routed to that target -- rather than
trying to withhold the beta.

### OAuth lane: `temperature` and `top_p` are dropped

Anthropic's OAuth seat rejects a `/v1/messages` body carrying
`temperature` or `top_p`. On an `auth = "bearer"` provider whose
`base_url` host is `api.anthropic.com` (excluding the forwarded /
pure-proxy leg), routectl removes both from the outbound body and logs one
structured `WARN` per affected request naming the dropped keys.
`stop_sequences` is unaffected.

This gate is the LANE, not the client identity or the cloak setting: **an
`env://` bearer, or `cloak_mode = "never"`, on such a provider STILL drops
these params.** That is intended -- the 400 is
a property of the credential, not of the disguise, so honouring the knob
would mean failing the request instead. If you need `temperature` or
`top_p` honoured, route the request to an `x-api-key` provider or a
non-Anthropic host.

## Bedrock formats (`bedrock-invoke`, `bedrock-converse`)

A native Bedrock provider picks its wire shape with `format`, and always
reaches AWS through `cloud`:

- `"bedrock-invoke"` -- vendor-specific InvokeModel body (the Anthropic
  Messages payload). Every model routed to it must be an Anthropic-family
  model; an upstream id that provably names another vendor is refused at
  load (an inference-profile ARN proves nothing and passes).
- `"bedrock-converse"` -- vendor-neutral Converse API.

```toml
[providers.bedrock]
format     = "bedrock-converse"   # or "bedrock-invoke"
cloud      = { name = "aws", region = "us-west-2" }
credential = "aws://chain"
auth       = "aws-sigv4"
```

The credential is `aws://profile/<name>` or `aws://chain` with
`auth = "aws-sigv4"`, or a Bedrock API key as an `env://` / `file://`
reference with `auth = "bearer"`. Both formats share the `bedrock`
family token. Both shapes are wired for Anthropic models on Bedrock; see
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#bedrock-any-region) for the
adaptive-thinking interaction.

### AWS region values

Every `cloud = { name = "aws", region = "..." }` entry, native Bedrock
and the managed surface alike, builds its endpoint host from the region and
signs under it, so the value must be a canonical AWS region identifier:
lowercase `a-z`, `0-9` and `-` only, at most 32 bytes, in the commercial
(`us-west-2`, `eu-central-1`), GovCloud (`us-gov-west-1`) or China
(`cn-north-1`) partition. Anything else -- empty, whitespace, uppercase,
a dot, or a URL character such as `@`, `/`, `:`, `#` or `?` -- is REJECTED
at config load, and a library caller that constructs a provider directly
with such a region gets a config error before any credential is resolved,
any request is signed, or any connection is opened. The host follows the
partition's DNS suffix: `bedrock-runtime.<region>.amazonaws.com`
(`.amazonaws.com.cn` in China) and `bedrock-mantle.<region>.api.aws`
(`.api.amazonwebservices.com.cn` in China).

## Bedrock mantle Anthropic lane

An `anthropic-messages` provider reaches AWS Bedrock's managed mantle
endpoint (Anthropic Messages vocabulary, AWS-authenticated) by setting
`cloud = { name = "aws", region = "..." }` instead of `base_url`. The
`cloud` key selects the lane. The provider speaks the ordinary Anthropic
Messages API (`complete`, `stream`, `count_tokens`), but every request is
SigV4/bearer-signed under the `bedrock-mantle` service scope and NO
`x-api-key` is sent.

```toml
[providers.bedrock-mantle]
format     = "anthropic-messages"
cloud      = { name = "aws", region = "us-east-1" }
credential = "env://AWS_BEARER_TOKEN_BEDROCK"
auth       = "bearer"

[models.claude-mantle]
provider = "bedrock-mantle"
upstream = "anthropic.claude-opus-5-5"   # Bedrock model id, no "us." prefix
```

The keys, in order:

- `format = "anthropic-messages"`.
- `cloud = { name = "aws", region = "<region>" }` (a canonical AWS region,
  see [AWS region values](#aws-region-values)) -- the SINGLE source of
  truth for the endpoint: the factory derives both the host
  (`https://bedrock-mantle.<region>.api.aws/anthropic`) and the SigV4
  signing scope from it. There is no `base_url` on a cloud entry.
- `credential` and `auth`, one of:
  - a long-term Bedrock API key, `credential = "env://VAR"` (or
    `file://`) with `auth = "bearer"`, sent as `Authorization: Bearer`;
  - `credential = "aws://profile/<name>"` with `auth = "aws-sigv4"` -- a
    named profile from the shared AWS config, SigV4-signed;
  - `credential = "aws://chain"` with `auth = "aws-sigv4"` -- the AWS
    default credential chain (environment, profile, SSO, container and
    instance roles), SigV4-signed.

Validation (enforced on build, reload, and `config check`) refuses any
other pairing: `x-api-key`, an `oauth://` login (managed logins are
contained to their vendor's first-party host, so no subscription token
and no Claude Code identity ever reaches AWS), `forwarded`, an `aws://`
credential without `aws-sigv4` or the reverse, and a region that is not a
canonical AWS region.

The mantle lane uses a no-redirect client: any 3xx from the upstream is a
fault to surface, never followed (auto-following a signed POST would
replay the SigV4 signature cross-host). AWS-shaped error envelopes
(`SignatureDoesNotMatch`, `ThrottlingException`, `RequestTimeTooSkewed`)
are lifted into the classified failure so a bad credential surfaces as an
auth failure and a throttle as rate-limited. A `base_url` Anthropic entry
uses the same no-redirect client: `x-api-key`
and the Claude-Code identity headers are not covered by reqwest's
default cross-host header strip list, so a 3xx from the configured host
is likewise surfaced as a fault rather than chased to a different host.
Every provider format routectl sends a credential on shares this
posture: Anthropic, OpenAI-compatible, OpenAI Responses, native Bedrock,
and Gemini (under development, not ready to use).

Production credential guidance: use a SigV4 source (`aws://profile/<name>`
or `aws://chain`) or a long-term Bedrock API key. With a SigV4 source,
routectl asks the AWS SDK credential provider for credentials on every
request, and the SDK caches them and refreshes the kinds it can (an SSO
session, for example). routectl does not refresh a Bedrock API key, so a
short-term key (one from the console) expires and is for development
only.

The `cloud` carrier requires the `bedrock` build feature. A binary built
without it refuses a `cloud` entry at config load, naming the provider.

The client's `metadata` block never reaches AWS on this lane; the
operator's own `payload_extras` `metadata`, if any, is sent in its place
(see [Bedrock body fields](#bedrock-body-fields) for the rule shared with
Invoke and Converse).

Field repair on this lane acts only on the rows a refusal captured on
Mantle grounds: the `max_tokens` ceiling and the thinking type
(`enabled`, `disabled`, `adaptive`). A model that refuses the thinking
type the client sent is retried once with the type its refusal names:
`enabled` or `disabled` refused by an adaptive-only model goes out as
`adaptive` (with `output_config.effort` `low` when the request carries no
effort), and `adaptive` refused by a model without adaptive thinking goes
out as `enabled` with a budget composed from the request's effort and
`max_tokens`. The lane learns the type, so later requests to that model
leave already rewritten. The effort rows and the `thinking.display` row
are not admitted, and `presence_penalty` / `frequency_penalty` never
reach the wire here, since the Anthropic egress drops both before
sending. Learned
field-repair history lasts as long as the entry's address: a `region` change
starts fresh, exactly like a `base_url` repoint, while switching an entry
between `cloud` and the `base_url` it resolves to changes nothing. See
[When a provider's address changes](#when-a-providers-address-changes).

## Bedrock mantle OpenAI lanes

The same `cloud = { name = "aws", region = "..." }` key reaches the mantle
endpoint's OpenAI vocabularies from an `openai-responses` or `openai-chat`
provider. As on the Anthropic lane, the `cloud` key selects the lane:
every request is SigV4/bearer-signed under the `bedrock-mantle` service
scope, NO first-party `Authorization:
Bearer` is sent, and the client follows no redirects. `region` is the
single source of truth -- the factory derives the endpoint host
(`https://bedrock-mantle.<region>.api.aws/openai/v1`) and the SigV4 scope
from it. `credential` and `auth` take the same three pairings documented
for the Anthropic lane above (a Bedrock API key with `bearer`,
`aws://profile/<name>` or `aws://chain` with `aws-sigv4`).

### `openai-responses` mantle lane

```toml
[providers.mantle-responses]
format     = "openai-responses"
cloud      = { name = "aws", region = "us-east-1" }
credential = "env://AWS_BEARER_TOKEN_BEDROCK"
auth       = "bearer"

[models.gpt-oss-mantle]
provider = "mantle-responses"
upstream = "openai.gpt-oss-120b"   # bare model id
```

As on every `openai-responses` entry, `store` is forced `false` on every
request. routectl also adds `reasoning.encrypted_content` to `include`,
so reasoning survives across turns without server-side storage, unless
the request or your `payload_extras` sets an `include` array; that array
is then sent as written, and an empty one leaves `include` out. A `store` key in the provider's `payload_extras` is REJECTED
at config load. A `store` key in a model's `payload_extras` loads, is
ignored on every request, and the value sent stays `false`.

Mantle fetches URLs and file references it finds in a request, so this
lane forwards only request parts routectl has reviewed. Function tools
are forwarded, flat, with only their typed members (`type`, `name`,
`description`, `parameters`, `strict`); a function declared inside a
namespace container or an `additional_tools` input item is forwarded the
same way in `tools`, without the container or the item. Every other
tool (hosted tools such as `web_search`, freeform `type:"custom"` tools,
MCP and unknown tool types) is withheld. Of the input items routectl does
not model, only `agent_message`, `local_shell_call`, `compaction`,
`compaction_summary` and `context_compaction` are forwarded, and only
when every member they carry has the reviewed name and shape; every other
such item (for example `custom_tool_call`, `custom_tool_call_output`,
`web_search_call` or `additional_tools`) is withheld. Members a client
carried on a message, content part, function call or reasoning item are
withheld too. Each withheld tool, item or member is declared as a removal
and the request counts once as the `unknown_member_withheld` drop class
(see [LOGGING.md](LOGGING.md)). A `base_url` Responses entry (the OpenAI
API or ChatGPT Codex) forwards all of these as a Responses client sent
them, except a `cache_control` member on a non-function tool, which every
Responses lane removes. From any other client it withholds the carried
members (see
[Client extras follow the client's dialect](#client-extras-follow-the-clients-dialect))
and a Chat freeform tool (`{"type": "custom", "custom": {...}}`). A
Responses client's `tool_choice` of type `function` or `tool` goes out as
a function choice, one of any other type as written, and a bare tool name
is not sent. Wherever a freeform tool is withheld, so is a `tool_choice`
naming it.

A client's `client_metadata` object (Codex sends its installation id
there) is withheld on this lane. Only the operator's own `client_metadata`
from `payload_extras` is sent, cut to what the request still carries, as
the Bedrock lanes do with `metadata`. A request whose `client_metadata`
differs from that operator value is declared as a removal and counts once
as the `client_fingerprint_stripped` policy action. A `base_url`
Responses entry (the OpenAI API or ChatGPT Codex) still sends
`client_metadata` as the client sent it.

Validation (build, reload, `config check`) rejects an incoherent entry:

- a credential and `auth` outside the three pairings above -- REJECTED.
- a set `account_id_ref` -- REJECTED (a ChatGPT-account id has no meaning
  on the mantle lane).
- a `region` that is not a canonical AWS region identifier (including an
  empty or whitespace-only value) -- REJECTED.
- a `store` key in the provider's `payload_extras`: REJECTED (see
  above).

### `openai-chat` mantle lane

```toml
[providers.mantle-compat]
format     = "openai-chat"
cloud      = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth       = "aws-sigv4"

[models.gpt-oss-compat]
provider = "mantle-compat"
upstream = "openai.gpt-oss-20b"   # bare model id
```

This example uses the default `openai` reasoning dialect, so the rule in
[Which OpenAI-format models drop sampling settings](#which-openai-format-models-drop-sampling-settings-reasoning_dialect)
applies:
`openai.gpt-oss-20b` matches it, so its sampling params are dropped and
`max_tokens` goes out as `max_completion_tokens`. The rule is consulted only
by the `openai` and `deepseek` dialects, and the `deepseek` dialect keeps
`max_tokens`.

On an `openai-chat` provider whose `base_url` names a loopback host, field
repair retries the refused request but does not learn the refusal; that
check is lexical, so an `https://` name that resolves to a loopback address
is treated as remote.

Validation rejects a credential and `auth` outside the three pairings
above and a `region` that is not a canonical AWS region identifier
(including an empty or whitespace-only value).

`count_tokens` never dials a mantle `openai-chat` target: the router
skips it and moves to the next target in the alias chain that can count
tokens. The client gets a 501 only when no target in the chain serves
the count.

### Shared behavior and production guidance

Both OpenAI lanes share the Anthropic lane's no-redirect posture and
AWS-error handling: a 3xx on the signed POST is surfaced as an upstream
fault (never followed), and AWS-shaped error envelopes are lifted into the
classified failure (a 403 -> Auth, a `ThrottlingException` 429 ->
RateLimited with the `Retry-After` reset preserved). A 403 free-text body
is scrubbed to the IAM action only -- the principal ARN, account id, and
resource ARN never reach the client body or the logs.

Production credential guidance matches the Anthropic lane: use a SigV4
source (`aws://profile/<name>` or `aws://chain`) or a long-term Bedrock
API key. A SigV4 source is asked for credentials on every request and
the AWS SDK refreshes the kinds it can. routectl does not refresh a
Bedrock API key, so a short-term console key expires and is for
development only.

Both lanes require the `bedrock` build feature (the Responses lane also
needs `openai-responses`); a binary built without it refuses a `cloud`
entry on these formats at config load.

Field repair on these lanes acts only on the rows a refusal captured on
that lane grounds. The Chat Completions lane drops `top_p`,
`presence_penalty` and `frequency_penalty` when the model refuses them.
`temperature` is not admitted there: the model that refuses it answers
with the `unsupported_value` code, which the field repair does not act on
for `temperature` on `openai-compat`, so that refusal reaches the client. A refused level of
top-level `reasoning_effort` reaches the client too, except `none`: see
[Thinking turned off](#thinking-turned-off-on-an-openai-format-provider). The Responses lane rewrites a refused
`reasoning.effort` of `minimal` or `max` to the nearest level the refusal
lists, and learns it; `none` is handled as on the Chat lane. A Responses lane
refusal in one of the exact forms
`Unsupported parameter: '<name>' is not supported with this model.`,
`Unknown parameter: '<name>'.` or
`Unrecognized request argument supplied: <name>`, whose
`error.param` names the same member, is read as a refusal of that member:
when the client sent the member unchanged, or the operator's `payload_extras`
set it, routectl retries once without it and, once that is
[proven](#learned-capability-tempo-capability), learns to drop that member on
that lane. A member routectl itself put on the wire is never dropped this way,
and its refusal reaches the client. The
sampling parameters the Responses egress never sends draw no such refusal. Learned field-repair history
lasts as long as the entry's address: a `region` change starts fresh, exactly
like a `base_url` repoint, while switching an entry between `cloud` and the
`base_url` it resolves to changes nothing. See
[When a provider's address changes](#when-a-providers-address-changes).

## Thinking turned off on an OpenAI-format provider

When a client turns thinking off, routectl says so to the provider: an
`openai-chat` target gets `reasoning_effort: "none"` and an `openai-responses`
target gets `reasoning: {"effort": "none"}`, on every host, the ChatGPT login and
Bedrock Mantle included. Nothing goes out beside that `none`: a `summary`, a
`context` or any other member of a client's `reasoning` object is left out, since
a provider may refuse it. A client turns thinking off with an effort of `none`,
with `thinking: {"type": "disabled"}` or `enabled: false`, or with a thinking
budget of zero. A client that says nothing about thinking still sends nothing.
A Chat model whose `reasoning_dialect` is not `openai` keeps that dialect's own way.

A model that refuses `none` costs one extra call:

- **The refusal lists the levels it accepts.** routectl asks again with the
  lowest one, so the model may still think a little.
- **The refusal says the setting is not supported.** routectl asks again without it.
- **routectl does not recognize the refusal**, a 400 or 422. It asks again without
  the setting and remembers nothing.

Either of the first two answers is remembered for that provider entry and upstream model once the
second call succeeds, and later requests go out that way at once. So this costs one
extra call once, and again when the learned entry
[lapses](#learned-capability-tempo-capability). A server on this machine is not
remembered: there it costs one extra call on every such turn. What is learned is
about `none` alone. A client that asks for a level still has it sent.

The third case costs one extra call on every turn with thinking off. routectl warns
about it once per provider entry and model: `effort of none refused in unknown
words; retried without it` (see
[LOGGING.md](LOGGING.md#effort-none-refused-in-unknown-words-warn)). A turn that also
offers a web search it can do without is asked again without the search when the
second call is refused too, so it costs at most two extra calls.

## Gemini (`gemini`, `gemini-cloud-code`)

Gemini support is under development, not ready to use. This covers both
formats in this section, `gemini` and `gemini-cloud-code`. routectl still
accepts the keys below, but neither format was checked against its live
upstream for this release. Do not route traffic you depend on to either
one, with or without a fallback behind it.

A `gemini` provider talks to the native Google Gemini REST API
(`generateContent` / `streamGenerateContent`), NOT the openai-chat
shim. routectl writes the native request fields itself (`systemInstruction`,
`contents`/`parts`, `functionDeclarations`, and `generationConfig` including
`thinkingConfig`) and reads the cached-content and thoughts token counts
from `usageMetadata`. See
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#gemini-native-format--gemini) for
the per-feature mapping and the before/after fidelity note.

```toml
[providers.gemini]
format     = "gemini"
base_url   = "https://generativelanguage.googleapis.com/v1beta"   # the public v1beta endpoint
credential = "env://GEMINI_API_KEY"
auth       = "x-goog-api-key"

[models.gemini-flash]
provider = "gemini"
upstream = "gemini-2.5-flash"

[aliases]
"gemini-*" = "gemini-flash"
```

The keys, in order:

- `format = "gemini"` -- the API-key surface. `format =
  "gemini-cloud-code"` is the Cloud Code surface described below.
- `base_url` (required) -- the API base; write
  `https://generativelanguage.googleapis.com/v1beta` for the public API.
  The provider appends `/models/{model}:generateContent` (non-stream) and
  `/models/{model}:streamGenerateContent?alt=sse` (stream).
- `credential` -- a reference (`env://`, `file://`) resolving to a Google
  AI Studio API key. It is resolved per request, so a rotated file is
  picked up without a daemon restart.
- `auth = "x-goog-api-key"` -- the key is sent as the `x-goog-api-key`
  request header; it is the only value this format accepts.
- `header_extras` (optional) -- provider-level extra request headers,
  merged per the [header_extras merge](#header_extras-merge) rules.
- `payload_extras` (optional) -- provider-level JSON merged into the
  outbound request body. This is the flow-through path for knobs the
  canonical schema does not carry natively -- notably `safetySettings`.
  The merge is top-level and shallow, so `generationConfig` (which
  routectl assembles itself) is dropped with a WARN rather than merged,
  and no field inside it can be set this way. Merged per the
  [payload_extras merge](#payload_extras-merge) rules.

  Only the operator's `payload_extras` reach Gemini for traffic arriving
  through the Anthropic Messages, OpenAI Chat Completions, or OpenAI
  Responses ingress. Those ingresses sweep unrecognized top-level client
  fields into the request so that same-dialect upstreams can receive
  them, but those fields are addressed to another vendor. On a Gemini
  target they are withheld: `mcp_servers` (which can carry a remote
  server's bearer), `safety_identifier`, `prompt_cache_key`, and any
  future key alike. Where the client and the operator set the same key,
  only the operator's value is sent. Each request that withheld at least
  one such key bumps the `(gemini, ingress_extra_withheld)` policy-action
  counter once and logs one WARN naming the sanitized keys and their
  count, never their values. The client's `metadata` block is always
  withheld, whatever the request's origin, and counts under
  `client_fingerprint_stripped`; an operator-set `metadata` value is
  still sent. A library caller that builds its own `ChatRequest` without
  an ingress keeps forwarding its explicit `provider_extras`.
- `user_agent` (optional) -- override the outbound `User-Agent`. A value
  that is not a valid HTTP header value (CR, LF, NUL, DEL or another
  control character other than tab) is refused at load, naming the entry
  and the key but not the value.

### Cloud Code (`gemini-cloud-code`)

`format = "gemini-cloud-code"` is the Cloud Code ("antigravity")
OAuth-bearer surface. Its `credential` MUST be a managed
`oauth://antigravity[#label]` login (a one-time `routectl login
antigravity`, live Google consent in a browser); any other credential is
refused. The resolved bearer is sent with `auth = "bearer"` as
`Authorization: Bearer` (NOT `x-goog-api-key`). This format is under
development, not ready to use. It also speaks an internal surface with no
published contract, so a change upstream can break it between routectl
releases. See
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#cloud-code-antigravity-egress-mode-format--gemini-cloud-code).

`routectl login antigravity` offers this entry under the convention's
name (`antigravity-default`) plus its pool, so the hand-written form below
is for an entry you want to name or tune yourself:

```toml
[providers.gemini-cloud-code]
format     = "gemini-cloud-code"
# The daily cloud-code host; a seat served on the production host uses
# https://cloudcode-pa.googleapis.com instead, and the one value moves
# generate, loadCodeAssist and onboardUser together.
base_url   = "https://daily-cloudcode-pa.googleapis.com"
credential = "oauth://antigravity"
auth       = "bearer"
# The Cloud Code project id is auto-resolved and persisted; set
# cloud_project_id to the BARE id to skip discovery.
# cloud_project_id = "my-project-1234"

[models.gemini-flash]
provider = "gemini-cloud-code"
upstream = "gemini-3.1-flash-lite"
```

- `base_url` (required): one of the two hosts routectl accepts for this
  format: the DAILY Cloud Code host
  (`https://daily-cloudcode-pa.googleapis.com`) or the PRODUCTION host
  (`https://cloudcode-pa.googleapis.com`). Which host serves a given
  account is Google's decision, and routectl does not check it. The
  managed `oauth://antigravity` credential is accepted
  only on those two hosts over `https://`, and this format takes no static
  credential, so an enterprise mirror or a staging host is not reachable
  (see "Managed token host containment" under
  [Why route claude-code through routectl](#why-route-claude-code-through-routectl)).
  There is exactly ONE base for the entry, and it moves every Cloud Code
  call together (`generateContent`, `loadCodeAssist`, and `onboardUser`),
  so a pin can never split inference onto one host and onboarding onto
  another. The value is forwarded verbatim, never rewritten; `config
  check` and startup emit a WARNING when an entry pins the production
  host.
- `cloud_project_id` (optional, `gemini-cloud-code` only) -- the Cloud
  Code project id for this seat, as the BARE id (`my-project-1234`), never
  the `projects/`-prefixed resource name. Set it to skip discovery
  entirely: it is consulted BEFORE the credential store's cached project
  id and before `loadCodeAssist` / `onboardUser`, so even a cold request
  goes straight to `generateContent`. The value writes through to the
  seat's persisted project id, so later requests -- and other entries on
  the same seat -- read it from the cache; if two entries name the same
  seat with different ids, last writer wins (routectl does not reconcile
  them). If the upstream rejects the configured id as not applying to
  this seat (a `PERMISSION_DENIED` or `NOT_FOUND` project verdict), that
  request fails, routectl logs one WARNING naming the entry and the
  rejected id, and the entry falls back to ordinary discovery for the
  rest of the process (the warning is emitted once per process, and a
  restart re-trusts the configured value). Quota, auth, and 5xx failures
  are not project verdicts and never trigger the fallback. Unset or empty
  leaves discovery (via loadCodeAssist, falling back to onboardUser) as
  the only source; the resolved id is cached in the credential record.

`header_extras`, `payload_extras` and `user_agent` work as on `gemini`.

Cloud Code model ids are the upstream's own. Which ids it serves is not
verified while this format is under development; see
[LIVE-MATRIX.md](LIVE-MATRIX.md#cloud-code-gemini-format--gemini-cloud-code-antigravity-oauth)
for that format's entry. routectl WARNs when a model on this format sets
`upstream` to `gemini-2.5-flash` or `gemini-2.5-pro`, and the warning
names the id to use instead.

Vertex AI / Google service-account ADC is NOT implemented: no format
reaches Vertex today, and a Vertex `cloud` value is documentation only
(see [`base_url` and `cloud`](#base_url-and-cloud)).

## Per-provider capability filter

Some upstreams reject specific built-in tool shapes (Bedrock, for
example, currently 400s on Anthropic's `web_search_*` tool families).
Without a declaration the router learns this on its own: the first
such request on each Bedrock lane gets the 400 and the refused capability
is recorded (see "Learned capability tempo" below). What happens to that
request and to later ones depends on what they need: a request that only
offers search beside other tools stays on the lane without it, any other
goes to the next chain entry first (see the table below).

When you already know the answer, declare it under `unsupported` in
[`[capability.overrides]`](#capabilityoverrides-is-the-durable-decision-surface),
keyed by the provider (or `"<provider>:<nickname>"` for one model). The
target is skipped before the first dispatch, or, for a search offered
beside other tools, sent the request without the search. So even that one
miss (the added latency and the 400 in your dashboards) never happens. The miss
does not count against the circuit breaker in either case: a 400 or 422
returned by the upstream never debits it.

```toml
[capability.overrides.bedrock]
unsupported = ["web_search"]
```

Feature keys come from the request's `tools` array: a trailing
`-YYYYMMDD` or `_YYYYMMDD` suffix on a built-in tool's `type` is
stripped, so `web_search_20250305` and a future `web_search_20251102`
both reduce to `web_search`; the computer tool (`computer_20250124`)
keys as `computer_use`, while `computer_toolset_*` keeps its own
`computer_toolset` key; user-defined custom tools contribute no key. If every chain entry is skipped this way, the router returns
`501 not_implemented` with the message `no provider in chain supports
features: <keys>`, where `<keys>` are only the keys of the request that
removed a target.

An OpenAI Responses client's freeform tool (`type: "custom"`) keys as
`custom`, unless it is declared directly in an `additional_tools` input
item, which gives it no key. A forced `tool_choice` keys as
`forced_tool_choice`, except one typed `custom`, `mcp` or like a hosted
tool: to move a request that forces a freeform tool, restrict `custom`.
A target whose format has no form for the freeform
tool is sent neither the tool nor a choice that needs it. If another
target in the chain would send it and is not itself restricted on that
key, a restriction on the first target applies as usual, and the request
moves on to the next target in the chain. That one may leave the tool out
too, so list a target that takes it next. If no other target would send
it, the restriction is set aside and the request runs without the tool or
the choice. A restriction on `custom` stays in force for a target that is
sent another tool typed `custom` (one with an `input_schema`), and one on
`forced_tool_choice` for the choices named
[below](#capabilityoverrides-is-the-durable-decision-surface).

A hosted web search tool counts per target. An OpenAI Responses client's
hosted tool (`web_search`, as Codex sends on every request) and
Anthropic's dated one (`web_search_20250305`) both key as `web_search`, and so
does a Chat client's `web_search_options`. OpenAI's three other names for the
tool are keys of their own
([see below](#search-tool-names-in-a-setting)). An
`openai-chat` or Bedrock target is never sent the OpenAI tool, and an
`openai-chat` or `gemini` target is sent neither (see
[WIRE-GOTCHAS.md](WIRE-GOTCHAS.md#anthropic-api-surface)). An
`anthropic-messages` or `openai-responses` target is sent both, except on
Bedrock Mantle: a Responses client's search goes to Claude
[in Claude's own form](#a-codex-web-search-on-a-claude-target), and a Messages
client's goes to OpenAI
[in OpenAI's own form](#a-claude-web-search-on-an-openai-target). A Chat
client's `web_search_options` is sent to both
[as their own search](#a-chat-clients-web_search_options). What a target
does with a web search also depends on what the request needs of it:

| The request | A target that is not sent the search | A target that is sent it and is restricted by `unsupported = ["web_search"]` | A target that is sent it and has a learned refusal |
|---|---|---|---|
| **Requires search**: `tool_choice` forces web search itself, or demands some tool call (`required`, `any`, or an allowed-tools list in `required` mode) and no other tool it allows would reach the target | left out of the chain | skipped | tried after the others |
| **Offers only search**: every tool is a hosted web search and `tool_choice` is `auto` or absent, as current Claude Code versions are reported to ask for a search | tried after the targets that are sent it, before those with a learned refusal | skipped | tried after the others |
| **Offers search beside other tools**, as Codex does on every request, or forbids tool calls, or asks for it by `web_search_options` | keeps its place and answers without it | keeps its place and is sent the request without the search | keeps its place and is sent the request without the search |

So `unsupported = ["web_search"]` skips a target for a request that
requires search or offers nothing else, and only leaves the search out of a
request that also carries other tools or asks for it by `web_search_options`.

When no target can be sent a search the request requires, the client gets
400 `invalid_request_error` naming `web_search` before any provider is
called. A request that only offers search is then served without one.

A search from the last row never moves a request by itself. After two kinds of
refusal routectl asks the same target again at once without the search, before
anything reaches the client:

- **The refusal names the search tool in words routectl recognizes.** It is
  remembered once a later attempt on that target succeeds without the search
  (see [when a repair is proven](#learned-capability-tempo-capability)), and
  later requests go out without it.
- **routectl does not recognize a 400 or 422 at all.** The refusal may be about
  the search or about something else, for example a bad domain list, so nothing
  is remembered and the next request carries the search again. Search results
  that went to Bedrock Converse as its own block are sent as JSON data first,
  and the search is left out only when that is refused too.

The second case has a cost. A target without a web search that says so in words
routectl does not know refuses one request on every turn. To avoid that, list
`web_search` as `unsupported` for the target: a request from the last row then
goes out without the search at once, and one that requires search or offers
nothing else skips the target. The setting has to
[name the type the client sends](#search-tool-names-in-a-setting). Any other
unrecognized 400 or 422 costs one more request too, for example Claude's answer that a prompt is too long.

Not asked again: a refusal routectl recognizes as being about something else,
such as a named request field, a context window or a content policy reported by
its error code, or another capability. A field among the tools, in
`tool_choice`, an `include` entry routectl added for the search, or the
`max_tool_calls` it wrote for the search's own limit does count as
the search's, and so does OpenAI's `unsupported_parameter` or
`unsupported_value` when no field is named. A member the client added to the
request or to a function tool is not the search's: routectl leaves that member
out and keeps the search. A refused member of any other tool, such as
`local_shell`, counts as the search's: the retry goes out without the search,
and when the provider refuses that too, the client gets the refusal.

The second attempt is one of the request's five repairs, and its own answer
counts: it can be repaired, move the request on, or reach the client. When the
five are used up, the search stays in and the refusal follows the usual rules
for fallback and learning. A recognized refusal of a search the request
requires, or offers alone, moves the request to the next target and is
remembered.

Listing `web_search`
in [`essential`](#global-essential-capabilities-essential), or in
`force_supported` for the target, keeps the search in the request, so a
refusal always moves it. A token count is never refused for a missing
search, and its target order does not depend on one.

#### Search tool names in a setting

OpenAI has four names for its search tool,
and each is a capability key of its own: `web_search`,
`web_search_2025_08_26`, `web_search_preview` and
`web_search_preview_2025_03_11`. `unsupported` and `force_supported` cover only
the names they list, whatever the target itself calls its search tool, so list
the type the client sends, or all four. Codex sends `web_search`. That name
also covers Claude Code's dated tool and a Chat client's
`web_search_options`. A learned refusal is kept under the client's name too.

#### A Codex web search on a Claude target

A Responses client's hosted web search goes to an `anthropic-messages`
target, with an API key or a Claude login, as Claude's own
`web_search_20250305`, and each search of the reply comes back as one
`web_search_call` item, whole and streamed. Codex offers search with nearly
every request, so most Codex requests to such a target now carry the tool. It
is left out when routectl remembers that the target refused it, when
`web_search` is `unsupported` for the target, when the client has a function of
that name, and when the request forbids tool calls. A target that refuses the
search in words routectl recognizes, or answers a 400 or 422 it does not
recognize at all, is
[asked again without it](#per-provider-capability-filter), on every turn in the
second case. Bedrock and Bedrock Mantle are still not sent it.

Checked once with a Claude login, one model and streamed replies: Claude ran
the search, its source link arrived, and the next turn was accepted by Claude
and, with the ChatGPT login, by OpenAI. A whole reply, an API key and domain
filters were tested against synthetic replies only.

- **A cached-only search becomes a live one.** By its source code, Codex
  searches only cached pages (`external_web_access: false`) unless it is set
  otherwise or runs with full access. Claude has no such mode: the search
  is converted all the same, and Claude then searches the live web. routectl
  does not log this. Codex's `indexed` mode, which opens only pages already in
  the index (`indexed_web_access`), loses that limit too; this one is counted
  like any other setting without a match. To send no search to a Claude
  target, turn web search off in Codex, or list `web_search` as
  `unsupported` for the target. Another client may
  [send another name](#search-tool-names-in-a-setting) for the tool.
- **Settings.** `filters.allowed_domains`, `filters.blocked_domains` and
  `user_location` carry over; an empty domain list is left out.
  `search_context_size`, `return_token_budget` and any other setting have no
  match and are left out and counted.
- **A forced search.** A `tool_choice` that names the search forces Claude's.
  An allowed-tools list that requires a call and allows only the search does
  too. For any other list see
  [Limiting a turn to some tools](PROVIDER-QUIRKS.md#limiting-a-turn-to-some-tools).
  Claude does not think in a request that forces a tool, so thinking is left
  out of one.
- **A function called `web_search`.** Claude tells tools apart by name, so
  beside a function of that name the hosted search is not sent. A request
  that requires the search then goes to the next target.
- **The reply.** Text, a search and more text arrive as a message item, the
  search item and a message item, in that order. An item names the query and
  the addresses found. In a stream it is sent when its result is complete. A
  failed search has the status `failed`. One whose result never came has
  `incomplete`, and a stream shows it at the end.
- **Citations.** Each page Claude cites is a `url_citation` in the
  `annotations` of the text it supports, with its address, its title (the
  address when Claude gives none) and the place of the cited text in its
  part: the position of its first character and the one after its last,
  counted in characters. In a stream it is sent when the cited
  text is complete. This holds for any reply of such a target to a Responses
  client, with or without a search in it. A citation of anything else than a
  page found, such as a document of the client's, is left out and counted.
- **A paused turn.** Claude can pause a long turn (`pause_turn`). The reply
  then has the status `incomplete` with the reason `pause_turn`, a stream
  ends with `response.incomplete`, and a search still open in it is
  `incomplete`. This holds for every provider that serves Claude. routectl
  does not continue the turn on its own. By its source code, Codex shows the
  text so far and then stops the turn with an error, where such a turn used
  to look finished. This has not been seen with a provider. A reply that was
  cut, filtered or refused also ends as `incomplete`: see
  [WIRE-GOTCHAS](WIRE-GOTCHAS.md), "A Responses client reads an unfinished
  reply as `incomplete`".
- **Left out.** Titles in the search item, the passages Claude quotes,
  everything it encrypts, and the blocks of its other server tools in a reply
  that searched.
- **Later turns.** Codex sends the item back with its history. A Claude
  target is not sent it, and no note takes its place: Claude still sees the
  answer it led to. An `openai-responses` target is sent it as Codex wrote
  it. The same holds for the citations: an `openai-responses` target is sent
  them, and every other target the text alone.
- **Reasoning after a search.** Reasoning Claude wrote after a search is not
  carried into the next request, whatever the target: a Chat target that keeps
  reasoning in its history does not get it either, and the
  [thinking cache](#thinking-cache-bounds) does not put it back. What Claude
  wrote before the first search of a turn is carried, and so are the text and
  the function calls. By Anthropic's documentation Claude checks its reasoning
  against what stood before it, and refuses the request when that is gone, as
  the search is.
  In the one request that checked this, one Claude model accepted such
  reasoning all the same; whether it used it is not known, and reasoning both
  before and after the search was not tried. routectl keeps to the
  documentation. With a fixed thinking budget, a turn left without any
  reasoning this way can be answered without thinking. The loss is counted.
  Two limits:
  - A redacted block anywhere in a reply keeps all of the reply's reasoning
    from the client, so its history carries none, not even from before the
    search. Only a stream that had already sent some when the block came
    leaves out the block alone. It sends none before the reply's first text or
    the first search result.
  - In a stream, reasoning written after a search that got no result is still
    carried, because the client is told of that search only at the end. This
    has not been seen from a provider. If Claude then refuses the conversation
    on every turn, an OpenAI model or a new session goes on.
- **A search beside a function call.** A search Claude asks for together with
  a function call is not run, and Claude has to ask again. The item then has
  the status `incomplete`.

#### A Claude web search on an OpenAI target

A Messages client's web search tool (`web_search_<date>`, as Claude Code
sends) goes to an `openai-responses` target, with an API key or the ChatGPT
login, as OpenAI's own `web_search`, and the reply comes back as Claude's
search blocks, whole and streamed. Bedrock Mantle is still not sent the
tool.

Checked with the ChatGPT login, one model and streamed replies: an offered and
a forced search ran and their pages arrived, and a Claude model accepted the
next turn. Whether a blocked domain is left out was not looked at. A whole
reply and an API key were tested against synthetic replies only.

- **Settings.** `allowed_domains`, `blocked_domains` and `user_location`
  carry over. A `tool_choice` that names the search forces it, unless the
  client has a function of the same name: the name then means the function.
- **A refusal.** When Claude Code offers the search beside its other tools and
  the target answers a 400 or 422 that routectl does not recognize, the target
  is [asked again without it](#per-provider-capability-filter), on every turn.
  routectl recognizes no refusal of the search from an `openai-responses`
  target. A request that only searches goes to the next target instead.
- **The limit on searches.** `max_uses` is sent as `max_tool_calls` with an
  API key, when search is the only built-in tool. It is not sent on the
  ChatGPT login, or beside another built-in tool, because `max_tool_calls`
  counts every built-in tool together. The model may then search more often
  than the client asked.
- **Results.** routectl adds `web_search_call.action.sources` to `include`
  to get the pages found. An `include` in `payload_extras` replaces that
  list, and without the entry every search reads as failed.
- **Titles.** In a whole reply a page has the title the answer cites it
  with, else its address. In a stream the title is always the address: the
  search is sent before the text that names its pages.
- **Failures.** A search that failed, never finished or came with no source
  list is shown as a failed search (`unavailable`), never as an empty one.
- **Left out.** Citations, which have no encrypted index Claude's format
  asks for, and pages the model opened or searched within.
- **Later turns.** These blocks go back to no target. Claude refuses a
  search result without its own encrypted copy, so they are left out of
  every Claude-format request; the answer they led to stays.

#### A Chat client's `web_search_options`

A Chat Completions client asks for a web search with the request member
`web_search_options`, an object that can be empty. An `openai-responses`
target, with an API key or the ChatGPT login, is sent OpenAI's own
`web_search` for it, and an `anthropic-messages` target Claude's own
`web_search_20250305`. This was tested against synthetic replies only: no
provider has been asked yet.

- **Offered, not forced.** OpenAI's Chat search models always search before
  they answer. Here the model decides, so an answer can come without a
  search. A target that has no search, or is known not to take one, keeps its
  place in the chain, also when the option is all the request asks for. With
  `web_search` in `essential`, or in `force_supported` for the target, a refusal
  moves the request instead.
- **If the target refuses the search** in words routectl recognizes, or answers
  a 400 or 422 it does not recognize at all, it is
  [asked again without the search](#per-provider-capability-filter). routectl
  recognizes no refusal of the search from an `openai-responses` target, so
  there this repeats on every request. To save the refused attempt, list
  `web_search` as `unsupported` for the target: that name covers this option.
- **A Chat target** is sent the option as the client wrote it, and no search
  tool. What it does with it is up to that provider.
- **A target that cannot search answers without it.** That is every Bedrock and
  Bedrock Mantle target that does not speak Chat, and every `gemini` one. So
  does one that routectl remembers refused it, and one that has `web_search`
  as `unsupported`. The loss is counted.
- **Settings.** `user_location` carries over. `search_context_size` goes to
  OpenAI; Claude has no match for it, so there it is left out and counted. So is
  any other member, and a value of a type the format does not have.
- **`tool_choice`.** The search is offered when `tool_choice` is `auto` or
  absent. A choice that demands a call, or lists the tools that may be called,
  means the client's own tools: a search the target runs itself would not meet
  it. With such a choice, or `none`, the request goes out without the search,
  as it would without the option, and the loss is counted.
- **A function called `web_search`** in the client's own `tools` keeps the
  search out at Claude, which tells tools apart by name. OpenAI is sent both. A
  request that already declares a hosted search tool is sent that one alone.
- **The reply.** The text is one `content` string. Its sources are the
  message's `annotations`, each a `url_citation` with the address, the title (the
  address when there is none) and the place in `content` it stands for: the
  position of its first character and the one after its last, counted in
  characters. Without a source there is no `annotations`. The search itself does
  not show, nor does anything Claude encrypts or quotes. Left out and counted are
  a citation of anything else than a page, one of a text that is not the text
  the client was sent, and sources past 256 KiB for one text part or 4 MiB for
  the reply. The text itself is never cut for that.
- **A turn Claude paused** (`pause_turn`) reads as finished, `finish_reason` is
  `stop`, as before. A Chat reply has no value for it.
- **In a stream** all sources come in one chunk, on `delta.annotations`, after
  the text and before the chunk with `finish_reason`, or before the error when
  the stream breaks. OpenAI's published chunk
  type has no such member, so a client that only knows that type may not show
  them. They come together because OpenAI's Python library fails on a second
  such list.
- **Claude's reasoning after a search.** What Claude thinks after the first
  search of a reply, also one that failed or did not run, reaches the client as
  plain `reasoning` text and gets no entry in `reasoning_details`. A redacted
  block has no text, so it is left out and counted. What Claude thought before
  the search keeps its signature. By Anthropic's documentation Claude checks
  signed reasoning against what stood before it, and the next request no longer
  holds the search. This follows the documentation and was not checked with a
  provider.
- **Later turns.** No Claude target is sent that text, on Anthropic's API,
  Bedrock Mantle or Bedrock, and each request that holds it counts the loss.
  [`history_reasoning = "preserve"`](#history_reasoning-reasoning-echo-back) does
  not change that: it keeps unsigned `thinking` blocks, and this is plain text.
  An `openai-responses` or `gemini` target is not sent it either. An
  `openai-chat` target is, if its settings keep reasoning. The sources in
  `annotations` go to no Claude target.
- **Not an object.** A `null`, a string or any other value asks for nothing. A
  Chat target is sent it as written; for every other target it is left out like
  any member of another format, and counted.

Every finished web search of an OpenAI reply is counted in `server_tool_use`,
whatever the client, so Codex searches show in the usage counts too.

#### Older capability lists

Config version 5 retired the per-provider and per-model
`unsupported_features` lists this used to be written as; write them as
`[capability.overrides]` entries instead (see
[Version 5 retires the capability lists](#version-5-retires-the-capability-lists)).

## Per-provider runtime gates

Each `[providers.X]` entry accepts five runtime-gate knobs set
directly on the `[providers.X]` table (the policy is flattened into
the provider entry -- there is no `[providers.X.runtime]` sub-table;
nesting one is refused as the [unknown key](#unknown-keys) `runtime`). All
accounting is per-attempt (not per-request).

| Field                          | Type       | Default         | Effect |
|--------------------------------|------------|-----------------|--------|
| `rpm_limit`                    | Option<u32> | None (disabled) | Maximum requests per minute to each model on this provider (each model's account, in a pool). When exceeded the router treats that model as a fallbackable failure and tries the next chain entry. Resolution order: per-provider > claiming pool > None. |
| `circuit_failures`             | Option<u32> | 5               | Trip the circuit breaker after this many consecutive failed attempts. Once tripped, the router skips that model (that model's account, in a pool) for `circuit_cooldown_ms`; other models on the same provider are not affected. Resolution order: per-provider > claiming pool > 5. `0` turns the breaker off and stops the walk: a provider `0` wins over its pool's value, and a pool `0` wins over the default. |
| `circuit_cooldown_ms`          | Option<u64> | 60000 (60s)     | How long to keep the circuit open once tripped. Resolution order: per-provider > claiming pool > 60s. Unused while the breaker is off. |
| `request_timeout_ms`           | Option<u64> | 1800000 (30 min) | Per-attempt timeout on complete and count-tokens requests; a stream that has committed content is not cut by it. Resolution order: per-provider `request_timeout_ms` > claiming pool > global `[retry] request_timeout_ms` > 1800000 (30 min). Per-alias retry overrides were removed in v0.6; to vary timeouts per route, split into distinct `[providers.X]` entries. |
| `stream_first_byte_timeout_ms` | Option<u64> | 300000 (5 min)  | Per-provider first-content timeout for streaming responses (content-free leading chunks do not satisfy it). Resolution order: per-model > per-provider > claiming pool > global `[retry] stream_first_byte_timeout_ms` > 300000 (5 min). |

`rpm_limit` is unlimited when no tier sets it. The circuit breaker is
on for every model and every account of a pool: with nothing configured, 5
consecutive failed attempts open it for 60s, after which one request
re-tests the seat. A failed re-test opens it for another window; only a
successful request closes it, so the status surfaces list the seat as
retrying, not recovered, until one does. Only rate-limit, server-error, overload, timeout and
network-error failures count, and every retry is its own attempt, so a
request that spends its `max_attempts - 1` retries on one seat can
debit it several times. Set `circuit_failures = 0` on a provider or pool
to turn the breaker off there.

A hot reload applies changed `circuit_failures`, `circuit_cooldown_ms`
and `rpm_limit` values (on a provider or a pool) to the running gates
without resetting them: the consecutive-failure count and an open or
half-open breaker carry, and the next failure is judged against the new
threshold. An open window follows a changed cooldown, except one opened
by an upstream reset, which keeps its own length. A raised or lowered
`rpm_limit` keeps the bucket's current level, capped at the new limit;
a newly set limit starts with a full bucket, and removing it makes the
gate unlimited at once.

When a model's `rpm_limit` keeps holding back requests that no other model
picks up, "Needs attention" on the dashboard, `/status/attention` and
`routectl doctor` list the model as `request_limit_reached`; see that kind
under [`/status/attention`](#needs-attention-list-on-statusattention) for the rule.

Example:

```toml
[providers.bedrock]
format                 = "bedrock-invoke"
cloud                  = { name = "aws", region = "us-west-2" }
credential             = "aws://chain"
auth                   = "aws-sigv4"
rpm_limit              = 60
circuit_failures       = 5
circuit_cooldown_ms    = 60000
request_timeout_ms     = 120000
```

### Local refusals

When routectl itself declines to send a request, because every target the
request could use is refused before any upstream contact, the client gets
HTTP 503 on chat completions, messages and responses. `error.type` (and
`error.code` on the OpenAI shapes) is one of these tokens:

| Token | Why the target was refused |
|---|---|
| `credential_unusable` | No usable credential seat (for example an empty pool). |
| `account_parked` | The credential's account is parked after the upstream rejected it. |
| `breaker_open` | The target's circuit breaker is open. |
| `rate_limited` | The target's own `rpm_limit` has no request left this minute. |

When several targets are refused for different reasons, the token is the
first one in that table. A `Retry-After` header carries the earliest known
recovery among the refused targets, rounded up to whole seconds and
clamped to 1-3600 s: the rest of an open breaker window, the time until
the RPM bucket holds one request again, or the rest of an account park.
It is omitted when no recovery time is known (an empty pool, a zero
`rpm_limit`, or a breaker or park whose one re-test request is in flight).
A stream whose SSE head already went out ends with one terminal error
event carrying the same token.

When the refused credential is a stored login, the message ends with
``run `routectl doctor` to see why``. It does not for an API key, or when
the token names another reason. When several targets are refused for the
reason the token names, one stored login among them is enough.

If a target was dialed and failed, its own error is returned instead. An
upstream 429 is passed through with the upstream's status and error type,
and its `Retry-After` rounded up to whole seconds and capped at 3600 s. A
token count stops at the first target whose breaker or RPM gate refuses it
rather than trying the next one. It answers 503 with that target's token,
or with the error of a target it dialed before the refusal.

## Retry and fallback defaults

Every failure class but an unknown one falls back to the next chain
entry or pool seat: chains and pools exist to fall back, so there is no
setting that turns it off. This is the safest default for
Cloudflare-fronted upstreams (opencode.ai, openrouter.ai, etc.), which
surface upstream-origin failures through extended 5xx codes (520-527,
530). A failure routectl cannot classify (an upstream status outside
every class below) stays terminal, and availability probes fail fast by
a built-in rule (`probe_max_tokens`, below). The one per-class setting
is how many times to retry the same target, `[retry.classes]`.

```toml
[retry]
max_attempts                  = 3
initial_backoff_ms            = 250
backoff_multiplier            = 2.0
jitter_ms                     = 50
request_timeout_ms            = 1800000       # 30 min per attempt
stream_first_byte_timeout_ms  = 300000        # 5 min to the first content
probe_max_tokens              = 1             # keep availability probes in their pool

# Same-target retry count per failure kind; a class named here takes
# this count in place of max_attempts.
# [retry.classes]
# server-error = 2                            # one same-target retry per request
```

`probe_max_tokens` (default `1`) marks availability probes. A request
whose `max_tokens` is at or below this value is treated as a probe --
Claude Code sends `max_tokens=1` quota/health checks to `/v1/messages`,
and their tiny output is never read. Whatever the failure of an attempt,
a probe is never retried on the same seat and never leaves the contiguous
run of chain entries for its `[models]` entry: it may move to another seat
of the same pool (a rate-limited seat does not mean the pool is out of
quota), and it never dials the failed seat again, even when the chain
names that pool a second time. Once the run is spent it returns the
error the exhausted-chain ranking below chooses. A seat that a local gate
keeps from being dialed (an open breaker, a rate limit, a parked
credential) is not a failed attempt: when that holds for every seat of the
run, a completion or stream probe may be answered by the next model entry
in the chain. A probe's native 429 or 529 is never counted
against the seat's circuit breaker, on completions, streams (before or
after first content) and `count_tokens` alike: the probe frees any
half-open slot it held and takes no failure debit or park. Every other
probe failure (a 5xx, a network error, a timeout) debits the seat like
any request's, so a broken seat is not hidden behind quota checks. Set
`probe_max_tokens = 0` to disable (no request is ever treated as a
probe).

### Same-target retry counts (`[retry.classes]`)

Most deployments need nothing here: the built-in class table below IS
the policy, and `max_attempts` (default 3) is the one knob it reads.
`max_attempts = N` allows at most N - 1 same-target retries per client
request, unless `[retry.classes]` sets another count for that class,
counted across the whole fallback walk: a retry spent on the first
chain entry is not available to a later one, so a single-entry chain
retries N - 1 times and a longer chain never more. A repair resend (the
router undoing or rewriting a field the upstream refused) and the retries
after a 401 have their own allowances and do not spend this count: one per
target, and one more when a stored login's token was replaced while the
request was out.

Which failures may be retried at all, and how far one reaches, is the
failure's scope, decided before any class leaf is read. A failure the
upstream returned for the request itself excludes every remaining
chain target it would hit the same way, for the rest of that request:

- A native 400 or 422 the classifier types as an exceeded context
  window excludes every remaining chain entry that sends the same
  upstream model id (the exact string: `us.` and `global.` forms are
  different ids), whatever its `[models]` nickname, provider or
  account. A larger-window variant on the same upstream id stays
  reachable only when its `[models]` entry declares a `context_window`
  strictly larger than the failed entry's; when either entry declares
  none, the variant is skipped too. An OpenAI Responses upstream that
  reports an exceeded context window as an in-stream `response.failed`
  event, or as an `error` event with code `context_length_exceeded` that
  ends the stream, is treated as this 400.
- A native 400 or 422 the classifier types as an unsupported feature,
  or whose message the capability matcher recognizes as naming a
  capability the model lacks (a Bedrock `ValidationException` naming a
  tool type, say), excludes its `[models]` entry: the walk can still
  reach another entry, even on the same origin with the same upstream
  id. This holds whether or not `[capability]` learning is on. The
  exclusion covers that entry's seats on every origin, pool members
  on another base URL included: a capability the model lacks is a
  fact about the model, not the endpoint that answered.
- An Anthropic "prompt is too long" 400 is not recognized as either,
  so it keeps endpoint scope.
- Codex's 400 that a model is not supported for the ChatGPT account that
  asked excludes only the refused target: another account on the same
  origin is still tried (see
  [`model_access`](#a-model-one-codex-account-may-not-use-model_access)).
- Any other native 400 or 422 excludes its endpoint (the provider's
  normalized origin): pool siblings and every other entry on that
  origin are skipped, and the walk reaches only another origin.
- A 429 the provider recognizes as a request-caused refusal rather
  than a rate limit (an Anthropic OAuth `rate_limit_error` whose
  message is the bare `Error`, with no `Retry-After` and no
  `anthropic-ratelimit-*` header) excludes its endpoint and debits its
  seat once.
- A reply routectl received and could not accept (a body that is not JSON,
  a member missing or of the wrong type) excludes the failed seat: it is
  not asked again, and the next target answers. See
  [A reply routectl refuses](#a-reply-routectl-refuses).
- Everything else (5xx, an unrecognized 429, 529, a network error, a
  timeout) is the failed seat's alone: it may be retried within the
  request-wide count, and the walk does not dial that seat again.

A repair comes first: when routectl can change the request to meet a
refusal, it asks the same target again, the second attempt without an
optional web search included, and this list applies to what is left.
Beyond that, none of these is retried on the same target except the
last, and a native 400 or 422 never debits the breaker. A request
whose targets were all excluded returns the error the exhausted-chain
ranking below chooses.

When no target serves, the request returns the error that says the
most about the request, ranked by failure class, highest first:

1. `context-window`
2. `bad-request`, `content-policy`
3. every other class: `feature-unsupported` (a refused reasoning
   replay included), `auth`, `rate-limited`, `overloaded`,
   `server-error`, `network-error`, `timeout`, `refused-reply`, and an
   unclassified error

A higher rank wins whatever the order; on an equal rank the later
error wins, so a walk that met only outages returns its last error.

One `bad-request` ranks below all of these: Codex's answer that a model is
not supported for the account that asked (see
[`model_access`](#a-model-one-codex-account-may-not-use-model_access)). It says
nothing about another account, so when one account refuses the model and
another target answers 503, the request returns the 503 in either order. When
every target refuses it that way, the client gets that answer. Any other 400
keeps its rank.

A refusal raised before dialing a target ranks below every dialed error,
whatever its class, so it never replaces an error from a target that
was dialed, whichever came first: a 503 followed by a fallback that
cannot carry the request returns the 503. Such a refusal is one the
router raises (an unknown provider, a tool pairing the target cannot
translate, a capability strip the request rules out, a client
credential the request lacks) or one a provider raises while building
the request for its wire (a part that egress cannot represent, a schema
past its limits). When every target refused, the last refusal is
returned. A refusal that ends the request still ends it: no later
target is dialed, and an earlier dialed error is what the client gets.
On a token count a 501, which says only that its target cannot count,
ranks like the account's model refusal above. It is returned in place of
a refusal that follows it, a local gate refusal included; a count that met
nothing but such answers gets routectl's own 501.

A local gate refusal (a breaker, rate limit or parked credential that
kept a target from being dialed) is returned only when the walk
recorded no other error. A breaker or rate-limit refusal ends a token
count, which then returns an earlier dialed error if there was one, else
that refusal.

A managed login that was dialed, answered 401 and had its refresh token
refused is returned as `credential_unusable`, except on an availability
probe, which gets the refresh error itself. It wins over any refusal
raised before dialing a target and over the account's model refusal
above, whichever came first, and any other error recorded from another
dialed target wins over it.

A managed login that cannot be used for any other reason is an `auth`
failure of that login alone, rank 3. Its token could not be renewed (no
connection, a timeout, an error answer of the token endpoint, or the pause
after such a failure). The walk goes on to the pool's next
login, then to the next model, whole, streamed and on token counts, both
when the upstream answered 401 and when the token had to be renewed
before the request could be sent. In the same request that `[models]`
entry does not dial the login again; a later entry on the same login
does, without a second token call. An availability probe stays with the
logins of its own entry. The login is neither parked nor marked unusable
and its breaker counts no failure, so later requests try it again. One
case differs: when an attempt's own time limit runs out while a token is
renewed before sending, it is a `timeout` like any other and counts at
the breaker. A login that is missing or cannot be read is marked unusable
instead; see "A login outside a pool" under
[Credential pools](#credential-pools-multiple-accounts-per-provider).

After a 401 the request waits for the renewal as long as an attempt may
take (`request_timeout_ms`, for a stream `stream_first_byte_timeout_ms`),
counted from the 401, and then goes on; the renewal is finished for later
requests. The wait is per login, so a request that meets several rejected
logins while the token endpoint does not answer waits for each in turn. A
token call itself ends after 30 seconds; a refreshed login that waits for a
locked `credentials.json` is waited for until the time limit of the attempt.

An error held across a same-target recovery (a 401 refresh, a repair
resend) is replaced by the second attempt's error when that attempt was
dialed, and kept when it was refused before dialing.

Every attempt is still logged; see the exhausted-chain WARN in
[LOGGING.md](LOGGING.md).

Every upstream failure classifies into one of ten config-facing
classes (`crates/routectl-router/src/class_policy.rs`), into
`refused-reply`, which has no config key, or into no class at all
(unknown). Each class resolves to a `(retry_cap, falls_back)`
pair via `RetryPolicy::resolved_class`, and separately either debits
the per-seat circuit breaker's health accounting or does not -- a fixed
set, independent of the retry/fallback decision:

| Class (key) | Retry-same cap | Falls back? | Debits breaker? |
|--------------------|------------------------|--------------|-------------------|
| `rate-limited` | `max_attempts` | yes | yes |
| `server-error` | `max_attempts` | yes | yes |
| `overloaded` | `max_attempts` | yes | yes |
| `timeout` | `network-error`'s cap | yes | yes |
| `network-error` | `max_attempts` | yes | yes |
| `auth` | 0 | yes | no |
| `bad-request` | 0 | yes | no |
| `content-policy` | 0 | yes | no |
| `context-window` | 0 | yes | no |
| `feature-unsupported` | 0 (reserved -- see below) | yes | no |
| `refused-reply` (not nameable) | 0 | yes | no |
| unknown (not nameable) | 0 | no | no |

`timeout` is a router-imposed attempt deadline: a completion or token
count that outlived `request_timeout_ms`, or a stream with no content
within `stream_first_byte_timeout_ms`. `network-error` is a transport
failure (a refused or reset connection, a TLS or DNS failure). Both carry
the internal upstream status 0, which means no upstream HTTP failure status
was recorded; they are its common causes, not the only ones. Both reach the
client the same way: HTTP 502 with the message `upstream error (HTTP 0)` when
the request fails before a response has started, otherwise a terminal
in-stream error (a stream whose first-content wait outlasts the early-flush
grace has already started its response).
The class tells them apart: `timeout` or `network_error` in the logs, and
`timeout` or `network-error` in the usage ledger's `resolved_class`. The
`/status/usage` error breakdown (`errors_by_class`) counts inference
requests only, so a token-count deadline appears in the ledger and the
logs but not there. Without its own count,
`timeout` takes the resolved `network-error` cap, so a config that sets
only `network-error = 0` also stops same-target retries after a
deadline; `timeout = <n>` (zero included) overrides that for deadlines
alone. Only a completion retries the same target: a stream or a token
count whose deadline expires walks on to the next target whatever the
cap.

To change one class's same-target retry count, name it under
`[retry.classes]`:

```toml
[retry.classes]
server-error = 3    # a cap of 3 allows 2 same-target retries per request
overloaded = 0      # never retry the same target; walk on immediately
```

A class not named keeps its cap from the table. A count only narrows
what the scope rule allows: it is compared with the request-wide retry
count, it never re-enables a same-target retry the scope rule forbids,
and it never admits a target a failure excluded, so a raised
`bad-request` count resends nothing. No count changes whether a class
falls back.

**Breaker debit is not configurable per class.** The "debits breaker?"
column is a fixed set (`RateLimited`, `ServerError`, `Timeout`,
`NetworkError`, `Overloaded`) baked into the router's `class_debits`
predicate (`crates/routectl-router/src/router/outcome_rule.rs`); no
`[retry.classes]` count changes whether a class counts against a seat's
health.

`feature-unsupported` is RESERVED: `[retry.classes] feature-unsupported`
is rejected at config load (`validate_class_policy`,
`crates/routectl-router/src/factory/validate.rs`). The built-in row
above already governs it.

The earlier forms (the three per-status `[retry]` caps, and the
`retry` and `fallback` leaves of a per-class sub-table) are refused at
load by name, each line naming what to write instead: see the `retry.*`
rows of [Retired config keys](#retired-config-keys).

#### Precedence

One failure decision governs retry and fallback for every status, in
this order: the failure's scope (above) and the probe rule set what the
request may still do; the class's retry cap (`resolved_class`,
including any `[retry.classes]` count) then only narrows it. A chain
entry with no provider at all is walked past before any attempt,
independent of class.

#### A reply routectl refuses

When a provider answers with a success status and routectl cannot accept the
reply, the request moves on to the next target without asking the same one
again. The rule is the same for every provider format, for a whole reply and for
a stream, as long as nothing of the answer has reached the client. After that
the stream ends with an error, as it does for any other failure. The breaker of
the target is left alone: one bad reply does not say that the account cannot be
reached.

- A reply whose bytes stopped before its end is not refused. It is a
  `network-error`, for a whole reply too: retried, then answered by the next
  target, and counted by the breaker.
- A reply over routectl's size limit is a `server-error`, as before.
- On a token count, a refused reply moves on to the next target that can count.
  A cut one is a network error, which debits the breaker and ends the count.
- With no next target the client gets HTTP 502, or a stream that has started
  ends with an error event.
- `[retry.classes]` has no key for it, since the same target is never asked
  again.

The log names what was wrong with the reply, also when another target answered:
see [Why a reply was refused](LOGGING.md#why-a-reply-was-refused). The usage
database has `refused-reply` in `resolved_class` when the request failed with it,
and `/status/usage` counts it under that name in `errors_by_class`.

#### A stream that ends without content

When a streamed reply ends before any text, reasoning or tool call, its finish
reason decides:

| How the stream ended | What happens |
|---|---|
| The model refused, or a filter or guardrail blocked the reply | The client gets that ending, as it does for a whole reply. No other target is asked and the breaker counts nothing |
| The output token limit was reached | The same |
| An ordinary end, a full context window, or a reason routectl does not know | The next target is asked, and the breaker of the first counts a `network-error` |
| No reason, or a cut connection | The same |

With no next target the last two rows give the client HTTP 502, whose message
names the finish reason if there was one, or a general error event in a stream
that has started. A reply with several choices is the answer when
every choice that finished was refused, blocked or cut at the limit. The usage
database records an answered one as `ok`, with its finish reason and tokens. A
whole reply without content is always the answer. For the log, see
[An empty stream in the log](LOGGING.md#an-empty-stream-in-the-log).

### Honoring upstream resets (`max_honored_retry_after_ms`)

When an upstream rate-limits or overloads (429/503/529) and tells
routectl WHEN it resets -- via the `Retry-After` header, or the Codex
`usage_limit_reached` `resets_at` / `resets_in_seconds` fields --
routectl honors that reset instead of re-probing on the flat backoff
schedule. A small reset is folded into the next in-loop retry sleep;
a larger one parks that model's circuit breaker (that account's, in a
pool) open until the reset elapses, so the fallback chain skips that
exhausted seat rather than hammering it.

| Field                       | Type        | Default     | Effect |
|-----------------------------|-------------|-------------|--------|
| `max_honored_retry_after_ms`| Option<u64> | 3600000 (1h)| Ceiling on how long an upstream reset hint can park a provider. Caps BOTH the in-loop honored sleep and the breaker park, so a hostile or buggy upstream cannot pin a seat open indefinitely. |

```toml
[retry]
# Cap an honored upstream reset at 30 minutes (default is 1 hour):
# max_honored_retry_after_ms  = 1800000
```

One rule decides what a failed attempt carrying a reset does to the
seat's breaker, and it is the same on completions, streams and
`count_tokens`:

- A reset larger than 5 seconds, clamped to
  `max_honored_retry_after_ms`, parks the provider via the circuit
  breaker -- the request itself falls over to the next chain entry
  immediately rather than waiting (`count_tokens` never falls over on a
  health error; it returns the error).
- A reset at or below 5 seconds takes the ordinary threshold-gated
  failure debit, exactly as an error without a reset does.
- A probe request (`max_tokens` at or below `probe_max_tokens`) never
  parks. A probe's 429 or 529 takes no debit at all, whatever its
  reset; a probe failing any other way follows the normal class-based
  rule (a debiting class takes the ordinary debit, a non-debiting one
  such as a 400 takes none).

Once a stream has delivered content, an error frame arriving later is
settled once, by the same rule as a failure before content and on its
built-in class: a debiting class
(rate-limit, server error, timeout, network error, overload) takes the
ordinary debit or parks on a large reset as above, a non-debiting class
(auth, bad request, content policy, context window, unsupported
feature, a refused reply) takes none, and a probe stream keeps its
exceptions (its 429 or 529 leaves the breaker untouched, and it never
parks).

Completions additionally fold a reset at or below 5 seconds into the
next same-provider retry sleep (it never blocks the request thread
beyond that). Streams and `count_tokens` do not retry the same
provider, so there the reset only decides park versus debit. Recovery
after a park still flows through the breaker's single half-open probe.
The resolution and clamp live in `RetryPolicy::max_honored_retry_after`
and the router's `rate_limit_reset_hint` / `breaker_outcome`
(`crates/routectl-router/src/config/schema.rs`,
`crates/routectl-router/src/router/outcome_rule.rs`); the router applies
the outcome in `apply_breaker_outcome`
(`crates/routectl-router/src/router/runtime_gate.rs`).



## Proactive context-window gate (`[window_gate]`)

Before dispatch, routectl estimates the request's token size and skips
fallback-chain targets whose configured context window cannot hold it,
so an oversized request avoids a doomed round trip on a small-window
entry. This runs after the capability pre-filter, as the second chain
filter pass.

A target is skipped when

```text
estimate + output reserve + 1024 > context window
```

The context window is the target model's
[`context_window`](#context-window-and-output-ceiling) and nothing else:
routectl never takes a window from outside data. A model without one is
never skipped. Set `context_window` on every model in a gated chain
(the gate only acts on targets that have one), and above all on a
small-window fallback, which is the target the gate exists to step past.

The window is total context, so the upstream sets the output limit aside
before any input fits; the output reserve accounts for that. It is the
request's own `max_tokens` when the client sent one, otherwise the
model's configured `max_output_tokens`, otherwise the 64000 tokens
the `anthropic-api` and `bedrock-invoke` egresses send when the client
sets none, otherwise 0 (an egress that forwards an omitted limit as
omitted). A ceiling learned from an upstream refusal is not part of the
reserve, so the reserve can overstate what is sent, which only makes a
skip more likely, never less. The 1024 tokens are a fixed headroom, not a
fraction of the window, so a 1M-window target is not held to a smaller
effective size than a 200k one: on a 1M window with a 64000-token
reserve, a request estimated at up to 934976 tokens is kept.

It is a best-effort filter, not a guarantee. A skip requires a
configured window and a non-final target, so several cases still
dispatch: a target with no
`context_window`, a chain of one, a chain whose every target
overflows, and any request the estimate undercounts. Each of those falls
through to the reactive path below.

The gate can never be the reason a request has nowhere to go: it has no
empty-chain error path. A chain of one is returned untouched before any
estimate is computed, a target with no configured window is
kept (an unknown fact never enables a skip), and a chain whose every
target overflows is returned unchanged so the caller sees exactly
today's upstream error rather than a routectl-invented one.

The optional `[window_gate]` block is the **global** switch. The gate is
off by default: a missing block, or a block with no `enabled` key,
leaves it disabled. Opt in with `enabled = true`.

```toml
[window_gate]
# Master switch for the proactive context-window gate. Default false.
enabled = true
```

- **`enabled`** (bool, default false) -- the master switch. When
  `false` the gate returns the resolved chain before it computes
  anything: no estimate, no chain reordering, no `window_gate_skip`
  WARN, and no movement in the skip counter. Turning it off is
  byte-identical to running with no gate at all, which is what makes
  switching it back off a safe first move when you suspect the gate is
  mis-routing.

**The gate is a fast path, not the safety net.** Disabling it leaves
reactive classification and fallback fully intact: an upstream that
rejects an oversized request is still classified and still falls over to
the next chain entry per the
[retry and fallback](#retry-and-fallback-defaults) table. With the gate
off you pay one doomed round trip for the rejection instead of skipping
it in advance; you do not lose the recovery.

Which class the rejection lands in depends on what the upstream sent.
The `context-window` class is assigned only when the error envelope
carries a recognized context-window token (for example the
OpenAI-compatible `context_length_exceeded`); a 4xx that carries no such
token is classified `bad-request`. Note the Anthropic-family token set
is empty today, so an Anthropic oversized-request rejection arrives as
`bad-request`. This matters if you have narrowed fallback per class:
retaining `context-window` fallback while disabling `bad-request`
fallback does not, on its own, guarantee an oversized request falls
over.

**One field deliberately.** The gate's 1024-token headroom is a baked
constant, not an operator knob. A margin tuned per deployment turns a
routing decision into a support surface, and both error directions are
already survivable: an underestimate misses a skip and costs one round
trip, while an overestimate is a re-route among configured windows rather
than a denial. The switch above is the whole operator surface; if the
gate misbehaves, the answer is off, not retuned.

**Hot-reloadable.** `[window_gate]` is classified alongside the other
hot-reloadable sections
(`crates/routectl-cli/src/config_classify.rs`): the flag is read per
chain resolution, so a live config swap -- an editor save the daemon's
file watcher picks up, or a `routectl config set window_gate.enabled
false` -- applies to the next request with no restart and no
confirmation prompt.

An unknown key inside the block fails config load rather than being
silently ignored, so a typo is reported by `routectl config check`
instead of leaving the gate quietly at its default.

Whether the gate is acting is observable in the log: a throttled
`window_gate_skip` WARN (at most one line per minute per process) names
the first skipped target with the estimate, the corrected figure the
decision actually used, the output reserve, the target's configured
window, and the running skip total.
Routectl-internal identifiers and token figures only -- never anything
from the request body.

## Learned token-estimate correction

The gate above compares its estimate against a target's configured window,
and that estimate is serialized bytes over four -- wrong per model, and
wrong *differently* per model. routectl measures that per-model error
from traffic it has already served: a request that completes
successfully and whose upstream reported a nonzero prompt total
contributes the estimate routectl used paired with that
cache-inclusive total, and those pairs reduce to one multiplicative
correction per lane. A lane is `(provider kind, upstream model id)`:
the `upstream` the request was sent with, not the nickname you declared
under `[models.X]`. Two nicknames that send the same upstream on the same
provider kind share one lane (a direct entry and a passthrough entry for
one model learn together), every seat of a pool shares its model's lane,
and renaming a nickname keeps the lane's evidence. The same upstream on
two provider kinds is two lanes. A forwarded-credential target sends the
client's requested model, so that is the lane it reads: it uses the
correction an own-credential target serving that same upstream learned.
A request served on a forwarded credential contributes nothing; only
own-credential traffic writes lane evidence. A failed or partial request contributes nothing either:
there is no trustworthy pairing between what was estimated and what the
upstream actually charged for.

The correction has exactly two readers: the proactive context-window
gate's comparison, and the Anthropic context meter's `calibrated` opening
tier (the estimate a streamed turn's first `message_start` shows when no
better source applies). It never changes the bytes sent upstream, never
changes the estimate figure persisted to the usage ledger, and never
feeds the reduction path. Above 1.0 it means the
estimator under-counts this lane, so the corrected figure is larger and
the gate is more willing to skip a small-window target; below 1.0 it
means the estimator over-counts, so the gate is more willing to admit a
target it would otherwise have skipped.

The correction always applies; no config key turns it off.

**Always on is safe because a cold lane corrects nothing.** A lane
produces no correction until it has accumulated real evidence, so a
fresh install gates on the raw estimate. Every refusal collapses to the
same uncorrected path: an unseen lane, a lane
with too few recent samples, one whose samples are all too old, one
whose distinct callers are too few, and one whose reduced ratio landed
outside the sane band. That last case is **refused, not clamped** -- a
ratio that extreme is evidence a lane is mis-keyed or fed garbage, not
evidence of a genuinely extreme correction, and clamping it to the bound
would let a mis-keyed lane still move a routing decision.

**The gate switch is the operator surface.** With `[window_gate]
enabled = false` (the default) the correction is never consulted for
routing, because the gate returns the chain before it computes any
estimate. routectl keeps recording evidence into the per-lane store and
persisting the estimate/actual pairs to the usage ledger either way.

**No tuning knobs.** The reduction's sample floors (a minimum count of
recent samples and a minimum count of distinct callers before a lane may
produce a correction), the age bound past which a sample stops counting,
and the sane band a reduced ratio must land inside are all **baked
constants, not operator knobs**. A band tuned per deployment turns a
routing decision into a support surface, and the fallback in every
direction is the uncorrected estimate rather than a denial. If the gate
misbehaves, the answer is `[window_gate] enabled = false`.

Two properties of the reduction are worth knowing even though neither is
configurable. It groups samples by caller and takes a median of the
per-caller medians, so one long-running conversation cannot define a
lane's correction by its volume alone -- and because every request
arriving without a session key shares a single caller group, a lane fed
only keyless traffic never clears the distinct-caller floor and stays
uncorrected. A key routectl derives for a harness that sends none (see
[conversation id sent upstream](#conversation-id-sent-upstream)) counts as
a session key here. And the evidence survives a restart: the daemon warms the
lane store from the usage ledger at startup (bounded to samples young
enough to still count), while a hot reload carries the live in-memory
store across instead of re-reading history.

**Across a reload.** The lane store is preserved across a live config
swap. A
lane is dropped when no own-credential model of its provider kind sends
its upstream under the new config: pointing a nickname at a different
upstream reads that upstream's own (possibly cold) lane, and the old
upstream's lane goes once nothing serves it. The startup warm applies the
same rule to ledger rows, whatever nickname recorded them.

Whether a correction is moving a decision is observable in the gate's
own throttled `window_gate_skip` WARN, which reports both the raw
estimate and the corrected figure the decision actually used. They are
equal on an uncorrected lane, and their divergence is the only way to
see a learned correction move a skip. The startup warm logs its own
tally: rows loaded, rows accepted, rows rejected, and how many lanes
came back calibrated.

**The context meter's ratio tiers are separate.** The Anthropic context
meter also learns real-to-raw input ratios, per conversation and requested
model (`session_ratio`) and per requested model (`model_ratio`), to correct
the opening count a streamed turn shows. Those ratios live in their own
in-memory store: they never write lane evidence, never feed this
correction, and the window gate never reads them. A gate decision is the
same whatever the meter has learned.

## Pace placement on seat pools

On a multi-seat pool running `sticky-least-loaded`, a NEW conversation's
seat is chosen from each credential account's usage readings: the quota
headers upstreams return on every response and, for an account that
carries no traffic, the vendor's usage endpoint (see
[Background usage poll](#background-usage-poll)). Anthropic and Codex
accounts are ranked by the same rule. A request without a session key is
placed the same way, without a pin. A key routectl derives for a harness
that sends none (see
[conversation id sent upstream](#conversation-id-sent-upstream)) is a
session key here: that conversation is pinned like any other.

`sticky-least-loaded`, the default, is the only strategy this applies to.
A pool set to `fill-first` places exactly as it always has and never reads
an account's usage, *deliberately*: draining one seat is what that setting
asks for.

**The pace of an account.** For each of the account's relevant usage
windows, routectl divides the room left (`1 - used`) by the fraction of
the window still to run (time to its reset over its length). A window
with 60% left and half its time to run paces at 1.2: it can take more
traffic than it has so far. A window that has not started paces at 1.0,
whatever its length. The account's score is its slowest relevant window,
so a nearly exhausted weekly window is never hidden by a fresh five-hour
one.

The relevant windows are every account-wide window plus the per-model
windows that limit the conversation's upstream model. Per-model windows
are matched through a closed table: Anthropic's `opus` window counts for
upstream ids beginning `claude-opus-`, and `sonnet` for `claude-sonnet-`.
A window with any other scope (a Codex extra limit such as
`codex_<limit>`, or a scope routectl does not know yet) does not count for
placement; it is listed on `/status/accounts` and logged once per scope
(`placement_scope_ignored`, see [LOGGING.md](LOGGING.md)).

**Standing.** Each eligible seat stands in one of three tiers, decided in
this order:

1. `low_room`, score 0, when the account's billing reported overage within
   the last 7 minutes.
2. `roomy`, score 1.0, when the account's latest usage report, no older
   than 7 minutes, says it has no usage windows and no window it stopped
   reporting still binds (below).
3. `unread` when no relevant window is held, or when any relevant window's
   reading is stale: older than 7 minutes, or a running window past its
   reset (the same stale rule `/status/accounts` shows).
4. `low_room` when a relevant window has less than 10% room left (exactly
   10% is roomy).
5. `roomy` otherwise.

A running window that a later usage report stops reporting is not taken
as gone: it still binds placement, scored on its last reading and aging
from that reading under the same 7-minute rule, so a usage report that
drops a nearly exhausted window (Anthropic `"seven_day": null`, a Codex
body without `secondary_window`, a missing `seven_day_opus`) never makes
the seat look roomy. A per-model window still counts only for its model
family. Such a window binds until its reset or until a reading for it is
accepted. A higher reading on a reset no earlier than the window's
(within 5 minutes or later), or one within 2 percentage points on the
same reset, is accepted at once; a lower or unstarted one, or one whose
reset is more than 5 minutes earlier (a running window cannot end early),
is refused as `contradictory` until three consecutive readings agree,
exactly as for a
window still reported, so one report that drops a window followed by
one low reading never makes the seat look roomy. Any window other than
the five-hour also stops binding once three usage reports in a row have
omitted it, so a window the vendor really removed stops counting after
about three polls.

A birth takes the best tier (`roomy` over `low_room` over `unread`), then
the highest score rounded to two decimals (half to even), so seats whose
scores fall in one 0.01 bucket tie. A tie is broken as before: the most
RPM headroom, then a deterministic rotation, so a burst of new
conversations spreads across the tied seats and never reaches a seat in a
lower bucket. Placement never refuses a request: an unread or
low-room seat still takes a conversation when nothing better is eligible.
The health filters run first and are unchanged: a parked, breaker-open or
unusable seat is never chosen for its readings, and a closed breaker is
preferred over a half-open one.

**When there is nothing to rank.** A pool none of whose seats has a
credential account the meter can read (no OAuth login) places exactly as
before: headroom and rotation. A fresh process has no readings (the
stored history is never loaded back), so every seat stands `unread` and a
birth also falls to headroom and rotation until a poll or a response
brings a reading; a request without a session key keeps the fill-first
walk while no eligible seat has a fresh reading. With the background
usage poll switched off, an idle account goes `unread` 7 minutes after its
last response.

**Established conversations stay put until their seat is out for long.**
A pinned conversation keeps its seat whatever its readings say, so its warm
prompt cache is never given up for a usage figure. It is re-placed only
when its seat will be out for at least 5 minutes (the shortest prompt-cache
lifetime): the seat's credential is unusable, or its account is parked or
its breaker is open with at least 5 minutes of that outage left and no
re-test in flight. The move ranks the other eligible seats exactly as a
birth ranks the pool (same tiers, same scores for the conversation's
upstream model, then RPM headroom and the rotation) and pins the
conversation there. With no eligible seat, it stays.

A seat that refuses for less than that does not move anyone: the local RPM
limit running dry, the 60 s baseline breaker cooldown, a breaker ready for
its half-open probe, a probe or re-test in flight, or an outage whose end
is not known. The request then walks the pinned seat first and the gate
and fallback order handle it, as before.

Re-placement happens every time the condition holds, not once per
conversation: a conversation moved from A to B moves again by pace if B is
later parked for 10 minutes. Nothing records where it has been, so it may
return to A then if A ranks best. A recovered seat never pulls a
conversation back on its own: a seat that can serve is never re-ranked.
Pins live in memory; a hot reload keeps them, a restart drops them.

Placement always applies; no config key turns it off, and there are no
tuning knobs. A pool that should not place by usage sets
`seat_selection = "fill-first"`.

`/status/accounts` shows the ranking a birth would use right now, per pool
and upstream model, and the placement counts since start (`placement`, see
[Account readings on `/status/accounts`](#account-readings-on-statusaccounts)).

The per-request seat-selection decision vocabulary (`birth_pick` /
`sticky_stay` / ... , see
[credential pools](#credential-pools-multiple-accounts-per-provider)) is
unchanged: placement changes which seat a birth picks, never how that
decision is named.

## Per-model knobs

### Removed model keys

`supports_adaptive_thinking`, `effort_levels` and `max_thinking_budget`
are no longer `[models.X]` keys. A config that still
carries any of them is refused at load, reload and every config edit,
with one message listing every `models.<nick>.<key>` path (values are
never echoed) and what now decides that behavior (see
[Retired config keys](#retired-config-keys)). Delete the lines by hand.

| Removed key                  | What decides it now                                                           |
|------------------------------|-------------------------------------------------------------------------------|
| `supports_adaptive_thinking` | client thinking is forwarded; effort alone adds no thinking                   |
| `effort_levels`              | refused effort levels are learned per lane                                    |
| `max_thinking_budget`        | client thinking budgets are forwarded                                         |

A client's Anthropic `thinking` object (`enabled`, `adaptive`, `disabled`,
`between_tools`, `display` included) is forwarded as sent; a model that
refuses `enabled` thinking is repaired and learned per lane (see
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#anthropic-opus-47-and-any-future-adaptive-thinking-models)).
A request with an effort and no `thinking` object ships no thinking. An
effort level reaches the upstream unclamped until a refusal teaches the
lane which level to use instead. An `enabled` budget is forwarded whatever
its size; a budget routectl translates from another dialect is fitted under
the output ceiling below.

#### Context window and output ceiling

Two `[models.X]` keys state the model's token limits. routectl never
takes either from outside data, so set them yourself:

```toml
[models.sonnet]
provider          = "anthropic"
upstream          = "claude-sonnet-5-6"
context_window    = 1000000  # total tokens, input plus output
max_output_tokens = 128000   # sent as max_tokens when the client omits it
```

- **`context_window`** (u32, optional, `0` refused at load) -- the
  model's total context window. The
  [window gate](#proactive-context-window-gate-window_gate) skips the
  model when a request cannot fit, and `GET /v1/models` reports it as
  `context_length`. Unset: the gate keeps the model and `/v1/models`
  omits `context_length`. Set it on every model in a gated fallback
  chain, and above all on small-window models.
- **`max_output_tokens`** (u32, optional, `0` refused at load) -- the
  output ceiling used when the client sends no `max_tokens`. Set it on
  any model whose real ceiling is below 64000, so a request is not
  refused, and on any model that allows more than 64000 when you want
  long outputs without a client limit.

A zero for either key is refused at load, reload and every config edit,
naming the dotted `models.<nick>.<key>` path.

The `max_tokens` value the Anthropic-shape egresses (`anthropic-api`,
`bedrock-invoke`) send when the caller omits the field resolves at
dispatch:

1. `request.max_tokens` -- caller-supplied value always wins.
2. `[models.X] max_output_tokens`.
3. `64000` -- hardcoded baseline.

A learned output ceiling then caps the result. When a lane has learned
the model's limit from a refusal that named it (see
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#bedrock-any-region)), a value
above that ceiling is lowered to it before the request is sent, whether
it came from the client or, on `anthropic-api` and `bedrock-invoke`,
from this chain. On `bedrock-converse` a learned ceiling lowers only a
client value. With none, Converse sends no `maxTokens` unless the shipped
thinking is the legacy `enabled` shape, where it sends this chain's value
(`max_output_tokens`, else `64000`) uncapped by any learned ceiling;
otherwise no limit appears on the wire. A value at or below the
ceiling ships unchanged: a learned ceiling never raises a limit. When the
provider refuses the learned ceiling and names a lower limit, the request
is sent again at that limit. A limit is learned, as the first one or in
place of the learned one, once it is
[proven](#learned-capability-tempo-capability), even if the request then
fails. Until then an earlier learned ceiling stays. A
limit below 4096 serves the one request that was refused and is not learned.
The ceiling rises again by decay only: it lapses after
[`decay_hours`](#learned-capability-tempo-capability) and the next
refusal learns it again. Lowering a client value is recorded as a lossy
repair; lowering the value routectl filled in is not, since the client
asked for no particular limit.

A client's output limit below the provider's minimum is raised instead. On
`openai-chat` and `openai-responses` providers and on `bedrock-converse`,
when the refusal names the minimum in the one form
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#bedrock-any-region) describes, the
request is sent again at that minimum. The raise never passes the model's
`max_output_tokens`, or `64000` when none is set; a refusal naming a higher
minimum is handled like any other, by a fallback target or else as the
provider's error to the client. It is recorded as a lossy repair and nothing
is learned from it, so a client that always sends such a small limit pays one
extra call for each repair, on every request. A fallback target gets the
client's own limit.
Bedrock Mantle lanes and the `openai-responses` codex OAuth lane raise
nothing. A raised availability probe is still treated as a
[probe](#retry-and-fallback-defaults).

A Messages client's `thinking.budget_tokens` below the provider's minimum is
raised the same way on `anthropic-messages`, `bedrock-invoke` and
`bedrock-converse` providers. The budget is sent as the client set it; when
the refusal names the minimum in the one form
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#bedrock-any-region) describes, the
request is sent again at that minimum. The minimum must be below the output
limit that is sent, and no output limit is raised to make room, so a request
with `max_tokens` 500 and a budget of 200 is not repaired: its refusal is
handled like any other, by a fallback target or else as the provider's error
to the client. A token count is repaired too. There the minimum must be below
the output limit the completion would carry: the client's, or the one filled
in when the count names none. A count that succeeds therefore says nothing
about a completion sent with a smaller limit. The raise is recorded as a
lossy repair and nothing is learned from it, so a client that always sends
such a budget pays one extra call for each repair, on every request. A
fallback target gets the client's own budget. Bedrock Mantle lanes raise
nothing.

A `temperature` outside the range the provider names is moved to the nearest
allowed value on `openai-chat` providers, Bedrock Mantle excepted. The value
is sent as the client set it; when the refusal has one of the two forms
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#openai--o-series--gpt-5) describes and
excludes the value sent, the request is sent again at the bound it passed, a
stream only before its first content, and within the request's allowance of
five repairs. A value the target refused is not sent to it again for that
request. A refusal in one of these forms whose range allows the value sent, or
that repeats another value, changes nothing, even when `error.param` names
`temperature`. Every message that is not exactly one of the two forms, one
with other numbers included, is handled as before. The change is recorded as a
lossy repair and nothing is learned from it, so a client that always sends
such a value pays at least one extra call each time. A fallback target gets
the client's own temperature. A learned drop of `temperature` is neither
cleared nor renewed by such a refusal. While the drop acts, requests go out
without the field; when one of them carries it to test the drop again and
draws such a refusal, that request is sent again without the field instead of
at the bound.

`routectl doctor`'s **Model knobs** section names, for every configured
model, the ceiling it sends and whether that is `model-config` (its
`max_output_tokens`) or `learned` (a learned ceiling that lowers what would
otherwise be sent); a model on the egress baseline reads `sends 64000 when
the client sets no limit`, and one on an egress that sends no limit of its
own reads `no default limit`.

**Spend note.** Reasoning tokens add to what a request costs; how they
are billed is each provider's own rule. A Chat Completions or Responses
reasoning effort reaches a Claude model as `adaptive` thinking with
`output_config.effort` (`minimal` sent as `low`), and `reasoning.enabled =
true` with no effort or budget as `adaptive` thinking with no effort (the
model's default effort): the model sizes its own thinking and the ceiling
sizes no budget. The legacy `enabled` thinking shape ships for an explicit
`reasoning.max_tokens` (which wins over an effort sent beside it), and on
the retry of a request whose model refused adaptive thinking. Its budget depends on the resolved ceiling, because every
budget is clamped into `[1024, ceiling - 1]` (the
`budget_tokens < max_tokens` window), and is dropped when the ceiling is
1024 or less:

- A caller `reasoning.max_tokens` is taken as given, then clamped: a
  value below 1024 is raised to 1024, and a value at or above the ceiling
  is capped at `ceiling - 1`.
- On the retry of a refused adaptive turn, `reasoning.effort` resolves
  through an exact table (`minimal` 512, `low` 1024, `medium` 8192,
  `high` 24576, `xhigh` 32768, `max` 128000), then the same clamp
  applies. So `minimal` is always raised to 1024, `max` becomes the
  ceiling minus one on any ceiling up to 128000, and `medium`, `high` or
  `xhigh` is lowered to `ceiling - 1` when the ceiling is not above its
  table value.
- On the retry of a refused adaptive turn that sent `reasoning.enabled =
  true` with no effort or budget, the budget is half the ceiling, then the
  same clamp applies.

Only the Anthropic-shape egresses (`anthropic-api` and `bedrock-invoke`)
send this value as `max_tokens` whenever the caller omits one.
`bedrock-converse` uses it to size the legacy thinking budget and, under
legacy `enabled` thinking only, sends it as `maxTokens` when the caller
omitted one (Claude requires `max_tokens` above the budget); otherwise it
sends no `maxTokens` the client did not send. The other egresses (`openai-compat`, `openai-responses`)
forward a caller-supplied `max_tokens` under their own wire name
(`openai-responses` emits it as `max_output_tokens`) and forward caller
omission cleanly without injection (good-translator principle: do not
inject where the upstream already handles it). Exception: the
`openai-responses` codex OAuth lane (`chatgpt.com/backend-api/codex`)
omits `max_output_tokens` entirely -- codex's request contract has no
such field and the backend rejects the drift.

A caller that omits `max_tokens` on a model whose real cap is below the
resolved ceiling draws one 400 from the upstream's per-model validation.
On a lane field repair acts on, routectl retries that request at the
limit the 400 names and learns it, so later requests go out at the
learned ceiling; `[models.X] max_output_tokens` saves even the first
refusal. A server on this machine (a loopback `base_url`) gets the same
retry but the limit is not learned, so there every such request draws the
400 until you set `max_output_tokens`. With a forwarded client credential,
field repair does not act at all: set `max_output_tokens`. On a
Bedrock Mantle lane field repair acts on the rows a refusal captured on
that sub-lane grounds: the `max_tokens` ceiling and the thinking type
on the Anthropic lane; `top_p`, `presence_penalty` and `frequency_penalty` on the Chat
Completions lane; the `minimal` and `max` effort levels on the Responses
lane; and an effort of `none` on both. No ceiling row is admitted on the Chat Completions and Responses
Mantle lanes, so a token-limit 400 there reaches the client; their
egresses never inject a limit and send only the caller's own value, so
the remedy is for the caller to lower its `max_tokens`. A refused level of Chat
Completions `reasoning_effort` other than `none` reaches the client there.

#### The response `model` field

The `model` field routectl echoes back in responses (and on every
streaming chunk, including the terminal usage-only chunk) is the model
or alias the client requested, verbatim: the exact string the client
sent, or the `x-routectl-alias` header override. A client asking for
`deepseek-chat` and routed to upstream `deepseek-v3` sees
`"model": "deepseek-chat"`, not the upstream id, across every hop of a
fallback chain and every chunk of a stream. Internal accounting and
observability (usage capture, pricing) key off the served model and
upstream recorded in dispatch metadata.

Client responses never carry a provider field, on any ingress dialect or
streaming mode. To see which provider served a request, read the
`provider` column of the usage ledger (`routectl usage`), the request's
finished log line, or the status dashboard.

Two other per-model overrides live on `[models.X]`:

- `header_extras = { "anthropic-beta" = "..." }` -- per-model beta gates.
  Use when a provider serves multiple Claude models and only some support a
  given beta (e.g. `context-1m-2025-08-07` works on opus/sonnet but is
  rejected for haiku) -- saves duplicating the entire provider config.
  The `anthropic-beta` key runs through the comma-split-union-rejoin post-pass
  (see "header_extras merge" above) so provider-level and model-level betas
  union onto one wire header. To have a model omit a beta that the provider
  sets: move the beta off the provider block and add it to each `[models.X]
  header_extras` that needs it.

- `stream_first_byte_timeout_ms = N` -- per-model > per-provider >
  per-pool > global > default resolution. Pin opus xhigh adaptive
  thinking at 300s without forcing haiku to wait 5 min on a dead
  upstream. `0` is ignored with a warning and the next tier applies.

Example:

```toml
[providers.bedrock]
format     = "bedrock-invoke"
cloud      = { name = "aws", region = "us-west-2" }
credential = "aws://chain"
auth       = "aws-sigv4"
stream_first_byte_timeout_ms = 60000          # provider default

[models.opus47]
provider                     = "bedrock"
upstream                     = "us.anthropic.claude-opus-4-7"
header_extras                = { "anthropic-beta" = "context-1m-2025-08-07" }
context_window               = 1000000        # the window the beta enables
stream_first_byte_timeout_ms = 300000         # opus override

[models.haiku]
provider = "bedrock"
upstream = "us.anthropic.claude-haiku-5-5"
# inherits provider's 60s; no per-model override
```

## Which OpenAI-format models drop sampling settings (`reasoning_dialect`)

On an `openai-compat` model whose `reasoning_dialect` is `openai` (the
default) or `deepseek`, one fixed rule decides which upstream ids get the
modern chat-completions shape. An id matches when, lowercased with at most
one leading `openai.` removed, it starts with `gpt-`, `o1`, `o3` or `o4`,
or when the lowercased id contains `reasoner`. A matching id leaves with
`temperature`, `top_p`, `presence_penalty`, `frequency_penalty`,
`logprobs` and `top_logprobs` removed; on the `openai` dialect its
`max_tokens` also goes out as `max_completion_tokens` (the `deepseek`
dialect keeps `max_tokens`).

| upstream id | modern shape |
|---|---|
| `o1-mini`, `o3`, `o4-mini` | yes |
| `gpt-4o`, `gpt-5-chat-latest`, `gpt-5.4`, `gpt-5.5`, `gpt-6-sol` | yes |
| `gpt-oss-120b`, `openai.gpt-5.6-terra`, `OPENAI.GPT-5` | yes |
| `deepseek-reasoner` | yes |
| `gpt5`, `openai/gpt-5`, `openai.openai.gpt-5` | no |
| `deepseek-chat`, `llama-3.3-70b`, `claude-opus-4-7` | no |

There is no key to change the rule. The `vllm`, `raw-think-tag`,
`openrouter` and `passthrough` dialects never apply it, so a self-hosted
`gpt-oss-*` that should keep its sampling params sets
`reasoning_dialect = "vllm"` on its model:

```toml
[providers.local-vllm]
format     = "openai-chat"
base_url   = "http://127.0.0.1:8000/v1"
credential = "env://LOCAL_VLLM_KEY"
auth       = "bearer"

[models.gpt-oss-local]
provider          = "local-vllm"
upstream          = "gpt-oss-120b"
reasoning_dialect = "vllm"
```

An id outside the rule that refuses a sampling parameter is handled by
learned field repair instead; see
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md#openai--o-series--gpt-5).

### Reasoning on the default dialect

A provider left on `openai` that sends reasoning text, under
`reasoning_content` or `reasoning`, has it shown to Messages clients (as
thinking) and Responses clients (as a reasoning item), before the answer. A
Chat client gets it under `reasoning`. When the provider sends the same text
both plain and in `reasoning_details` of its own, it is shown once; text that
only one of them holds is shown too. An entry that is signed or holds anything
but plain text is never cut, so its text can appear beside the plain text. A
provider that sends no reasoning is not affected.

By default the provider does not get that reasoning back on the next turn, not
even in the turn of a tool call: a host that takes no reasoning in a message
would refuse the whole request, and no retry repairs that. The rule covers all
plain, unsigned reasoning in the history of a Messages or Responses client,
wherever it came from. A turn that holds signed or encrypted reasoning, or a
reasoning summary, goes out with it. For a host that
wants its reasoning back, set `history_reasoning = "preserve"` on the model: it
goes out as `reasoning_details` (see
[history_reasoning](#history_reasoning-reasoning-echo-back)).

On `deepseek` and `vllm` such reasoning is shown to Messages and Responses
clients the same way. A Chat client gets it as `reasoning_details`, and in a
stream under `reasoning` too.

## history_reasoning (reasoning echo-back)

`history_reasoning` on `[models.X]` controls whether routectl echoes a
model's own prior reasoning back to the upstream on multi-turn replay.

> **NOTE:** Moved from `[providers.X]` to `[models.X]` in v0.6.0;
> provider-level placement now rejects at config-parse time.

Three values:

- `auto` (the unset default): the provider's API format decides. On an
  OpenAI-compatible provider this follows the default of the model's
  `reasoning_dialect`; on an Anthropic Messages provider routectl strips
  unsigned `thinking` blocks.
- `strip` -- always drop reasoning from outgoing history.
- `preserve` -- always keep reasoning on the wire.

`preserve` governs BOTH kinds of provider:

- **OpenAI-compatible**: keeps assistant reasoning in outgoing history,
  for an upstream that refuses a turn without it, under the key the
  dialect takes (below).
- **Anthropic Messages**: keeps UNSIGNED `thinking` blocks on replay
  instead of stripping them. Use it for an Anthropic-compatible endpoint
  that returns thinking without a signature and refuses the next turn
  unless it is echoed back. DeepSeek's `/anthropic` endpoint
  (`format = "anthropic-messages"`, base_url `https://api.deepseek.com/anthropic`)
  has been observed to answer such a turn with `The content[].thinking in
  the thinking mode must be passed back to the API.` That is an
  observation of the vendor's behavior, not something routectl checks.

Default (`auto` / unset) still strips on an Anthropic Messages provider.
That default is meant for Anthropic's own API (`api.anthropic.com`),
where routectl only replays thinking that carries a signature. Set
`preserve` ONLY for Anthropic-compatible endpoints that require
echo-back, never for Anthropic's own API. The tool_result / `tool_use_id` validation is
independent of this knob and always applies.

On an OpenAI-compatible provider, whenever reasoning is kept (`preserve`,
or `auto` on a dialect that does not strip), the key it goes out under
follows the client and the dialect:

- `openai`, `passthrough`, `raw-think-tag`: the key a Chat Completions
  client wrote on that turn. A turn sent under `reasoning_content` goes
  back under `reasoning_content`; a turn sent under both `reasoning` and
  `reasoning_content` goes back under `reasoning_content` alone, since an
  upstream that reads one as an alias of the other rejects a message
  carrying both. A library caller's request keeps `reasoning`. The
  reasoning of a Messages or Responses client goes out as
  `reasoning_details`; on `openai` under `auto`, a turn's plain, unsigned
  reasoning does not go out.
- `openrouter`: `reasoning_details`, under `auto` too. Plain-text
  reasoning goes out as one `reasoning.text` entry; an array the client
  sent goes out as it came.
- `deepseek`, `vllm` (under `preserve`): `reasoning_content`. A Responses
  client sends its reasoning back as an item before the answer; the two go out
  as one assistant turn, unless the answer has reasoning of its own.

The `auto` default strips on `deepseek` and `vllm`, and `strip` strips on
every dialect. On `openai`, `auto` strips the plain, unsigned reasoning of a
Messages or Responses client; a turn with any other reasoning in it, and a
Chat client's history, keep theirs. A request whose history loses reasoning that way counts
once as the `history_reasoning_stripped` drop class on the
`openai-compat` lane (see [LOGGING.md](LOGGING.md)). Each rename and strip
is declared to the wire check, so it is not reported as a change in
transit.

See [PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) for full per-upstream
recipes.

## context_management (`anthropic-messages` only)

`context_management` is a tuning key on an `anthropic-messages` entry (any
other format refuses it). `true` tells routectl to emulate Anthropic's
context-management-2025-06-27 beta server-side for that provider. Set it
for an `anthropic-messages` endpoint that does not apply the beta itself.
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) records DeepSeek's `/anthropic`
endpoint as one; that is an observation of the vendor's behavior, not
something routectl checks. Default is `false`: routectl does not emulate
the beta and leaves it to the upstream.

```toml
# DeepSeek /anthropic provider, with routectl emulating context management.
[providers.deepseek-anthropic]
format             = "anthropic-messages"
base_url           = "https://api.deepseek.com/anthropic"
credential         = "env://DS_KEY"
auth               = "bearer"
context_management = true
```

### Thinking-cache bounds

When `context_management = true`, routectl caches thinking blocks observed
in upstream responses for re-injection on the next turn (see
[PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) "context_management beta emulation").
Each cached entry is capped at 1 MiB of serialized JSON. The cap is
fixed; no key changes it. An entry over the cap is not cached and a structured WARN
is logged; the next turn's cache-miss recovery strips the `thinking` body
key just as it does for a TTL eviction, so the request still completes
without a 400.

The cache LRU holds at most `THINKING_CACHE_CAP = 10000` entries, so its
worst-case memory footprint is 10000 * 1 MiB ~ 10 GiB. The TTL is sliding
(every hit refreshes `expires_at`); idle entries die after the hardcoded
60-minute window.

## Forwarded credential

`credential = "forwarded"` makes an `anthropic-messages` provider a pure
passthrough for the client's own captured claude.ai bearer instead of a
credential routectl holds. Every other credential value is the provider's
own: it authenticates exactly as configured.

```toml
[providers.anthropic-forwarded]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "forwarded"
auth       = "bearer"
```

- `forwarded` is the whole credential -- the provider holds no secret of
  its own; the client supplies it on each request.
- The entry is accepted only with `format = "anthropic-messages"`,
  `auth = "bearer"` and a `base_url` that is `https://` on exactly
  `api.anthropic.com` (case-insensitive), with no `user:pass@` userinfo
  and no explicit port at all, including `:443`. Any other format, auth, scheme, host or port is
  REJECTED -- a hard containment guarantee: the forwarded credential is
  the client's full-scope claude.ai bearer, which must never be sent to a
  non-Anthropic egress. The error withholds the configured `base_url`.
- On this leg the dispatched request keeps the client's requested
  model verbatim instead of being rewritten to the target's configured
  upstream model, and `GET /v1/models` proxies through to Anthropic's
  real model list rather than returning routectl's local alias list
  (falling back to that local list on any other request, or a
  proxy-side failure). See
  [REMOTE-CONTROL.md](REMOTE-CONTROL.md#pure-proxy-mode) for the
  full admission and failure-handling model. Remote Control itself is
  under development, not ready to use.

## Log knobs (environment only)

The three runtime log-safe knobs are set only in the environment that
launches `routectl serve`; `config.toml` has no key for them (a `log`
table is refused, see [Retired config keys](#retired-config-keys)):

```sh
ROUTECTL_TRACE_HEADERS=1          # default off
ROUTECTL_TRACE_BODY_BYTES=1048576 # default 16384 (16 KB)
ROUTECTL_LOG_REDACT_PROMPTS=1     # default off
```

Each knob takes its env var when set, otherwise the hardcoded default
(`false` / `16384` / `false`). A `ROUTECTL_TRACE_BODY_BYTES` that is
zero or not a positive integer falls back to the default.

Accepted truthy spellings for the boolean env vars
(`ROUTECTL_TRACE_HEADERS`, `ROUTECTL_LOG_REDACT_PROMPTS`): `1`,
`true`, `yes`, `on` (case-insensitive, whitespace-trimmed). Anything
else (including empty string) is treated as false.

What each knob does:

- `ROUTECTL_TRACE_HEADERS` -- opt-in for the four `trace_*_headers`
  directions. Directions 1 (ingress), 2 (outgoing), and 3 (upstream
  response) redact secret-bearing header values before emission;
  direction 4 (egress response) stays raw. Default off. See
  [LOGGING.md](LOGGING.md) for the per-direction emit contract.
- `ROUTECTL_TRACE_BODY_BYTES` -- cap on the serialized body emitted at
  TRACE level by the four body-trace helpers (ingress, outgoing,
  upstream success, egress). Default 16 KB. Bump to ~1 MB
  (`1048576`) when capturing live-traffic fixtures so full
  conversation history with cache_control breakpoints is not
  truncated.
- `ROUTECTL_LOG_REDACT_PROMPTS` -- opt-in for prompt redaction in TRACE-level
  body logs. Strips known user-content fields (text blocks,
  tool_use input, instructions, refusal blocks, image data URIs,
  Bedrock Converse `toolUse.input` and `toolResult.content[*].json`)
  and replaces them with
  `<redacted len=N>` or `{"redacted": true}` while preserving structural
  fields (model, tools, sampling params, finish_reason, usage). A web
  search is hidden the same way in every client format: the place in
  `user_location` (its `type` stays), any member of `web_search_options`
  but `search_context_size` and `type`, and the `cited_text`,
  `encrypted_index` and citations of a reply. The message of an
  error a provider reports shows as its length in every log line about a
  refused request or a failed stream; its type, code, field and status stay.
  Of an error inside a 200 reply the known forms are covered. The search tool's type and
  name, `max_uses`, `search_context_size`, counts and ids stay visible.
  Default off (verbatim bodies in TRACE). [LOGGING.md](LOGGING.md#redaction)
  has the full list.

Caveat -- the env-filter directive (`ROUTECTL_LOG`, e.g.
`routectl=info,routectl_core::log_safe=trace`) is env-only too: it
must reach the tracing subscriber BEFORE any config load runs. To
raise log level for one process, export `ROUTECTL_LOG` in the
environment that launches `routectl serve`.

Caveat -- like every routectl log-safe knob, the resolved value
freezes at process startup. Flipping the env var after launch has
no effect until the next restart. `serve` logs a single `info` line
per knob at boot
(`ROUTECTL_LOG_REDACT_PROMPTS resolved`,
`ROUTECTL_TRACE_BODY_BYTES resolved`, `ROUTECTL_TRACE_HEADERS
resolved`) so operators can confirm the effective value once.

## Usage accounting (`[usage]`)

The optional `[usage]` block controls the usage-accounting subsystem,
which persists one row per request (token counts, cost) to a local
SQLite database. Recording is always on; nothing turns it off. A missing
block keeps every default below.

```toml
[usage]
db_path = "/home/you/.config/routectl/usage.db"  # default resolved path
retention_days = 90                     # prune rows older than this; default 90
poll = true                             # background usage poll; default true
```

| Knob             | Default                          | Reload    |
|------------------|----------------------------------|-----------|
| `db_path`        | `<config-dir>/routectl/usage.db` | restart   |
| `retention_days` | `90`                             | restart   |
| `poll`           | `true`                           | hot       |

- `db_path` -- the SQLite database file. The default resolves the user
  config dir from `XDG_CONFIG_HOME` (else `$HOME/.config`), so no
  literal `~` ever reaches SQLite; each variable is used only when it is
  an absolute path (an empty or relative value counts as unset). With
  neither absolute the default is empty, never a path under the working
  directory: `serve` and `usage` then refuse with
  `no config folder for usage.db_path: set HOME, or set usage.db_path`
  (`usage --db` needs no folder). **Restart-required**: the writer
  opens the database at startup and holds the handle, so a `db_path`
  change is classified restart-required and is reported as
  `usage.db_path` on hot-reload rather than taking effect live.
- `retention_days` -- on daemon startup, rows older than this many days
  are pruned from the database. **Restart-required**: pruning runs only
  at startup, so a changed value is reported as `usage.retention_days` on
  reload and applies the next time `routectl serve` starts.
- `poll` -- whether `routectl serve` runs the
  [background usage poll](#background-usage-poll), a boolean (`config
  check` refuses any other value). With `false` the daemon sends no usage
  poll request for any managed login; the token refresh is a separate job
  and is unaffected. Hot-reloads: see the poll's section for what a switch
  does.

**Token-count requests.** Each `POST /v1/messages/count_tokens` request
whose body parses writes one row with `operation = count_tokens`. The
row carries the request's `request_id` (the `x-request-id` the client
received), the identity of the target that served the count (or, on
failure, the last target tried), and the outcome: `ok`, or the
dispatch-error outcome: `upstream_error` when a provider call was sent or
tried and failed, `gate_blocked` when the count was not sent, because a local gate
held the request back or the target refused it before sending. The token
columns (`input_tokens`, `output_tokens`, `reasoning_tokens`,
`cache_read`, `cache_write_5m`, `cache_write_1h`) stay NULL: a count
consumes no tokens. `session_id` stays NULL too: unlike an inference
row, a count row never records the client's session id. These rows are left out of every inference reader
(the `routectl usage` aggregates and cost, `/status/usage` totals and
groups), so counting traffic never inflates request totals or cost;
the per-window observation totals include them. A body that fails to
parse writes no row.

**Walk counts on the status surface.** The `observation` block on
`/status/usage` (usage panel schema 9, for the requested window) and on
`/status/doctor` (doctor schema 35, for today) sums five walk counts over
every `requests` row in the window, token-count rows included:
`request_caused_failures` (failed attempts the request itself caused,
scoped to the endpoint or the model) and `excluded_endpoint`,
`excluded_model`, `excluded_target` and `excluded_probe_run` (targets
passed over because an earlier failure's exclusion of that scope covered
them). A row written before the usage database reached schema 20 carries
NULL in these columns and adds 0. The counts sit beside the block's
`gap_rows`, `gap_dropped` and `complete` fields: when `complete` is false
the window lost rows, so each count is a lower bound. They are not part of
the skip counts and never reconcile against attempt counts.

## Live wire check

routectl can compare the body a client sent with the body it sent upstream
on the same attempt, and count every difference no routectl transform
declared. It has no config table (a `wire_check` table is refused, see
[Retired config keys](#retired-config-keys)); sampling is fixed:

- **First 8 per lane and client version.** A lane is one ingress dialect
  feeding one egress kind (for example `anthropic->anthropic-api`). Each
  lane checks its first 8 successful attempts per client version after
  boot, so a new client release is checked straight away. At most 8
  client versions are tracked per lane; attempts from any further version
  are checked at the sample rate only.
- **Then 1 in 100.** Past the first 8, one successful attempt in 100 is
  checked. The environment variable `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN`
  replaces the 100 (`1` checks every successful attempt):

  ```sh
  ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN=1   # default 100
  ```

  It is read once when `serve` starts and kept for the life of the
  process; a config reload does not read it again. Surrounding whitespace
  is ignored. A value that is set but is not a whole number from 1 to
  4294967295 (empty, `0`, negative, not a number, too large) refuses to
  start with an error naming the variable; the value itself is not
  printed. `serve` logs the resolved rate and whether it came from the
  variable or the default once at boot, at INFO (see
  [LOGGING.md](LOGGING.md#startup-env-knob-status-lines)).
- **24 h status window.** The status surface shows a loss or local-refusal
  counter only while its last sighting is inside the last 86400 seconds.
  The counters themselves are cumulative since boot and survive a config
  reload.
- **There is no on/off switch.** The check never changes what is sent and
  never fails a request; the only choice is how much it costs. An attempt
  the upstream rejects is always checked, whatever the sample rate.
- **What it reports.** Three counters ride the router's metrics snapshot
  log line: `rc_wire_loss_total{lane,path_class}`,
  `rc_wire_check_total{lane,outcome}` (outcome `clean`, `loss`, `budget`
  or `incomplete` -- a check that ran out of budget or had nothing
  complete to compare is never counted clean) and
  `rc_request_refused_local_total{lane,reason}` (`reason` is the local
  refusal's token, such as `tool-pairing` or `unparseable`). A loss, or an upstream
  rejection field repair could not fix, logs one WARN per (lane, path,
  kind) at target `routectl_router::wire_check`. Every label and path is
  content-free: paths are sanitized JSON pointers, never body values.
- **Reloads.** The per-(lane, version) counts and every counter carry
  across a config reload.

## MITM front-proxy (`[mitm]`)

The optional `[mitm]` block gates on a local TLS-terminating listener
that fronts `api.anthropic.com` (e.g. Claude Code's own traffic), the
same presence-gates-the-feature convention as `[server.auth]`. A
missing block keeps every default below AND zero proxy startup --
routectl's behavior is unchanged until an operator declares `[mitm]`.

```toml
[mitm]
listen_port = 8443
cert_dir    = "/home/you/.config/routectl/mitm-certs"
```

| Knob          | Default                                 | Reload  |
|---------------|-----------------------------------------|---------|
| `listen_port` | `8443`                                  | restart |
| `cert_dir`    | `<config-dir>/routectl/mitm-certs`      | restart |

- `listen_port` -- the local TCP port the MITM listener binds. Must
  differ from `[server] port` -- the two are separate bound sockets on
  the same host; startup validation rejects a collision.
  `serve --mitm-port <n>` overrides this value for one run without
  touching the config file.
- `cert_dir` -- directory holding the locally-generated MITM CA + leaf
  certificates. Defaults under the same user config dir as `usage.db`
  and `config.toml` (`XDG_CONFIG_HOME` else `$HOME/.config`, each used
  only when it is an absolute path; an empty or relative value counts as
  unset). With no config folder the default is empty, and `serve` and
  `rc` refuse with `no config folder for mitm.cert_dir: set HOME, or set
  mitm.cert_dir` until the key is set.

The host the proxy terminates and the origin it forwards to are fixed:
the proxy decrypts only a CONNECT to `api.anthropic.com` (an exact
match, never a suffix) and forwards to `https://api.anthropic.com`, so
the client's full-scope claude.ai token can never reach a non-Anthropic
origin. No config key names either one; see
[Retired config keys](#retired-config-keys).

The whole `[mitm]` block is read once at startup -- editing it takes
effect only on the next restart, since there is no reload path that
respawns the proxy listener.

`[mitm]` is transport-only: it carries no credential knob. Whether an
egress uses the client's own credential is a per-provider choice -- see
[Forwarded credential](#forwarded-credential) above.

**Migrating an old config.** A `[mitm]` block that still carries its
retired credential key is refused at load with a line naming the exact
replacement (see [Retired config keys](#retired-config-keys)). Delete
the key and add a provider block instead:

```toml
[providers.anthropic-forwarded]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "forwarded"
auth       = "bearer"
```

`credential = "forwarded"` is the whole credential -- a forwarded
provider has no configured secret of its own.

## Inspecting a request offline (`routectl prompt-size`)

`routectl prompt-size` prints an OFFLINE report of a request fixture's
token footprint and what routectl's cache / reduction machinery WOULD do
to it. It never dispatches to any upstream and never resolves secrets or
touches the network, so it is safe to run against any saved request body
without valid credentials.

```sh
routectl prompt-size --alias heavy --request ./fixture.json
```

- `--alias` -- an `[aliases]` key or a `[models.X]` nickname. Its target
  provider's prompt-cache capability is resolved CONFIG-only (alias ->
  first model nickname -> provider entry), with no provider build.
- `--request` -- a JSON request body parsed as a canonical `ChatRequest`.
  Both OpenAI Chat Completions and Anthropic Messages shapes work: a
  `system` prompt may sit at the top level OR as `role: "system"`
  messages. The top-level prompt and the leading `role: "system"`
  messages (those before the first other message) are attributed to the
  SYSTEM tier; a later `role: "system"` message counts under MESSAGES.

The report has three sections:

1. **Size breakdown** -- bytes and approx tokens per tier (SYSTEM, TOOLS,
   MESSAGES, TOTAL). Approx tokens are `bytes / 4`, a rough estimate for
   sizing only, NOT a billing figure.
2. **Auto-emit** -- whether the dispatch path would inject a top-level
   `cache_control` breakpoint, reflecting the operator's current
   `[cache] auto_emit_top_level_breakpoint` switch: `caller-supplied`
   (the request already carries breakpoints; checked first), `skipped:
   globally_disabled ([cache] auto_emit_top_level_breakpoint = false)`
   (auto-emit is turned off in config), `would inject 1 top-level
   ephemeral_5m breakpoint`, `skipped: no_capability` (target does not
   honor a top-level breakpoint), `skipped: volatile_vetoed` (the stable
   prefix carries high-confidence volatile tokens), or `indeterminate`
   (the alias's capability could not be resolved offline).
3. **Reduction** -- what `[reduction]` json-minify would strip from the
   mutable message tail, reflecting the operator's current `[reduction]
   enabled` switch. When reduction is ENABLED: the strings minified,
   bytes saved, and approx tokens saved (or a no-op reason). When
   reduction is DISABLED in config, the line still reports the available
   headroom but prefixes it with `reduction disabled in config
   ([reduction] enabled = false)` so an operator sees both the savings on
   offer AND the truth about their current config.

A misconfigured alias surfaces the same clean config-validation error
`routectl test` produces.

## Model prices (`[models.X.pricing]`)

Usage cost and the API-equivalent value of subscription traffic are
display figures; nothing in routing reads a price. Input, output, cache
read and the cache-write price of each cache lifetime resolve on their
own, in this order, and the first source that gives a field wins:

1. **`model-config`**: `[models.X.pricing]` on the served model, while
   that entry still names the served upstream.
2. **`refreshed`**: the table `routectl prices refresh` wrote into the
   config folder.
3. **`shipped`**: the table shipped with the release.
4. **`derived`**: for the Anthropic family only, the 1-hour cache-write
   price is twice the effective input price, when no source above gives
   it and the refreshed or shipped row came from the table's `anthropic`
   provider, or from its `amazon-bedrock` provider for an Anthropic model
   id (Bedrock and its managed surface alike). An
   `anthropic-api` gateway priced from another table provider's row
   (OpenRouter, MiniMax) gets no derived figure.
5. **`unknown`**: shown as unknown, never as zero.

A managed-subscription (`oauth://`) provider resolves through the same
order; it is still billed by seat, and the figure is its API-equivalent.
A model on a `[pools]` entry prices through the pool's first member, the
provider entry its usage rows bill under.

A target reached through `cloud = { name = "aws", ... }` prices from the
table's `amazon-bedrock` provider, whatever its `format` (the managed
`anthropic-messages`, `openai-chat` and `openai-responses` lanes included),
and its `upstream` is looked up as written (`openai.gpt-5.6-sol`,
`us.anthropic.claude-opus-4-7`). Any other target's table provider is
chosen from its base URL: the table providers whose `api_host` has the same origin (scheme, host,
port) are ranked by the longest common path prefix, then by how many path
segments they share in any position; a tie on both is unknown (whether a
provider lists the upstream id never breaks it). An operator whose target
host ties this way prices it through `[models.X.pricing]`. A loopback base URL never
matches. With no origin match, `anthropic-api`, `openai-responses`,
`gemini` and `bedrock` fall back to the vendor's own table provider
(`gemini` is under development, not ready to use), and an `openai-chat`
entry on exactly `https://api.openai.com` prices from the `openai` one.
A usage row takes its table price through the provider entry of its
recorded name only while that entry is of the provider kind recorded with
the row (a row with no recorded kind uses whichever entry has the name).
Once the entry was renamed or removed, or its name belongs to an entry of
another kind, the row prices a first-party upstream (Anthropic, OpenAI,
Google, Bedrock) through its recorded kind. An `openai-compat` row then
has no table price, and never takes another vendor's.

The row records neither the base URL nor the `cloud` it was served
through, which leaves two limits:

- Pointing a provider name at another endpoint of the same kind, or adding
  or removing its `cloud`, can still change the estimate for its past
  usage, because the current entry chooses the table provider.
- A `cloud` entry of another format that was removed, or whose name
  changed kind, never prices from `amazon-bedrock`: its Bedrock-form ids
  stay unknown.

```toml
[models.sonnet]
provider = "anthropic"
upstream = "claude-sonnet-5-6"

[models.sonnet.pricing]
cache_write_1h_per_mtok = 4.0   # fixes one figure; the rest come from the tables
```

The fields are in USD per million tokens: `input_per_mtok`, `output_per_mtok`, `cache_read_per_mtok`,
`cache_write_5m_per_mtok`, `cache_write_1h_per_mtok` and
`cache_write_per_mtok`. A non-finite or negative value is refused at
load, reload and every config edit, naming the dotted
`models.<nick>.pricing.<field>` path; a known `0` is kept. A field left
unset is priced by the tables below it, or stays unknown. There is no
reasoning rate to set: routectl prices reasoning tokens at the output
rate when the provider reports them apart from output, and otherwise
treats them as already counted in output.

`routectl doctor`'s **Cost pricing** section names which source priced
each field for every configured model. Cost is computed at **query
time**, never persisted, so correcting a price later retroactively fixes
the cost of every historical row it prices.

`cache_write_per_mtok` prices cache writes per lifetime. Each key is a
cache lifetime written as a positive whole number and one unit (`s`,
`m`, `h` or `d`, lowercase): `"30m"`, `"90m"`, `"24h"`. A key outside
that grammar (`"thirty"`, `"0m"`, `"5m5m"`), or two keys for the same
lifetime (`"60m"` and `"1h"`), is refused at load naming the dotted
`models.<nick>.pricing.cache_write_per_mtok.<key>` path.
`cache_write_5m_per_mtok` and `cache_write_1h_per_mtok` stay valid and
price the 5-minute and 1-hour lifetimes; when one of them and a `"5m"` or
`"1h"` map key are both set, the legacy key wins that lifetime. A
lifetime no source prices stays unknown.

```toml
[models.sonnet.pricing]
cache_write_per_mtok = { "30m" = 3.0 }   # one more lifetime; 5m and 1h come from the tables
```

## Refreshing the price table (`routectl prices refresh`)

`routectl prices refresh` downloads the models.dev price list
(`https://models.dev/api.json`), converts and validates it, and replaces
`prices.json` in the config folder (`$XDG_CONFIG_HOME/routectl`, else
`~/.config/routectl`). It is the only network call routectl makes for
prices, and nothing runs it automatically: the daemon only reads the file.

```sh
routectl prices refresh                        # default source
routectl prices refresh --from ./api.json      # a local copy
routectl prices refresh --from https://mirror.example/api.json
```

- The fetch is a plain GET on its own HTTP client: no credentials (userinfo
  in a `--from` URL is never sent), no cookies, no redirects (a 3xx is an
  error naming only the target's `scheme://host[:port]`), 5 s to connect
  and 15 s in total. The usual `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY`
  variables apply.
- A missing config folder is created owner-only (`0700`).
- A source over 32 MiB is refused, whether a URL or a file.
- A source that is not valid JSON, repeats a provider or a model, is over
  100000 rows or providers, or holds no usable price, exits non-zero and
  leaves the previous `prices.json` exactly as it was. A good one is
  written owner-only to a temp file beside it, flushed, and renamed into
  place.
- A single row is never a reason to refuse the table: a provider or model
  id that is empty, too long or not printable ASCII is skipped (that
  model stays unknown and the id is never printed), and a provider `api`
  URL that is not a usable http(s) URL leaves the provider reachable only
  through the first-party fallback.
- Cache-write prices are kept per cache lifetime. The 5-minute and 1-hour
  prices are written as `cache_write_5m` and `cache_write_1h`, so an older
  routectl still reads them; any other lifetime goes in a `cache_write`
  object keyed by seconds (`"cache_write": {"1800": 1.5}`). A key that is
  not a positive whole number of seconds prices nothing. A row whose
  `cache_write` object holds more than 16 entries, or prices the 5-minute
  or 1-hour lifetime differently from its `cache_write_5m` /
  `cache_write_1h` key, refuses the whole table; a running daemon keeps the
  table it already holds and logs one WARN. The models.dev `cache_write`
  price is the 5-minute price.
- The command prints the model and provider counts and the table date,
  and how many source rows were skipped when any were.
  The fetched URL is logged at INFO without userinfo, query or fragment.

To keep prices current, schedule the command yourself. A daily cron entry:

```cron
17 4 * * * /usr/local/bin/routectl prices refresh
```

Or a systemd user timer (`~/.config/systemd/user/routectl-prices.service`
and `routectl-prices.timer`, then `systemctl --user enable --now
routectl-prices.timer`):

```ini
# routectl-prices.service
[Unit]
Description=Refresh the routectl price table

[Service]
Type=oneshot
ExecStart=/usr/local/bin/routectl prices refresh

# routectl-prices.timer
[Unit]
Description=Refresh the routectl price table daily

[Timer]
OnCalendar=daily
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
```

## Retired: `routectl catalog`

Earlier releases kept prompt-cache economics and per-model limits in a
separate catalog: a table baked into the binary plus a
`catalog_overlay.json` of hand-entered cells, managed with `routectl
catalog`. That catalog is gone. What replaced each part:

- **Prices** resolve per field as described in
  [Model prices](#model-prices-modelsxpricing): `[models.X.pricing]`, then
  the table
  [`routectl prices refresh`](#refreshing-the-price-table-routectl-prices-refresh)
  wrote, then the table shipped with the release; a price none of them
  sets is unknown, never zero.
- **Context window and output ceiling** come only from `[models.X]
  context_window` and `max_output_tokens`. With no `max_output_tokens`, an
  egress that must send `max_tokens` fills 64000.
- **Cache rules** (cache lifetime and minimum cacheable prefix) are fixed
  at 5 minutes and 4096 tokens for `[providers.X] format`
  `anthropic-messages`, `bedrock-invoke` and `bedrock-converse`.

Cells in a leftover `catalog_overlay.json` are **not migrated**: they stop
applying, and the daemon ignores the file at boot and on reload. To keep
a price one of them carried, set it under `[models.X.pricing]`; to keep a
window or output limit, set `context_window` / `max_output_tokens` on the
model. `routectl doctor` names any leftover catalog file in the config
folder (`catalog_overlay.json`, `catalog_overlay.json.lock`,
`catalog_state.json`, `catalog_import_state.json`) so you can remove it.

Config schema v1's `[cache_pricing]` table is in
[Retired config keys](#retired-config-keys). Nothing reads its
`pricing_verifications.json` sidecar any more.

**`routectl catalog`.** Every subcommand (`list`, `verify`, `import`,
`set`, `disable`, `export`) is gone. Running any of them prints a pointer
to `routectl prices refresh` and `[models.X.pricing]` and exits 2.

## Inspecting the effective config (`config show --effective`)

`routectl config show` dumps `config.toml` with secrets redacted:

- every secret reference (a provider's `credential` and `account_id_ref`,
  and each `[server.auth] tokens` entry) prints as written only when it
  is an `env://` pointer, a `file://` pointer with an absolute path, or an
  `oauth://` pointer to a login provider routectl knows; any other `file://`
  or `oauth://` text prints as `file://[REDACTED]` or `oauth://[REDACTED]`; a
  provider
  `credential` of `aws://profile/<name>`, `aws://chain` or `forwarded`
  also prints as written (it names no secret); a `literal:` value prints
  as `literal:[REDACTED]` and any other value as `[REDACTED]`;
- every `header_extras` value, on providers and models, prints as
  `[REDACTED]` (header names still print);
- every string inside `payload_extras` (providers and models), at any
  depth, prints as
  `[REDACTED]` (keys, numbers and booleans still print);
- every provider `base_url` is reduced to its ORIGIN
  (`scheme://host:port`), dropping any path, query, or embedded
  `user:pass@` credential.

That reduction means
the output is NOT round-trippable back into a config file, which the
dump says in a leading `#` comment -- your own `config.toml` remains the
authoritative source for verbatim `base_url` values.
Adding `--effective` appends a provenance-annotated view: every setting
with the layer it comes from (the file, the code default, an environment
variable, or another entry), all computed from the one read of the
config file that produced the dump, then
the surfaces where MORE THAN ONE LAYER can supply a value -- so you can
see which layer actually won without cross-referencing the price tables
and the retry defaults by hand.

The derivation is pure: it runs the same price precedence usage cost
uses, over the loaded config, `prices.json` in the config folder and the
table shipped with the release. It resolves no secrets, builds no provider, and makes no
network call, so it is safe to run against any config.

Five sections are printed:

- **settings** -- one row per setting, sorted by its dotted key path,
  as `path=value(source)`, where the value is the one the runtime
  resolves and `source` is one of three, computed by the same resolution
  the runtime uses:
  - `file` -- `config.toml` writes the key (as a `[section]` key, a
    dotted key or an inline table: all three read alike);
  - `default` -- nothing sets it and the value is the one in code;
  - `from <path>` -- the key is unset here and another entry's value
    applies: an `openai-responses` entry with no `codex_version` runs
    under the one another entry sets (`from
    providers.<name>.codex_version`); with none set it reads `default`,
    the version pinned in this build.

  Values come from the same redacted tree as the plain dump, so every
  value redacted there (listed above) prints its sentinel here too and a
  `base_url` prints only its origin. An array prints as one row. A key
  that has no value until you set one is not printed unless its default
  is a fixed value in code: `[retry] max_honored_retry_after_ms`, and
  on each `openai-responses` entry `codex_version`. The five
  tiered tuning keys an entry leaves unset resolve in **resolved
  tuning** below; the rest of these keys mean off, or that the value
  comes from another table or section (for example a model's prices
  under **model facts**).
- **model facts** -- a header naming the refreshed and shipped table
  dates (`none` when that table is absent), then one row per
  `[models.X]` entry with `context_window`, `fill` and its price fields
  as `key=value(source)`: `input_per_mtok`, `output_per_mtok` and
  `cache_read_per_mtok`, then one cache-write field per lifetime, shortest
  first. `cache_write_5m_per_mtok` and `cache_write_1h_per_mtok` are always
  shown; any other lifetime a source prices shows as
  `cache_write_per_mtok.<duration>` in its place by duration, so a model
  priced at 5m, 30m and 1h reads `cache_write_5m_per_mtok`,
  `cache_write_per_mtok.30m`, `cache_write_1h_per_mtok`. The
  `/status/config` panel (schema 7) carries the
  same fields, in the same order, as each model's `prices` rows (`field`,
  `per_mtok`, `source`, `table_date`):
  - `context_window` comes only from `[models.X] context_window`
    (`model-config`); unset renders `none`.
  - `fill` is the `max_tokens` sent when a client omits one, on an egress
    that must send `max_tokens`: `model-config` for `[models.X]
    max_output_tokens`, else `default` (64000). `none` when the egress
    forwards an omitted limit as omitted, even with `max_output_tokens`
    set (that value then only sizes the window-gate reserve). With no
    running router this view cannot see a learned ceiling, so it never
    shows `learned`; its header says so, and `routectl doctor` and the
    status config panel show a learned ceiling lowering the fill.
  - each price names its source: `model-config` (`[models.X.pricing]`),
    `refreshed` or `shipped`
    (followed by `:YYYY-MM-DD`, the table date), or `derived` (the
    Anthropic-family 1h cache write, twice the input price). A field no
    source prices renders `unknown`, never `0`. Sources are fixed tokens:
    no provider id or host from a downloaded table is printed.
- **retry class policy** -- one row per failure class, showing the
  resolved `retry`/`fallback` pair and a `source=` tag:
  - `config` -- a `[retry.classes]` count set this class's retry cap.
    The `timeout` row also reads `config` when it has no count of its
    own and takes a `network-error` count, even one equal to the
    default;
  - `baked-default` -- no count set the cap, so the baked class default
    applies (see "Same-target retry counts"). Fallback is always the
    built-in value.
- **resolved tuning** -- one row per `[providers.X]` entry (pool members
  included), then the rows of each `[models.X]` entry that sets its own
  `stream_first_byte_timeout_ms`: one row under the nickname for a model
  on a provider, and one row per seat for a model on a pool, labelled
  `nickname#member` (the seat's runtime state key) and resolved through
  that member, so a member's own key beats the pool's. Each row prints the five tiered keys
  (`circuit_failures`, `circuit_cooldown_ms`, `rpm_limit`,
  `request_timeout_ms`, `stream_first_byte_timeout_ms`) as
  `key=value(source)`, where `source` is the tier that supplied the
  value: `model`, `provider`, `pool`, `global` or `default` (the shipped
  default). A breaker turned off by `circuit_failures = 0` renders `off`;
  an unlimited RPM or an absent timeout renders `none`. These are the
  same values dispatch runs under, from the same resolver. The
  `/status/config` provider rows keep each entry's own configured
  `rpm_limit`, so a cap a member inherits from its pool shows here (and
  in `routectl doctor`), not there. An entry that sets none carries
  `null` there, which the dashboard reads as "not set here": a pool or
  default may still apply, so it is not a claim that no cap runs.
- **capability cells** -- one row per config-derived capability
  override, with its verdict and `source=override`. Override keys are
  shown normalized, not as written: a `beta:` key's flag prints in
  lowercase (`beta:Foo-Bar` shows as `beta:foo-bar`, the form overrides
  match on), a Bedrock request-bag key prints as its capability leaf,
  and rows are sorted by target, then by that normalized key.

The `/status/config` panel also lists each `[pools.<name>]` block under
`pools`, in pool-key order: `pool` (the block's key), `seat_selection`
(`fill-first` or `sticky-least-loaded`, as written in config) and
`members`, one per configured member in the order the block lists them,
each with `entry` (the `[providers]` key), `account` (the credential
account key, `null` for an entry that names none) and `login_label` (the
`<label>` of an `oauth://<provider>#<label>` login; `null` for an
unlabeled login, any other credential, or an account no model
dispatches on), the same identity fields `/status/accounts` carries, and
`display_name` (the member's own entry, named by the rule given there).
The list comes from the config, so a member whose provider failed to build is still listed. Like
every `/status` panel, an added field does not bump `schema_version`; a
removed field or a changed meaning does.

```sh
routectl config show --effective
```

## Editing config from the CLI (`config set` / `config unset`)

`routectl config set <path> <value>` edits one scalar leaf of
`config.toml` in place, addressed by its dotted path:

```sh
routectl config set server.port 8788
routectl config set retry.classes.server-error 4
routectl config set usage.retention_days 30
```

The value's scalar type is inferred: `true`/`false` become a boolean,
an integer parses to an int, a decimal to a float, and anything else is
a string. A mistyped value is caught by the validation gate below, not
by inference.

Every edit runs the same pipeline before a single byte reaches disk, so
a rejected edit leaves the file byte-identical:

- **Version preflight.** A config older than the schema version this
  binary writes, or one with no `version` key, is refused outright with
  the same message the loader prints (see
  [Config schema version](#config-schema-version-version)); an edit never
  rewrites the file's schema as a side effect.
- **Path validation.** The dotted path is checked against the config
  schema before any mutation. An unknown key is rejected with the valid
  sibling keys named at that level; a path into an array is rejected
  (array values are hand-edit-only in this version); a path that names a
  whole table rather than a scalar leaf is rejected.
- **Full re-validation.** The edited document is re-parsed and run
  through the SAME validator suite `config check` and `serve` use. Any
  error (a bad type, an alias pointing at an unknown model, an
  incoherent cross-field combination) is rendered and the write is
  abandoned.
- **High-consequence confirmation.** An egress-defining change -- a
  provider's `format`, `base_url`, `cloud`, `credential`, `auth`,
  `account_id_ref` or `cloud_project_id`, or a pool's members -- prompts
  for confirmation first. `--yes` bypasses the prompt for
  scripting. With no terminal on stdin the prompt is DECLINED rather
  than read, so an automated caller neither hangs nor applies the edit
  by accident: the field list still prints, naming what was declined,
  and `--yes` is the non-interactive way to apply it. The same contract
  covers `provider add` and the `login` config offer.
- **Atomic, format-preserving write.** The write goes through a
  sibling advisory lock and a base-bytes revision check (an out-of-band
  edit between read and commit is reported as a conflict, with nothing
  written), then an atomic rename. Comments and key ordering survive.

A running daemon's file watcher picks up the rename and hot-reloads
automatically. Fields that only apply at startup (`[server]` bind and
listener auth, `usage.db_path`,
`usage.retention_days`, and the whole `[mitm]` block) are still written,
and `config set` prints exactly which ones need a restart to take
effect. A no-op set (the value already matches) writes nothing and
prints no restart notice.

### Removing an override (`config unset`)

`routectl config unset <path>` removes one override so the value falls
back to whatever it inherits -- a shared knob, or the built-in default
-- rather than assigning a new one:

```sh
routectl config unset retry.classes.server-error
routectl config unset retry.classes
```

It runs the identical pipeline as `config set` (version preflight, path
validation, full re-validation, high-consequence confirmation, atomic
format-preserving write, restart-required reporting, one audit event),
differing only in the mutation and in two path rules:

- **Recursive empty-parent prune.** Removing a key that leaves its
  parent table empty removes that table too, and so on up the chain --
  an empty override table is treated as absent (a leftover `[retry.classes]`
  with nothing under it would be ambiguous). A parent that keeps any
  sibling key or sub-table is left in place. In the first example above,
  removing the last count under `[retry.classes]` drops that table, and
  an otherwise-empty `[retry]` goes with it.
- **A whole table may be the target.** Unlike `set`, `unset` accepts a
  path that names a table node (the second example), dropping the entire
  override block in one call.

Removing a key that is not set writes nothing (there is no override to
remove) and reports no change. Comments and key ordering elsewhere in
the file survive, exactly as with `set`.

### Adding a provider (`provider add`)

`routectl provider add` writes one `[providers.<name>]` block through
the same pipeline. Name what the provider speaks with `--format`, or a
routectl-managed login with `--login`:

```sh
routectl provider add --format openai-chat --name grok \
  --base-url https://api.x.ai/v1 --api-key-env XAI_API_KEY
routectl provider add --format anthropic-messages --name claude-key \
  --api-key-env ANTHROPIC_API_KEY
routectl provider add --format anthropic-messages --name claude-fwd \
  --credential-source forwarded
routectl provider add --login codex --name codex
routectl provider add --login anthropic --label work --name anthropic-work
routectl provider add --login anthropic --label team-b --name anthropic-team-b \
  --pool anthropic
routectl provider add --format bedrock-converse --name bedrock \
  --region us-west-2 --secret-ref aws://profile/work
routectl provider add --format anthropic-messages --name mantle \
  --region us-east-1 --api-key-env AWS_BEARER_TOKEN_BEDROCK
```

The `gemini` format named in this list is under development, not ready to
use (see [Gemini](#gemini-gemini-gemini-cloud-code)).

- **`--format`** is `anthropic-messages`, `openai-chat`,
  `openai-responses`, `bedrock-invoke`, `bedrock-converse` or `gemini`.
  `openai-chat` and `openai-responses` need `--base-url` or `--region`;
  `anthropic-messages` defaults to `https://api.anthropic.com`;
  `bedrock-invoke` and `bedrock-converse` need `--region`; `gemini` always
  uses the public Gemini REST base.
- **`--region`** puts the entry on the AWS cloud instead of a base URL:
  it writes `cloud = { name = "aws", region = "<region>" }`. The
  `bedrock-*` formats reach Bedrock; `anthropic-messages`, `openai-chat`
  and `openai-responses` reach Bedrock's managed surface (Mantle). It is
  refused together with `--base-url`, `--login`,
  `--credential-source forwarded` or `--format gemini`.
- **`--auth`** is optional. Left out, it is `aws-sigv4` for an `aws://`
  credential, `x-api-key` for `anthropic-messages` over a base URL,
  `x-goog-api-key` for `gemini` and `bearer` for the others (a forwarded
  credential is always `bearer`, and so is a key on the AWS cloud). The
  chosen value is written to the entry and shown in the confirmation, and
  a combination the router refuses is refused with nothing written.
- **`--login`** is `anthropic` or `codex`. It runs the `login` flow after
  the confirmation and writes the vendor's own `format`, `base_url` and
  `auth` with `credential = "oauth://<vendor>"`; it takes no secret
  flag, `--base-url`, `--auth` or `--credential-source`.
- **`--label`** (only with `--login`) logs in that seat and writes
  `credential = "oauth://<vendor>#<label>"`. Without it the login is the
  default seat. If the config write fails after the login (another writer
  changed the file), the login is kept, nothing is written, and the error
  names the exact `routectl provider add --login ... --label ...` command
  to run again, with any value the shell would split single-quoted and
  `--config <path>` when the file was chosen with `--config` or
  `ROUTECTL_CONFIG`. When a value holds a control or invisible character,
  no command is printed: the error says to re-run the same `routectl
  provider add` command instead.
- **`--pool <name>`** (only with `--login`) puts the new entry in a
  pool in the same write: the provider block and the pool edit are one
  candidate, validated, confirmed and committed together, so either both
  land or neither does. An existing pool grows by the entry (an explicit
  edit, so its `accepts_new_logins` marker is not required and not
  changed); a missing pool is created with `members = ["<name>"]` and
  `accepts_new_logins = true`. Joining a pool whose first member sets
  `cloak_mode` or `cloak_strict_mode` copies those keys onto the new
  entry, and the confirmation shows them. A pool the entry cannot join
  (a different format, destination, auth or vendor) or a `pools` value
  that is not a table is refused before the login runs, with nothing
  written. If the write fails after the login, the rerun command the
  error names includes `--pool <name>`, under the same quoting rule as
  `--label`. `--pool` is refused without `--login`, and with `--format`
  or `--region`.
- The credential comes from `--api-key-env`, `--secret-ref`,
  `--api-key-stdin` (captured to the managed `file://` store) or, on a
  terminal, the matching conventional environment variable (not offered
  for an entry on the AWS cloud) or a hidden prompt. `--secret-ref` takes
  `env://`, `file://`, `oauth://`, `aws://profile/<name>` or `aws://chain`;
  anything else, `literal:` included, is refused without repeating the
  value.

The old `--kind` flag is refused with a message naming `--format` and
`--login`; nothing is written.

## Prompt-cache auto-emission (`[cache]`)

When a caller sends no `cache_control` breakpoint of its own, routectl
can add a single top-level ephemeral 5-minute breakpoint over the
stable cacheable prefix (system prompt + tool name/description strings)
on the dispatch path. For a capable upstream this turns an
otherwise-uncached prefix into a prompt-cache hit on the next request
that reuses it, with no client change. The injection is **lossless**:
it is applied to a per-attempt clone, never the original request; it is
skipped entirely whenever the caller already supplied any breakpoint
(so it can never break a caller's own caching); and the injected shape
is re-validated before dispatch and rolled back on any doubt.

The optional `[cache]` block is the only operator switch for
auto-emission; past it, each provider's `cache_capability` decides. A
missing block keeps the default: auto-emit enabled.

```toml
[cache]
# Master switch for dispatch-path auto-emission of both cache
# breakpoints (front and terminal). Default true.
auto_emit_top_level_breakpoint = true
# Stabilize the tool-array order on the non-Claude-Code OAuth Anthropic
# path so a random client tool order can still hit the prompt cache.
# Default true.
normalize_tools = true
```

Auto-emit applies to completions and streaming. It is **not** applied to
`count_tokens` (`/v1/messages/count_tokens`), which is a probe and never
writes a cache entry.

### Per-provider capability (`cache_capability`)

routectl only auto-emits a breakpoint to a provider it knows honors one.
`cache_capability` is a tuning key every format takes; an entry that
omits it gets its format's **conservative** default:

| `format` | `supports_top_level_cache_control` | `cache_hit_observable` |
|---|---|---|
| `anthropic-messages`, `base_url` on `api.anthropic.com` or the AWS `cloud` | true | true |
| `anthropic-messages`, any other `base_url` | false | false |
| `bedrock-invoke` | true -- see below | true |
| `bedrock-converse` | false -- see below | true |
| `openai-responses` | false (server-side auto-cache; no explicit breakpoint) | true |
| `gemini`, `gemini-cloud-code` (under development, not ready to use) | false (implicit prefix caching; no explicit breakpoint) | true |
| `openai-chat` | false | false |

When `supports_top_level_cache_control` is false, auto-emit of the
terminal marker is skipped for that provider. `cache_hit_observable`
says whether the upstream reports cache reads back. It is still accepted,
but has no effect. An explicit `cache_capability` replaces the
default whole, on any format and any destination:

```toml
# An anthropic-compatible third-party host that DOES honor a top-level
# breakpoint and DOES report cache hits.
[providers.compat-anthropic]
format = "anthropic-messages"
base_url = "https://example.invalid/v1"
credential = "env://COMPAT_ANTHROPIC_API_KEY"
auth = "x-api-key"
cache_capability = { supports_top_level_cache_control = true, cache_hit_observable = true }
```

Both keys of the inline table are required.

**anthropic-messages on another host fails closed.** An
`anthropic-messages` entry whose `base_url` is on `api.anthropic.com`
(or that reaches Bedrock's managed Anthropic surface through `cloud`)
gets the optimistic `true/true` default -- those servers honor a
top-level breakpoint. An entry pointed at any **other** host is treated
as an Anthropic-compatible third party that may 400 on or silently drop
a top-level breakpoint. With no operator override, such an entry fails
closed (`false/false`) and is never auto-cached. An operator who knows
their host supports caching sets `cache_capability` explicitly to opt in.

**The two Bedrock formats default differently.** Bedrock honors prompt
caching only via per-block markers -- a `cachePoint` block on Converse, a
per-block `cache_control` on Invoke -- never a routectl-injected
top-level marker on the wire:

- `bedrock-invoke` gets `true/true`, so auto-emit
  runs. The bedrock-invoke egress lowers a routectl-injected top-level
  `cache_control` onto the last cache-eligible content block of a user
  or assistant message -- the per-block form Invoke honors; a `system`
  turn kept in place is never a target and ships as sent -- and re-validates the resulting
  breakpoint sequence before the body ships. When no eligible block
  exists, the top-level marker is dropped and the request goes out
  uncached (logged at WARN) instead of 400ing. When the lowered
  arrangement would break the breakpoint rules (more than four, or a 5m
  ahead of a 1h), the target refuses the request locally
  (`cache-breakpoint-cap` / `cache-ttl-order`) and the chain moves to its
  next target, as anthropic-messages does. Only a caller's own top-level
  marker can reach that refusal: routectl auto-emits its marker only when
  the request carries no breakpoint at all.
- `bedrock-converse` gets `false/true`: a top-level marker lands
  in `additionalModelRequestFields` and never becomes a `cachePoint`, so
  auto-emit is skipped (`auto_skipped:no_capability`) rather than
  silently no-op'd, while hit usage is still reported back
  (`cache_hit_observable = true`).

Caller-supplied per-block markers are unaffected on either format and
still cache normally.

### Per-block front marker

Besides the terminal top-level marker, the dispatch path can place a
**per-block** cache breakpoint at the FRONT of the cacheable prefix (the
last wire-eligible system block, else the last custom tool definition).
Whether it does is fixed by the entry's format and destination; there is
no per-provider setting:

| Provider entry | Front marker |
|---|---|
| `anthropic-messages` on `api.anthropic.com` or the AWS `cloud` | emitted |
| `anthropic-messages` on any other `base_url` | not emitted |
| `bedrock-invoke`, `bedrock-converse` | not emitted |
| every other format | not emitted |

Only those `anthropic-messages` entries take it: that is the population whose
terminal marker is already auto-emitted, so the front marker adds no new
upstream shape. Everywhere else the front decision records
`auto_skipped:provider_disabled`. The global `[cache]` switch withholds
both markers.

**A cachePoint below the upstream's minimum prefix is a silent no-op.**
AWS (and Anthropic) only cache a prefix that clears a per-model minimum
token count; a marker emitted on a shorter prefix is accepted and simply
never produces a cache entry. routectl does not gate emission on an
estimated token count -- the estimate would be wrong often enough to
withhold markers that would have cached -- so a small-prefix request may
record `auto_emitted` while the upstream reports no cache write. Read the
decision alongside the reported cache-write tokens, not on its own.

An `anthropic-messages` entry on another host can opt in to the terminal
marker with `cache_capability` (above); it never receives a front marker.

### Tool-array normalization (`normalize_tools`)

`normalize_tools` (bool, default true) sorts the outbound `tools` array
by each tool's final wire name on the non-Claude-Code OAuth Anthropic
path. Many clients emit their tool definitions in a nondeterministic
order from run to run; because the tool block sits inside the cacheable
prefix, a reshuffled order breaks the prompt-cache prefix even though the
tool set is identical. Sorting by wire name gives that prefix a stable
byte shape so it keeps hitting the cache regardless of client emission
order.

The sort is applied only when it is provably safe: every entry must be a
named custom tool with a unique name. Any opaque or server-side tool
entry, or a duplicate name, disables the sort for that request (the array
is passed through untouched), so normalization can never reorder a set it
cannot fully reason about.

```toml
[cache]
# Kill switch: set false to pass the client's tool order through
# verbatim on the OAuth Anthropic path.
normalize_tools = false
```

A missing `[cache]` block keeps the default: normalization enabled.

## Learned capability tempo (`[capability]`)

routectl learns per-provider capability signals (which upstreams honor
which features) and lets a negative decay back into a re-probe over time.
The optional `[capability]` block is the **global** control surface for
that subsystem: a kill switch plus the tempo knobs. A missing block keeps
the defaults below.

A refused setting is repaired as often as the provider names a value it was
not sent yet for this request, within the limit of five repairs per request.
It does not matter whether the refused value came from the client, from what
routectl learned, or from an earlier repair. When the provider names no new
value, or one that contradicts the refusal, the refusal is handled like any
other error from the provider. A web search left out after a refusal is one of
the five.

**When a repair is proven.** A changed or removed setting is proven when a
later attempt on the same target succeeds with the repair, or when the provider
goes on to refuse a different request field. That refusal must name the field in
a form routectl reads as certain, and the request that was sent must be known to
carry the field. A refused token limit that repeats another number than the one
sent, or a temperature range that allows the value sent, proves nothing. A
refused web search tool is no such refusal: a web search left out is proven only
by a later successful attempt on the same target without it, and no token count
learns one. One left out after a refusal routectl did not recognize is never
proven, and neither are search results sent as JSON data after one. A repair that is not proven teaches nothing and leaves what was
learned before.

Proof alone does not decide what is learned:

- A raised token limit or thinking budget, a temperature moved into a range, and
  a setting removed because only its value was refused are never learned.
- An effort level is learned only when
  [the thinking in the refused request](LOGGING.md#envelope-field-repair-warn)
  allows it.
- A refusal that only suggests the field needs
  [a second request](LOGGING.md#envelope-field-pre-flight-decision-debug--warn)
  that confirms it.
- A re-test of a learned refusal follows
  [its own rule](LOGGING.md#envelope-field-repair-warn), and so does a server on
  this machine, below.

A client that turned thinking off can end with thinking on, when the provider
accepts nothing else: a refused `disabled` can become `adaptive`, and a
refused `adaptive` can become `enabled`. Each step is logged as
`field_rewrite_repair` and counted as a lossy repair, a first refusal and a
repeated one alike.

A refused request field is also repaired when the provider is a server on
this machine, but that refusal is not learned: the retry serves the one
request, and the next one is sent as the client asked and repaired again. A
request repaired this way teaches no other capability either, however it ends;
one that needed no repair teaches as on any provider. Token counts are recorded
for both, as for any request.
Local means a `base_url` whose host is a loopback address (`127.0.0.1`,
`[::1]`), an unspecified address (`0.0.0.0`), `localhost` or a name under it,
or a stock hosts-file name such as `ip6-localhost`. The name is not resolved.

```toml
[capability]
# Master switch for the learned-capability subsystem. Default true.
enabled = true
# Hours a learned negative acts before it lapses into a single re-probe.
# Default 48.
decay_hours = 48
# Hours a pending single-observation inferred signal waits for a
# confirming second observation before it resets. Default 1.
inferred_window_hours = 1
# Capability keys declared ESSENTIAL globally: a target that only fails on
# one of them is routed away from rather than having the capability
# stripped in place. Default empty (the baked strip-vs-route table applies).
essential = []
```

- **`enabled`** (bool, default true) -- the master switch. When off,
  learned entries stay resident but inert: no answer teaches, refreshes or
  clears one, and no stored verdict or limit is used before sending. A
  request the upstream rejects for a field it can attribute is still repaired
  on the same target, within the usual per-request repair limit; the
  repair shows in the request log and usage row and is not remembered, so the
  next such request is repaired again. Turning learning off also stops work
  admitted earlier from teaching when it finishes, even if learning is turned
  back on before then; writes already accepted by the usage writer still land.
  While it is off, `routectl doctor` and the dashboard's Doctor tab warn
  "Learning is off. Stored entries are not used or updated. Eligible requests
  can still be repaired after rejection, within the per-request limit.", and
  on the dashboard's Models tab every capability row the learned tier decides
  keeps its stored value with one note under it, "Stored, not in use", in
  place of any routing or fallback note. Rows an override, a pin, the lane's
  representability or the shipped seed decides, and cells whose nicknames
  disagree, are not marked. A learned row on a beta flag the shipped seed
  withholds reads the seed's "Withheld by default" instead, with the note
  "Learned refusal not in use" or "Learned suspicion not in use", and
  `routectl doctor` names both facts in that cell
  (`refused[live] not in use; withheld by default[seed]->withhold`). With
  learning on, the same Models row reads "Withheld by default" for a learned
  suspicion (pending or advisory) with the note "Learned suspicion does not
  affect routing"; a learned refusal with learning on reads "Refused", with a
  note saying what happens to a request where routectl can tell.
- **`decay_hours`** (u64, default 48) -- how long a learned negative acts
  before it lapses into a single re-probe. A field negative a free token
  count re-checks (on a lane that has such a count) does not lapse at that
  deadline: only that re-check, once its clear is durable, retracts it. A
  fixed 48h backstop past the decay deadline bounds this; a negative the
  re-check has not retracted by then lapses into the ordinary re-probe.
  A config reload that changes this value applies it to what is learned or
  refused again from then on. An entry already stored keeps its deadline
  until routectl restarts, which recalculates it with the new value.
  After a restart, the next re-probe can come earlier or later than it would
  have, for example when a record was lost from the usage database.
- **`inferred_window_hours`** (u64, default 1) -- how long a pending
  single-observation inferred signal waits for a confirming second
  observation before it resets.
  A config reload that changes this value applies it to every second
  observation that arrives from then on. A signal already confirmed or
  reset keeps that result until routectl restarts, which decides it again
  with the new value.

The `routectl doctor` capability matrix flags a verified capability as
stale once it was last seen more than 14 days ago. The hint is fixed and
display-only: it never affects routing.

### Which learned refusals change the order of a chain

A learned refusal belongs to one provider entry and one upstream model. What
it does to a chain depends on what was refused:

| Refused | Later requests that carry it |
|---|---|
| A setting routectl removes: `temperature`, `top_p`, `presence_penalty`, `frequency_penalty`, `thinking.display`, `parallel_tool_calls`, `inference_geo` when it is `global`, or a field from [`payload_extras`](#payload_extras-merge) | stay on the target and go out without it |
| Search results in a tool result, on Bedrock Converse | stay on the target and go out as JSON data |
| A setting routectl changes: an output limit above the learned limit, an effort level, a thinking type | stay on the target and go out with the learned value |
| A web search offered beside other tools, unless `web_search` is listed in `essential` | stay on the target and go out without it |
| Something the request depends on: a web search it requires or offers alone, computer use, structured output, a forced tool choice, or a capability listed in `essential` | try the target after the others |
| The model itself, for one Codex account ([`model_access`](#a-model-one-codex-account-may-not-use-model_access)) | try the target after the others |

A target keeps its place for a setting only when routectl will repair the
request before sending it. Otherwise the target is tried after the others, as
for something the request depends on. That is the case when:

- the refusal is not yet confirmed by a saved record, or a write to the usage
  database failed since routectl started;
- the learned limit is unusable (below 4096 tokens), or no replacement value
  is stored;
- the replacement is itself refused there, for example an effort level whose
  learned replacement is refused too;
- the same request also carries something from the last two rows that the
  target refused.

`parallel_tool_calls` and search results on Bedrock Converse never change the
order, repaired before sending or after a refusal. With learning off no learned
refusal changes the order, and `[capability.overrides]` decides before any of
this.

When the target then fails for another reason, the next one gets the client's
own request, with the setting. The kept target is also tested again by
ordinary traffic. A removed setting is sent to it on the first whole (not
streamed) completion that carries it after a restart and on about one in 100
whole completions after that, and is sent again from then on if the provider
accepts it. `parallel_tool_calls` is tested this way only by a completion that
asks for one tool call at a time and offers tools, and on `openai-responses` and
Bedrock Mantle only after `decay_hours`. Streams and token counts neither run this test nor count towards
it, so with streamed traffic only, a removed setting is tested again after
`decay_hours`, as a changed setting is. `inference_geo` and a field from
`payload_extras` that routectl does not know are always tested only after
`decay_hours`. `thinking.display` on
`anthropic-messages` is tested with a free token count instead.

### A model one Codex account may not use (`model_access`)

Codex can refuse a model for the ChatGPT account that asked:

```
The '<model>' model is not supported when using Codex with a ChatGPT account.
```

When a provider entry using a stored Codex login (`oauth://codex`) gets
exactly this answer, routectl goes on to the next target, including another
account on the same endpoint, and remembers the refusal under the capability
key `model_access`.

- **What it covers** -- one account and one model: the provider entry and the
  upstream model that were refused. The account's other models and other
  accounts are unaffected. In a pool, each member entry has its own.
- **What it does** -- later requests try that target last, and the others keep
  their order. It is never a refusal: when every target is restricted, each is
  still tried in order and the client gets Codex's own answer.
- **When it ends** -- after `decay_hours`, when the next request tries the
  account in its usual place again; as soon as the account serves the model;
  when a reload finds a new login behind the entry or a changed provider
  entry; or at a restart. It is kept in memory only: no record of the
  restriction, and no account id, is written to the usage database, so after
  a restart it is learned again from the next refusal.
- **What teaches nothing** -- any other answer, including a plain
  `model_not_found`; a client's own forwarded credential; an API key; and an
  entry whose `account_id_ref` names anything but its own login.
- **A login replaced on disk before a reload** -- routectl can pick up the new
  login when the old one is rejected. The account is still tried last for that
  model until the next reload, or until the new login serves the model.

`routectl doctor` lists the current ones from the running daemon under
`[Model access]` with the lane, action, age and expiry, and the dashboard's
Models tab shows them on the lane as a "Model access" capability. They are not
counted among its model problems. `routectl capability purge <lane>
model_access` drops one.

`[capability.overrides]` accepts the key, and it takes effect only on an entry
that can learn the restriction, one using its own stored Codex login. On any
other entry it does nothing, and `config check` does not report that. The key
is reserved: it never applies to a client tool whose type is `model_access`.

### When a provider's address changes

What routectl learned about a provider entry holds for the address it was
learned at. When the entry keeps its name but its `base_url`, or the `region`
of its `cloud`, changes, by a config reload or while routectl was stopped, its
refused features, removed and changed settings, learned limits and purged beta
defaults are forgotten, and the next request goes out as asked. Pointing the
entry back starts fresh too. Another spelling of the same address (a trailing
slash, the case of the host), a new credential and changes to other entries
keep everything. Requests in flight during such a reload teach nothing.

The usage database recognizes an address by a digest, one record per provider
entry; it never holds the address itself. The digest is not salted, so a secret
in a `base_url` path should be long and random. The record stays in the
database after the entry is removed from the config.

### Global essential capabilities (`essential`)

Some capabilities routectl knows how to **strip**: when a target only
fails on one of them, the request proceeds against that target with the
capability removed rather than routing elsewhere. `essential` is the
operator's veto over that choice. A key listed here is treated as
essential everywhere: a learned negative on it routes the request away to
a target that supports it, and nothing is stripped.

```toml
[capability]
essential = ["advisor", "context_management"]
```

- **Accepted keys** -- any capability key routectl knows: the well-known
  keys (`web_search`, `computer_use`, `structured_output`,
  `prompt_caching`, `thinking`, `forced_tool_choice`) plus every key the
  strip table can act on
  (`advisor`, `context_management`, `tool_changes`). An unknown key fails config load
  naming the key, so a typo surfaces instead of sitting inert. Listing a
  key that already routes away is accepted as an idempotent declaration.
  Listing `web_search` keeps a search that is offered beside other tools in
  the request, so a refusal of it moves the request.
- **Rejections quote the key** -- the offending entry is rendered inside
  backticks (`` `advisor ` ``) so a defect you cannot see in prose, such
  as a stray leading or trailing space, shows its exact bounds. When the
  entry is an exact whitespace-or-case variant of an accepted key
  (`"advisor "`, `"Advisor"`), the error adds a `did you mean `advisor`?`
  hint naming which difference it is. A plain misspelling is already
  visible in the quoted key and gets no guess.
- **`reasoning_replay` is not accepted** and is rejected naming the
  carve-out. Replayed reasoning artifacts are dropped by the target
  lane's own replay path rather than by this key-only consult, so replay
  negatives never reach it -- accepting the key would pin a
  meaningful-looking no-op into the config vocabulary.
- **Tightening only** -- this list can turn a strip into a route-away; it
  can never turn a route-away into a strip. There is deliberately no
  config path to the loosening direction: making a capability droppable
  requires a strip recipe in code, since a strip with no recipe would
  dispatch a request that is guaranteed to fail.
- **Not a support override** -- `essential` changes only the RESPONSE to a
  learned negative. It does not mask a negative the way
  `[capability.overrides].force_supported` does, and it does not
  hard-drop a target the way `unsupported` does. The negative itself
  stays exactly as learned.
- **Global, unlike `[capability.overrides]`** -- the absence of a
  target-spec path segment is the point: droppability is operator intent
  that holds for every target, while support is a per-target fact.
- **Hot-reloadable, and it keeps learned state** -- the list is re-read
  on every router build, so adding or removing a key takes effect on
  reload. Flipping it does NOT expire the learned negatives it affects:
  they are still true, and re-probing one would send a request the
  operator just declared should route away.
- **When every lane refuses: the request fails** -- on a complete or
  stream request, if every target in the chain refuses a requested
  capability outright, routectl answers 400 `invalid_request_error` naming
  the capability before contacting any upstream, rather than walking the
  chain into the same rejection on each lane. A target refuses outright
  when its learned negative is self-identifying (the upstream named the
  capability; an inferred negative never counts), from the F1 or F2
  phase, and routes the target away: the capability is not strippable
  there, or it is listed in `essential`. So listing a droppable key here
  is what lets it fail the request rather than be stripped. A lane the
  operator pins (a beta floor that re-adds the capability's token) or
  masks with `force_supported` never counts, and count_tokens requests
  keep the soft tail. A lapsed negative whose re-probe slot is free sends
  that probe instead of failing; the refusal lifts on its own once a
  re-probe succeeds.
- **Escape hatches** -- `[capability.overrides.<spec>].force_supported`
  on one lane makes that lane serve the capability again (and so ends the
  refusal), and `routectl capability purge` removes a wrong learned
  negative. The refusal WARNs (`event=hard_exclusion`, see LOGGING.md)
  and counts on `rc_capability_hard_excluded_total`.

Operator capability overrides nest under this parent as
`[capability.overrides]` (keyed by `"provider"` or `"provider:nickname"`)
rather than a new top-level section. A missing `[capability]` block
deserializes to the defaults above, and an unknown key inside the block
fails config load rather than being silently ignored.

### `[capability.overrides]` IS the durable-decision surface

`[capability.overrides]` is where a capability decision **persists**.
Everything the daemon learns from live traffic is an OBSERVATION: it
lives in the running process's registry, is replayed from the usage
ledger at boot, and decays on its own schedule. An entry in
`[capability.overrides]` is an operator DECISION: it is re-read on every
router build, it never decays, and no amount of traffic can teach around
it.

That distinction is what the purge command below is scoped by, and it is
deliberate that there is no runtime store on the other side of it.
A second place to record the same intent would be a second place for it
to disagree with the config file, and the config file is the one an
operator can read, review, and put in version control.

```toml
# Pin a decision: this target does not support this capability, forever,
# regardless of what live traffic later suggests.
[capability.overrides."anthropic:sonnet"]
unsupported = ["web_search"]

# Or the other direction, on another target: mask a learned negative you
# believe is wrong. Both lists may also sit in one entry.
[capability.overrides."anthropic:opus"]
force_supported = ["prompt_caching"]
```

**Masking a learned verdict you read in `doctor` or `/status/health`.**
Copy the capability key exactly as the matrix column (or the status row's
`capability_key`) shows it; that string is the override key, envelope-field
verdicts included. The override's target is the `[providers]` entry, the
part of the lane before `#`, not the lane itself: for a verdict learned on
lane `anthropic#claude-opus-5-5` write `[capability.overrides."anthropic"]`
(or `"anthropic:<nickname>"` to scope it to one model). A learned verdict
carries a value (`shape:<v>` for a rewrite, `ceiling:<n>` for an output
limit; `-` for a drop or a catalog key), shown beside the key; the override
names only the key. Effort levels are learned one key per level, so to send
every effort level as the client wrote it on a lane, list each level's key
the lane learned:

```toml
[capability.overrides."anthropic"]
force_supported = [
  "field:output_config.effort.max",
  "field:output_config.effort.xhigh",
]
```

Besides the tool-type and well-known keys, the request side derives
`forced_tool_choice` whenever `tool_choice` forces a tool call (Anthropic
`any` / a named `tool`, OpenAI `required` / a named `function` / an
allowed-tools list in `required` mode, Converse `any` / a named `tool`; never
`auto` or `none`, nor a choice typed `custom`, `mcp` or like a hosted tool).
Listing it under `unsupported` routes forced requests away from that target
before dispatch while leaving every other request on it. The key routes away
and is never stripped: routectl does not remove a forced `tool_choice` to
make a target accept the request. One exception is a
target that leaves out a freeform tool its format has no form for. It
still serves the request, without the choice, when the choice names that
tool, or demands some call (`required`, `{"type": "any"}`) and no tool is
left, and no other usable target in the chain would send the choice. A
bare `"any"`, or a choice naming a tool the client did not declare, stays
restricted.

### Dropping ONE learned observation (`routectl capability purge`)

To make the daemon forget one thing it learned -- without pinning
anything -- ask the running daemon:

```bash
routectl capability purge <lane> <capability>
# e.g.
routectl capability purge anthropic#claude-sonnet-4-5 web_search
```

`<lane>` is the learned lane exactly as `routectl doctor` prints it:
`<provider>#<upstream>`, the `[providers]` entry that egresses the
request and the upstream model id it sends.
Learned facts key on that pair rather than on a `[models]` nickname, so
every nickname for the same upstream on the same provider shares one
entry, and one purge clears it for all of them. For a pooled model the
provider half is the member entry of the seat that learned it. A value
that is not of that form (a bare nickname, for instance) is refused
locally with an error and a non-zero exit -- never reported as "nothing
to purge".

What it does and does not do:

- **It removes ONE observation, not a decision.** The next request
  re-evaluates that capability from scratch, and traffic that provokes
  the same rejection teaches the same negative again. If you want the
  decision to stick, write it under `[capability.overrides]` above --
  the command's own output says so.
- **It succeeds only once the removal is DURABLE.** The daemon writes the
  matching `cleared` row to its capability ledger and waits for that
  write to commit *before* it removes the entry from memory and reports
  success. That ordering is the whole guarantee: a purge reported as done
  has already been persisted, so the next restart cannot bring the
  verdict back. When the write cannot commit -- the usage database is
  unavailable or failing, or the command is interrupted mid-commit --
  the purge removes nothing and the command exits non-zero telling you to
  check and retry. The entry keeps acting, unless its provider's address
  changed meanwhile, which removes it. These outcomes are reported
  distinctly, because they need different responses from you:
  - **could not persist** -- check the daemon's usage database, then run
    the command again if still needed. This purge removed nothing.
  - **busy** -- something else holds that entry for the moment: another
    purge of the same key, an automatic re-probe of that entry that has
    not settled yet (a request testing whether the upstream now accepts
    the capability), or a configuration reload that has started but not
    finished. Wait a moment, then run the command again if the entry is
    still there. Nothing changed.
  - **configuration reloaded** -- the daemon reloaded while the command
    ran, so it acted on configuration that is no longer live. Run it
    again. Nothing changed.
  - **superseded** -- the entry, or the address of its provider, changed
    while the command ran, so this purge removed nothing. Check the current
    state before running it again.
  A `model_access` entry is the exception: it is kept in memory only, so its
  purge writes no row and does not need the usage database.
  Retrying is always safe: in every one of those the purge removed
  nothing, and a purge of an already-purged key is a clean no-op rather
  than a second removal.
- **Interrupting the command does not interrupt the purge.** Once the
  daemon has accepted the work it owns it: closing the connection, or
  Ctrl-C-ing the CLI, leaves the daemon to finish committing and to
  either complete the removal or remove nothing. You lose the answer,
  not the outcome -- run the command again to see where it
  landed. A purge in flight briefly reports *busy* for that same key,
  which is the daemon telling you its own settlement still holds it.
- **A purge and a configuration reload exclude each other.** Whichever
  starts first wins; the other is told to retry, and neither leaves
  partial state. This is why a reload during a purge (or the reverse) can
  report busy rather than simply queueing.
- **It goes through the daemon, and requires one to be running.** The
  verdict lives in the daemon's memory, so an offline edit of the usage
  database would remove nothing that is currently steering routing, and
  writing to a database the daemon holds open risks the database itself.
  The command never opens it. With no daemon reachable, the command
  reports that clearly and exits non-zero, having changed nothing.
- **It is loopback-only, on the daemon's existing auth.** The control
  route sits on the same server, the same port, and the same
  `[server.auth]` gate as `/v1/*` -- it introduces no credential scheme
  of its own. [What `routectl doctor` says about the token it
  sends](#the-needs-attention-block-and-the-attention-member) holds for this
  command too. Three checks narrow it further, none of them
  authentication, and each buying a DIFFERENT property (no one of them
  substitutes for another):
  - **a non-loopback caller is refused outright**, even on an
    `--unsafe-public` bind -- that flag exposes inference, not
    administration;
  - **an authority that does not name a loopback endpoint is refused.**
    This is the anti-DNS-rebinding check, the same one the `/status*`
    subtree carries. It is what stops an attacker who controls a hostname
    from pointing it at `127.0.0.1`: a page on that name is then
    *same-origin* with the daemon, so it needs no preflight, its caller
    really is loopback, and nothing about its body distinguishes it --
    only the authority it claims does. Every claim is checked and each
    must pass: every `Host` header value (a request may send the header
    more than once), and the request URI's authority (HTTP/2 sends
    `:authority` there and no `Host` at all). A `Host` value routectl
    cannot read as text is refused rather than ignored -- a claim it
    cannot evaluate has not been checked. A request carrying no authority
    at all -- plain origin-form from a hand-rolled client -- is
    permitted, because it makes no claim and the rebinding vector is a
    browser, which always sends one. Bracketed authorities must hold a
    real IPv6 literal, and a ZONE-SCOPED one (`[fe80::1%eth0]`) is
    deliberately unsupported: a zone index names a local interface rather
    than an endpoint, so it cannot be compared against the address
    routectl bound. Such a request is refused -- reach the daemon by its
    loopback or bound literal instead. The read-only `/status*` subtree
    checks the same claim sites with the same fail-closed handling, but
    against a WIDER allowlist: it also admits the address routectl is
    bound to, and under a wildcard bind (`0.0.0.0` / `::`) it degrades to
    accepting any well-formed authority naming the bound port -- on such
    a bind the listener token above carries the real access decision;
  - **a non-JSON `content-type` is refused.** This buys exactly one
    thing: a browser's preflight-free *simple* cross-origin request
    (`text/plain`, a form encoding) cannot reach the mutation, because
    requiring JSON forces a preflight the daemon never answers. It says
    nothing about the rebound same-origin case above.
- **The command always talks to loopback.** `[server] host` names what
  the daemon BINDS, so the command derives its destination from it rather
  than dialing it as written: a literal loopback address is used exactly
  as bound, a wildcard bind (`0.0.0.0` / `::`) becomes the matching
  family's loopback address. Anything else is refused locally, before your
  listener token is even read, and nothing is sent. That includes a
  specific non-loopback bind -- a daemon bound only to `10.20.30.40` is
  not listening on loopback, so quietly retargeting the call would send
  your token to whatever *other* process holds that port -- and it
  includes every hostname, `localhost` among them: a name picks no
  address family (`localhost` may be `127.0.0.1`, `::1`, or both), and
  resolving it would hand the choice of destination to a resolver. Set
  `[server] host` to an explicit `127.0.0.1` / `::1`, or to a wildcard. The command also
  bypasses any configured HTTP proxy and never follows a redirect, for
  the same reason: a control call is a conversation with a process on
  this machine.
- **Purging something that is not there is a clean no-op**, reported as
  such and exiting zero, so re-running it is safe.
- **It touches learned entries only.** It never edits your config, your
  `[capability.overrides]` cells.

## Context reduction (`[reduction]`)

routectl can strip insignificant whitespace from JSON-formatted string
tool content before it sends a request. The targets are
`tool_result.content` and `tool_use.input` when they hold a JSON-valued
**string** (for example, a tool that returns pretty-printed JSON as
text), and the `function.arguments` string of each entry in an OpenAI
Chat Completions message's `tool_calls`. This shrinks the bytes
sent upstream without changing what the model sees, so it can lower the
token bill for clients whose tools emit indented JSON text. It is a
**no-op** for raw-text tool output (nothing to strip).

The transform is **lossless** and **cache-safe**:

- **Lossless** -- a custom whitespace-only lexer drops insignificant
  whitespace between JSON tokens; it never reparses through serde and
  never reformats string/number/literal token text. Anything that is not
  recognizable JSON is left byte-for-byte unchanged.
- **Cache-safe** -- it mutates ONLY the region strictly after the last
  caller `cache_control` breakpoint (the mutable message tail). The
  cacheable prefix every caller relies on is never touched, so reduction
  can never invalidate a caller's prompt cache. It runs on a per-attempt
  clone, after overlays, never the original request.
- routectl does NOT touch structured JSON `Value` tool content -- those
  are already reserialized compactly on the wire. Only whitespace held
  inside a JSON-valued string survives to the model, so those strings
  are the only targets.

Reduction is applied to completions and streaming. It is **on by
default**; an operator opts out globally or per provider.

The optional `[reduction]` block is the **global** master switch. A
missing block keeps the default: reduction enabled.

```toml
[reduction]
# Master switch for dispatch-path context reduction (whitespace-only
# minify of JSON-valued string tool content in the mutable tail).
# Default true; set false to opt out.
enabled = false
```

### Per-provider switch (`reduction_enabled`)

Each `[providers.X]` entry carries an optional `reduction_enabled`.
`None` (omitted) inherits the global switch; `false` disables reduction
for that provider even when the global switch is on. The effective
decision is "global `enabled = true` AND provider not explicitly
`false`".

```toml
[reduction]
enabled = true

[providers.compat-a]
format = "openai-chat"
base_url = "https://example.invalid/v1"
credential = "env://COMPAT_A_API_KEY"
auth = "bearer"
# Inherits the global switch (reduction ON for this provider).

[providers.compat-b]
format = "openai-chat"
base_url = "https://example.invalid/v1"
credential = "env://COMPAT_B_API_KEY"
auth = "bearer"
# Opt this provider out while leaving the global default on.
reduction_enabled = false
```

Each request's reduction decision is recorded in the usage database, in
the `reduction_decision` column of its row: `applied`,
`skipped:disabled`, `skipped:no-tail`, `skipped:nothing-to-strip` or
`skipped:unknown`. It is the decision for the last provider the request
was sent to. Four counters sit beside it
(`reduction_strings_compressed`, `reduction_strings_skipped`,
`reduction_strings_rejected`, `reduction_bytes_saved`), summed over
every provider the request was prepared for. Counts only are stored,
never request content. When reduction strips bytes, a
`context_reduction` line is also logged at DEBUG (counts only, no
bodies); a request whose reduction was skipped logs nothing. The older
`reduction_strategy` column is write-stopped (retained in the schema,
NULL for every row written by this version onward). See
[LOGGING.md](LOGGING.md).

### Kill switch: `[reduction] enabled` is the live off switch

`[reduction] enabled` is hot-reloadable, and it IS the kill switch. There
is no separate emergency knob: setting it to `false` and letting the
running daemon reload turns the reducer off without a restart.

- **Scope** -- the global switch governs every provider. A per-provider
  `reduction_enabled = false` narrows reduction for one provider; only the
  global switch turns the whole transform off.
- **Effect on the next request** -- each HTTP handler pins ONE router
  snapshot at request entry and dispatch reads the reduction switch off
  that snapshot. So the first request admitted after the swap skips the
  reducer. Other request shaping still runs (config overlays and
  cache-marker placement, for example), so turning reduction off does not
  make the outbound request byte-identical to what the client sent.
- **In-flight requests keep the old state** -- a request admitted BEFORE
  the swap uses its pinned snapshot for its WHOLE fallback chain, so a
  chain entry prepared after the flip still reduces. This is documented
  behavior, not a defect: pinning is what keeps one request's bytes
  self-consistent across retries and fallbacks. In-flight requests drain
  in seconds; the switch is immediate for everything admitted after it.
- **A rejected reload changes nothing** -- if the candidate config fails
  parse or validation, the running router (and its reduction state) stays
  live and the daemon logs a WARN naming the failure. The switch does not
  half-apply.
- **One-time cache churn is expected in BOTH directions.** Reduction runs
  before auto-cache, so a session whose prefix was cached with the other
  setting re-writes its cache once after the flip, then is stable (the
  reducer is deterministic). That is churn, not corruption.

#### Recovery runbook

Run these in order; stop as soon as the transition log confirms the flip.

1. **Write the config.** Set `enabled = false` under `[reduction]` in
   `config.toml` (or `routectl config set reduction.enabled false`). Any
   editor works: the watcher handles atomic-rename writes.
2. **Verify the transition log.** Watch the daemon log for the reload
   success line carrying the before/after pair:

   ```bash
   ROUTECTL_LOG=routectl_cli::server=info ./routectl serve
   # config reloaded; router rebuilt and swapped ...
   #   reduction_enabled_before=true reduction_enabled_after=false
   ```

   Those two fields appear ONLY when the value actually changed, so their
   presence is the confirmation that the flip landed. See
   [LOGGING.md](LOGGING.md), "Config-reload transition fields".
3. **SIGHUP if the watcher did not fire.** No reload line at all means the
   filesystem event was missed, not that the config was rejected. Send
   `SIGHUP` to the daemon to drive the same reload coordinator directly:

   ```bash
   kill -HUP <routectl-pid>
   ```

4. **Restart if reload validation repeatedly fails.** A WARN naming a
   parse or validation error means the candidate config is bad -- fix what
   the message names first. If a config that `routectl config check`
   accepts still fails to reload, restart the daemon; a cold start runs the
   same loader with no prior state to carry over.

## Reading usage (`routectl usage`)

`routectl usage` is the read surface over the usage database. It opens
the DB **read-only** (never writes, never migrates, safe to run while the
daemon is live) and prints an aligned ASCII report.

```bash
./routectl usage                       # multi-window summary (default)
./routectl usage --today               # one calendar window
./routectl usage --this-week --by provider
./routectl usage --last-24h            # the 24 hours ending now
./routectl usage --since 2026-06-01 --until 2026-06-07 --detail
./routectl usage --all --db /path/to/usage.db
```

**Windows.** Exactly one window selector may be given:

| Flag           | Range                                            |
|----------------|--------------------------------------------------|
| `--today`      | local midnight today -> now                      |
| `--this-week`  | Monday 00:00 of the current ISO week -> now      |
| `--this-month` | the 1st at 00:00 -> now                           |
| `--last-24h`   | exactly 24 hours ending now                      |
| `--last-7d`    | exactly 7 days (168 hours) ending now            |
| `--all`        | all recorded rows                                |
| `--since D [--until E]` | `D` 00:00 -> end of `E` (or now if omitted), local |

"Local" is the host's time zone, read when the command starts (and per
request on `/status/usage`, `/status/query` and `/status/doctor`): the `TZ`
environment variable when set, where an empty value means UTC, otherwise
`/etc/localtime` (Windows uses the system zone). If the zone cannot be read,
the windows and printed timestamps use UTC and one WARN line says so. On a
day with a daylight-saving change, "today" spans its real 23 or 25 hours; a
midnight that falls in a skipped hour starts at the first time that exists.
`--last-24h` and `--last-7d` are trailing windows: fixed durations ending
now that never read the time zone, so they stay exactly 24 and 168 hours
across a daylight-saving change.

The ISO week starts **Monday**. With no window flag and no `--since`,
the command prints a multi-window summary (today / this week / this
month / all time) as separate blocks. The only trailing windows are
`--last-24h` and `--last-7d`.

**Breakdown.** `--by model|alias|provider|seat|client` rolls the rows up to
that dimension; omit `--by` to group by model. Every report ends with a
`total` row. `seat` is the credential each request was served with, as
recorded with the request and never read from the current config, so
switching, renaming or removing a provider moves no past request:

- the login's own name, for a request served by a login (`anthropic#work`);
- `#<entry>`, for a request served with the credential configured for the
  `[providers]` entry `<entry>`, such as an API key or a cloud credential;
- `(client-provided)`, for a request that used the client's own credential
  (`credential = "forwarded"`);
- `(unattributed)`, for everything else: a request that was refused or
  dropped before any attempt was recorded, and a request an older version
  recorded without saying which credential served it.

`client` is the program that sent each request, as recognized when the
request arrived: `claude_code`, `codex_cli`, or `other` for a client routectl
does not recognize and for a request an older version recorded without a
client. The dashboard shows them as Claude Code, Codex and Other.

The report reads
the same grouped query as `/status/query`, so for the same window and
grouping its groups and figures match the dashboard's, except for input:
the report's `input` includes cache writes, while the dashboard's In and
Input figures and the query's `input_tokens` are fresh input only.
`--detail` adds extra columns: cost, `ctx_peak` and `ctx_avg` (the largest and the mean
per-request prompt: fresh input plus cache read plus cache write, over
requests that reported any of the three; `-` when none did), `cache_wr`
(cache-write tokens of every lifetime), `ttft_p50`, `ttft_p90` and
`ttft_p99` (nearest-rank time to first token over streamed successes),
`tok/s` (output tokens of streamed successes over their summed generation
time) and `srv_tools` (server-side tool calls). Under the table it prints
two `latency:` lines for the window: TTFT p50 / p90 / p99 with the
throughput and the streaming share, then end-to-end latency p50 / p90 /
p99 over every request sent to a provider, failures included. These are
the percentiles `/status/query` reports for the same window and grouping.

**Cache-hit format.** The `hit%` column and the footer print a whole
percent at or below 99% (`98.6` reads `99%`) and one decimal rounded down
above 99%, so a rate short of 100 never reads as 100 (`99.96` reads
`99.9%`); exactly 100 reads `100%`. With no cache reads reported the
column reads `-` and the footer `cache hit n/a`.

**Cache writes.** The `input` and `cache_wr` columns count cache writes
from every row, and the cache-hit rate counts them from every row that
reported a cache read: a row written before
usage schema 21 contributes its 5-minute and 1-hour columns, a newer row
its recorded write total, and no write is counted twice. `cache_wr`
reads `-` when no row in the group reported a write and `0` when one
reported an observed zero.

**Cost.** Cost is derived at read time from the effective prices for
each row, field by field, in the order [Model
prices](#model-prices-modelsxpricing) gives: `[models.X.pricing]`, the
refreshed table, the shipped table. The tables are read once per `routectl usage` run and once per
dashboard query, so a table `routectl prices refresh` writes while the
daemon runs prices the next query with no restart; a copy that fails
validation keeps the previous table. Every money figure in the column
uses the dashboard's precision: cents at a dollar and above, tenths of a
cent below it (`$0.243`), and `$0.00` for a zero, so the CLI and the
dashboard print the same amount for the same range.

The cost column shows estimates at API prices. The charges themselves are not
recorded. The cell splits the estimate by the credential source recorded with
each request, never by what the config holds now. The source says which
credential was used, not who paid. The amounts are the `credential_sources` of
`/status/query`, and the cell never adds them together:

- `$X.XX`: the estimate for requests sent with a configured credential, such
  as an API key, a cloud identity or a pasted subscription token. `n/a` in its place means that there is no
  such estimate: no request in the row used one, or none of them had a price.
- `sub ~$X.XX`: the same estimate for requests sent with a login routectl
  manages. The **quota line** under the table shows how much of that account's
  window was used at its last recorded reading.
- `client ~$X.XX`: for requests sent with the client's own credential,
  forwarded.
- `unknown ~$X.XX`: for requests that do not record which credential was used,
  as for those recorded by older versions.

| Cell | The row holds |
|------|---------------|
| `$5.00` | configured credential only |
| `n/a (sub ~$12.34)` | managed login only |
| `$5.00 (+sub ~$12.34, +client ~$4.00, +unknown ~$8.00)` | every source |
| `n/a (sub ~$12.34, client ~$4.00)` | no estimate for a configured credential |
| `$5.00 (+sub) partial` | a managed login whose requests had no price |
| `n/a (subscription)` | a managed login with no amount, and no amount for a configured credential |
| `n/a (client)` | client's own credential only, with no price |
| `n/a` | configured credential only, with no price |

`partial` means that some of the row's usage has no price, so the amounts
leave it out. It covers the whole row and follows the last amount; with one
source it sits beside that amount, as in `$5.00 partial` and
`n/a (sub ~$12.34 partial)`. A row where every request had a price has no
`partial`, however many sources it mixes. (The dashboard draws one estimated
figure instead, and names what has no price on hover.)

**What has a price.** An amount covers only requests with a price for every
dimension they used (input, output, separately billed reasoning, cache reads,
each cache-write lifetime). A dimension with nonzero usage and no price leaves
its requests out, whether the rates come from a price table (`refreshed`,
`shipped` or `derived`) or from a partial `[models.X.pricing]` block: a source
that lists an input price but no cache-read price says nothing about cache
reads being free. The one exception is cache writes with no lifetime (below).
Requests have no price at all when there is no `[models.X.pricing]` and no
table row for them: the tables do not list the upstream, the provider's host
is ambiguous, or the provider entry is gone or now of another kind and the
kind recorded with the row, if any, has no vendor table of its own. That is
never shown as `$0`. A known `$0` price counts as a price: that dimension adds
nothing. Requests with a price that recorded no tokens read `0.00`. Reasoning
is billed by the provider kind **persisted with the row**, never by what the
provider is configured as now, so re-kinding a provider in place cannot
reprice history.

**Cache writes with no lifetime.** Cache writes are priced per lifetime,
so written tokens the upstream reported with no lifetime cannot be
priced, and routectl never guesses one: no rate of any lifetime is ever
applied to them. Cost is resolved per group of rows sharing a model,
provider, upstream, alias, provider kind, seat and credential source in
the window; under `--by client` each client's rows are such a group of
their own, while the total stays the one of the other groupings. When those
tokens are such a group's only gap, everything else it used is priced
(input, output, cache reads and the writes whose lifetime was
reported) and the group still names `cache write (unknown lifetime)`:
the figure is a priced subtotal, not the group's whole cost, for every
credential source alike. The
dashboard's cost figure leaves those tokens out and names their count on
hover. When any
other dimension it used has no price, or its lifetime split sums above
its total, the group has no price or API-equivalent value at all. The
tokens still count in `cache_wr` and the dashboard's cache-write
figure. A streamed Anthropic turn in which a server tool
such as web search adds content partway through the turn produces such
a row: the closing event reports the turn's whole cache-write total
with no per-lifetime split, and the split on the opening event covers
only the writes made before the tool ran, so the row records that split
and leaves the rest of the total with an unknown lifetime.

A footer reports the window's cache-hit rate, `cache_read / (cache_read +
input)` over the requests that reported a cache read, then the client
disconnects, the cancelled requests and the requests not sent to a provider,
then one `walk:` line with the
window's dispatch walk counts summed over its request rows:
`request-caused failures` (failed attempts the request itself caused) and
the targets passed over by an `excluded endpoint`, `model`, `target` or
`probe-run` exclusion. A row recorded before usage schema 20 adds 0. When
the ledger recorded a gap inside the window (request rows dropped before
they were written), the line ends with a `lower bound` clause naming the
gap rows and dropped rows: every count on it is then a minimum.

The `--detail` reduction block ends with a `validity:` note: it reports
counts seen, and a ratio or cost claim needs the running service's
usage-channel `dropped_full`, `dropped_closed` and `write_errors` counters
flat across the window.

If the database does not exist yet (or has never been written), the
command prints `no usage data yet (...)` and exits 0 -- it is not an
error. A database written by a newer routectl than the running binary is
refused with a clear error rather than misread. `--db` overrides the
`[usage] db_path` for one invocation.

### Context meter opening accuracy (`--opening-accuracy`)

`routectl usage --opening-accuracy` reports how close the Anthropic context
meter's anchored opening count came to the terminal input the upstream
later reported. It reads the opening diagnostics each Anthropic-ingress
streaming row carries in its `extra` column (see
[LOGGING.md](LOGGING.md) "Usage accounting log shapes"), opens the
database **read-only**, and needs an explicit window:

```bash
# after a deploy: a window that starts after BOTH hops run the new build;
# rerun at any time, it writes nothing
./routectl usage --opening-accuracy --since 2026-09-25
./routectl usage --opening-accuracy --since 2026-09-25 --until 2026-09-26
./routectl usage --opening-accuracy --today --db /path/to/usage.db
echo "exit status: $?"
```

With no window flag and no `--since` it refuses rather than guessing. It
cannot be combined with `--by` or `--detail`, and it leaves the default
`routectl usage` output unchanged.

**Universe.** Every Anthropic-ingress streaming row whose start falls in
the window, each counted in exactly one category; the report prints the
sum so the categories reconcile to the total:

- `legacy` -- no opening-diagnostics key at all (written before they
  existed);
- `unclassifiable` -- diagnostics present but unreadable, by a fixed kind
  (`oversized` past 16 KiB, `invalid_json`, `not_an_object`,
  `opening_present_missing`, `opening_present_not_bool`,
  `no_opening_contradicted`, `opening_source_missing`,
  `opening_source_unrecognized`);
- `no opening` -- `opening_present = false` and nothing else;
- `known` -- by `opening_source`.

Only the producer's own labels are ever printed: an unknown reason or
terminal label on a known row reads `<unrecognized>` and is counted as a
data defect, never echoed. Lane keys (`kind:provider/model@upstream`, from
the row's persisted `provider_kind`, `provider`, `model` and `upstream`
columns, so a repointed nickname stays a separate lane) are reduced to
printable ASCII and truncated.

**Anchored cohort and rate.** The cohort is exactly the rows whose
`opening_source` is `anchor`, including one whose `opening_present` marker
is missing or wrong (a non-pass, `opening_marker_inconsistent`). The source
is chosen before the terminal usage arrives, so no outcome removes a row.
A row passes only when its marker is consistent, the turn completed
(`outcome = ok`), its opening count is stated, its `terminal_source` is
input evidence (`explicit_final` or `vendor_opening`), its cache-inclusive
`terminal_input` is positive, and `|opening - terminal| * 100 <= 5 *
terminal`. Every other anchored row is a non-pass with one reason
(`outcome_not_ok`, `opening_unstated`, `opening_malformed`,
`terminal_missing`, `terminal_malformed`, `terminal_unsupported`,
`terminal_zero`, `outside_5pct`). The rate is `pass * 100 >= 95 *
anchored`, in integers (19 of 20 passes, 18 of 20 fails), over the cohort
alone; the ledger's cache-exclusive `input_tokens` column is never used.

**Verdict and exit status.** One `verdict:` line, followed by the
provenance notice:

| Verdict | Exit | Meaning |
|---|---|---|
| `PASS` | 0 | numerical pass, complete window, no data defect, every anchored terminal vendor-verified |
| `FAIL` | 1 | numerical rate below 95% |
| `INSUFFICIENT` | 2 | no anchored rows, or legacy rows in the window (choose a post-deploy window) |
| `NO_LEDGER` | 2 | no database, or one this binary cannot read yet |
| `INDETERMINATE` | 3 | numerical pass, but unclassifiable rows or data defects veto it |
| `BACKEND_PENDING` | 4 | numerical pass, but some anchored row's terminal was relayed by a compatible endpoint |
| error | 5 | no window given, or the database cannot be read |

**Provenance.** A terminal relayed by an Anthropic-compatible endpoint --
a routectl back hop included -- is only what that endpoint reported
(`terminal_vendor_verified = false`). The report counts every such
terminal, whatever the turn's outcome, globally, within the cohort and per
lane. It cannot establish how a back hop's backend measured its counts;
that needs a separate, operator-run check of both hops. Exit status 0 is
not an authorization to deploy.

Also printed: opening-to-terminal error buckets (0-5%, 5-10%, 10-20%,
>20%, and `n/a` where no comparison is possible) per opening source, the
same buckets for cold-start rows (anchor reason `cold`), and per lane the
row categories, anchored/pass counts, unverified reports, defect rows and
source, reason and `terminal_source` counts.


### Removed trim measurements

Earlier releases stored estimates of context trims that routectl never made.
Nothing uses them any more. This release clears them from each usage database
by itself: it empties the eleven `would_trim_*` columns of the `requests`
table. No other value changes, and no request row is removed.

- **It runs in the background, in small steps.** routectl starts a step only when
  no usage is waiting to be written; usage that arrives during a step is written
  after that step. With traffic that never pauses, it waits, and goes on at the
  next pause.
- **Each step briefly needs free disk space** for the rows it changes, in the
  database's directory. The space is normally given back right after the step.
- **You can stop routectl at any time.** Steps already done stay done. The next
  start reads the table from the beginning and clears what is left.
- **It happens once per database.** When it is done, the log has one INFO line,
  `speculative measurements cleared`. Its count covers only the rows cleared
  since routectl last started. Later starts skip it.
- **Other programs can delay it.** It waits while another process is writing to
  the database, or is reading it in a way that keeps SQLite from emptying its
  write-ahead log. If another process keeps writing to the database, it may not
  finish until that stops.
- **Reading usage can delay it too.** The dashboard and `routectl usage` read the
  same database, and a read in progress can hold a step back. The clear keeps
  trying and goes on between reads. If reads follow each other without a pause,
  for example from a script that queries usage in a loop, it can make little
  progress until they stop. Requests are still answered and usage is still
  recorded in the meantime.
- **If a step fails,** for example because the disk is full, that step changes
  nothing. The log has one WARN line, `speculative measurement clear stopped`,
  and the rest is cleared from the next start on. Usage is still recorded, as
  long as the disk has room for it.
- **It is not a secure erase.** The values are gone from every query, but their
  old bytes can stay inside the database file until SQLite reuses the space, and
  the file does not get smaller. Backups are not changed, including the
  `.pre-v<N>-<time>.bak` copies described below: they still hold the values.
- **If you go back to v0.10.0,** it opens the database and works as before, and
  it records new estimates. If the clear had already finished, those stay when
  you upgrade again, and nothing in this release shows them. If it had not, they
  are cleared too. A restored backup made before the clear is cleared as well.

### Restoring the usage database

When a new release changes the layout of the usage database, routectl
upgrades the file the first time the daemon starts. Before it changes
anything, it copies the database to a file next to it. The copy's name is
the database's file name, the schema version it had, and the time of the
copy in UTC. For the default `usage.db` it looks like this:

```text
usage.db.pre-v22-20261208T101500Z.bak
```

If `[usage] db_path` names another file, the copies carry that file's
name, for example `ledger.sqlite.pre-v22-20261208T101500Z.bak`.

routectl logs the copy's path in one INFO line, `copied usage db aside
before upgrading it`. The copy is as large as the database. A new database,
or one already at the current version, gets no copy.

Older copies are removed only after an upgrade has finished. routectl then
keeps two copies of each database: the one it just made and the newest one
before it. An attempt that fails, or is stopped, removes no finished copy, and
the next attempt always makes a new one, so failed attempts can leave several.
If routectl is stopped after the last step and before the removal, one copy too
many stays until the next upgrade.

**Stop every other routectl first.** The upgrade needs the database to itself.
While another process has it open, even idle, routectl waits up to 60 seconds,
which is longer than a routectl that is stopping can take. The other process
is not disturbed and keeps recording. If it still has the database open after
that, the upgrade does not run. During the upgrade no other process can read
or write the database.

**The first start takes longer.** routectl answers no request until the upgrade
has ended. The upgrade to schema 24 took up to about 80 seconds in our runs with
3 million requests (a 5.2 GB database) on a fast computer. Expect more on a slow
disk.

**It needs free disk space.** In the same runs the copy and the upgrade together
used about 1.3 times the size of the database. The upgrade starts only when 1.5
times that size, plus 17 MB, is free in the database's directory. If routectl
cannot find out how much is free, it goes on; a copy that does not fit still
stops the upgrade safely. SQLite also writes temporary files in the system's temporary
folder, which routectl does not check first.

When the upgrade does not run or does not finish, the proxy keeps serving
requests, and usage is not recorded until a later start succeeds. The database
stays as it was, or at the last step that finished. The daemon logs `usage db
open failed -- running degraded (records will be dropped)` once at ERROR, with
an error that names the cause and what to do. routectl tries once at each start.
What routectl learned about each model is in the same database: until the
database opens, routectl runs without it and cannot save what it learns.

| The error contains | What to do |
|---|---|
| `another process still had <path> open` | Stop the other routectl, then restart this one. |
| `no room to copy it aside in <directory>` | Free the amount the error names, then restart. |
| `no room to build it in <directory> or in the system's temporary folder` | Free space in both, then restart. The error names the amount for the directory. |
| `copying it aside in <directory> failed` or `usage db migration failed` | Fix the cause the error names, then restart. |

To make room, you can move older `.pre-v<N>-<time>.bak` copies to another disk.
Keep the newest one.

To go back to the release you upgraded from, restore its copy. The steps
use `usage.db`; if `[usage] db_path` names another file, use that file's
name instead. If `[usage] db_path` is a symbolic link, work in the
directory of the file it points to and use that file's name: the copies,
`-wal` and `-shm` are there, not beside the link.

1. Stop routectl.
2. In the database's directory, look for copies
   `usage.db.pre-v<N>-<time>.bak` whose `<N>` is no higher than the schema
   version the older release supports. The older release's error message
   names that version as `supported`. If there is no such copy, stop here:
   leave `usage.db`, `usage.db-wal` and `usage.db-shm` as they are. They
   hold your whole usage history. Run a release that supports the
   database's schema version (the error message names it as the version
   found), or restore a backup of your own.
3. Of those copies, take the one with the highest `<N>`. If two copies
   share that `<N>`, take the one with the later time. Pick by `<N>`, not
   by time alone: if the computer's clock was set back, an older copy can
   carry the later time. A copy with a lower `<N>` is fine: the older
   release upgrades it when it starts. The copy is named for the version
   the database had, so after an upgrade that skipped releases there may
   be no copy named for the older release's own version.
4. Replace `usage.db` with that copy.
5. Delete `usage.db-wal` and `usage.db-shm`. If you keep them, they can
   carry the newer layout back into the restored file.
6. Install and start the older release.

```bash
systemctl --user stop routectl        # or however the daemon runs
cd ~/.config/routectl
ls usage.db.pre-v*.bak                # pick the copy as in steps 2 and 3
mv usage.db.pre-v22-20261208T101500Z.bak usage.db
rm -f usage.db-wal usage.db-shm
# install and start the previous binary
```

Usage recorded after the upgrade, and what routectl learned about each model
since then, are not in the copy, so going back loses them. Starting the newer release again upgrades the restored file and copies it first.

An older release that finds a database newer than it supports refuses to
open it with `usage db schema version <found> is newer than supported
<supported>`; from this release on the message also lists these steps.

The first start of a release carrying the legacy capability cleanup runs a
one-time data migration: it deletes the legacy capability observations
(rows with no vocabulary version) that precede the newest replay boundary,
which the replayer already ignores, and logs the count once. Boundary
markers, rows at or after the newest boundary, and rows carrying a
vocabulary version are kept. It changes no schema: the schema version is
unchanged. The deleted rows can be recovered only from a backup taken before
the upgrade, so snapshot the database first if they matter.

## Diagnostics (`routectl doctor` and `routectl provider probe`)

`routectl doctor` and `routectl provider probe` are the two read-only
health surfaces. Config, credentials, and the usage DB are byte-identical
after a run, and both share one exit-code rule and one probe-classification
seam, so the two never disagree about a provider.

### Exit codes

Both commands map their findings to a process exit code the same way:

- **PASS or WARN -> exit 0.** A warning is advisory (something to look at,
  not a failure). A run whose findings are all PASS and WARN exits 0.
- **FAIL -> nonzero exit.** A single FAIL finding makes the whole run exit
  nonzero. The code is order-independent: it depends only on whether any
  finding failed, never on provider ordering.

To script a health check, read the exit code, not the rendered text or the
`--json` shape (below). Like the rest of the command line, this mapping is
not promised to stay the same before 1.0; the
[support policy](SUPPORT.md#what-is-not-promised-before-10) says what is.
`provider probe <name>` with an unconfigured name
is a separate usage error that also exits nonzero.

`provider probe` exits 1 without probing anything when the config file is
there but does not load: it cannot be read, is not valid TOML, has a wrong
type or an unknown or retired key, or has a `version` this build does not
read. This holds with a `<name>` too. The error goes to stderr, or into the
report with `--json`, and never shows the rejected value. With no config file
there are no providers to probe: the command prints `no providers configured`
and exits 0.

### `--json` is UNSTABLE pre-1.0

Both commands take `--json` for a machine-readable report, and both
payloads carry a top-level `schema_version`. The two version independently
off their own constants -- `SCHEMA_VERSION` in
`crates/routectl-cli/src/commands/doctor/mod.rs` for `doctor`, and the one
in `crates/routectl-cli/src/commands/probe/mod.rs` for `provider probe` --
so read the number off the payload you actually receive rather than
hardcoding one. The JSON shape is UNSTABLE before 1.0: fields may be added,
renamed, or restructured. An added field does not bump `schema_version`; a
removed or renamed field, or a changed meaning, does. Do not build a
durable integration on the exact JSON shape.

`provider probe --json`:

```json
{
  "schema_version": 1,
  "providers": [
    { "name": "anthropic", "outcome": "Reachable" },
    { "name": "compat", "outcome": { "AuthFailed": "not logged in" } }
  ]
}
```

When the config file does not load, `providers` is empty and the report also
carries `findings`, with one entry of the shape `doctor --json` uses. The
field is absent otherwise:

```json
{
  "schema_version": 1,
  "providers": [],
  "findings": [
    {
      "section": "version",
      "name": "config schema",
      "status": "Fail",
      "detail": "config could not be loaded: the config file could not be read",
      "remediation": "resolve the config error above, then re-run `routectl provider probe`"
    }
  ]
}
```

`doctor --json` carries the flat findings list plus the structured panels,
and beside them the running router's needs-attention list as `attention` and
its learned model restrictions as `model_access`.
This example is the output for a config with no providers, no stored login,
no usage data and no router running, with `schema_version` left out (read it
off the payload) and `findings` cut to one entry:

```json
{
  "findings": [
    {
      "section": "auth",
      "name": "oauth credentials",
      "status": "Warn",
      "detail": "no oauth providers are logged in",
      "remediation": "run `routectl login <provider>` to authenticate"
    }
  ],
  "panels": {
    "capability_matrix": {
      "availability": { "state": "unavailable", "code": "no_data" },
      "source": "ledger_replay",
      "columns": [
        "web_search",
        "computer_use",
        "structured_output",
        "prompt_caching",
        "thinking",
        "reasoning_replay",
        "forced_tool_choice"
      ],
      "lanes": [],
      "replay": null,
      "warm": null
    }
  },
  "attention": {
    "source": "unavailable",
    "reason": "not_running",
    "address": "http://127.0.0.1:8787/status/attention",
    "schema_version": null,
    "as_of": null,
    "data": null
  },
  "model_access": {
    "source": "unavailable",
    "reason": "not_running",
    "address": "http://127.0.0.1:8787/status/health",
    "schema_version": null,
    "as_of": null,
    "data": null
  }
}
```

`status` is one of `"Pass"`, `"Warn"`, `"Fail"`. `remediation` is a fix
string on every WARN and FAIL. On a PASS it is usually `null`, but an
informational PASS can carry one too (`leftover catalog files` does).
`capability_matrix` is always an object, never `null`. When it has nothing
to show, its `availability.state` is `unavailable` and `availability.code`
says why: `config_unavailable` when the config could not be loaded,
`no_data` when there is no usage data to read. Schema 33 removed
`panels.would_trim`, an estimate of a trim routectl never applied: the key is absent, not `null`, so a script that reads it must
stop expecting it. Schema 34 added the action `adjust` to the capability
matrix, for refused settings that read `route_away` before although the target
keeps its place. Schema 35 removed `panels.cache_markers` and the `cache`
section: the key is absent, not `null`.

#### The needs-attention block and the `attention` member

Alongside its own checks, `routectl doctor` sends one
`GET /status/attention` to the daemon at the config's `[server]` host and
port (a loopback literal or wildcard bind only; never through a proxy,
never following a redirect, 5 s timeout, the first listener token as
`x-api-key`). The human output prints a `[Needs attention]` block above the
check sections, and the `summary:` line stays last: a source line (address,
`as_of`, doctor coverage), the daemon's verdict and counts, then each item
with its subject, cause, raw token, and its fix or remediation on a line of
its own. See
[Needs-attention list on `/status/attention`](#needs-attention-list-on-statusattention)
for what the list contains.

Like every client that has the token, it sends it to whatever program listens
on that port. If something other than routectl may have been listening there,
replace the token. The same holds for the
[`[Model access]` read](#the-model-access-block-and-the-model_access-member) and
for `routectl capability purge`, which send the token the same way.

When no list can be read, the block is one line naming the reason and
saying the current-conditions list needs the running daemon. No reduced
list and no verdict are printed. The reasons are a closed set:
`not_running`, `timeout`, `no_loopback_address`, `config_unreadable` (the
config did not load, so no address is known), `auth_refused`, `busy`,
`not_served` and `unrecognized`. A daemon built before the list existed
answers 404 on that route, which reads `not_served`; restart the daemon on
the current build to see the list.

The list never changes the exit code: it stays the findings' alone, per the
exit-code rule above, so a `broken` daemon verdict with no FAIL finding
still exits 0.

In `--json`, `attention` is a top-level member beside `findings` and
`panels`; the report under them is unchanged and `schema_version` is the
report's. `source` is `daemon` or `unavailable`. With `daemon`, `reason` is
null and `address`, `schema_version` (the route's own, 1), `as_of` and
`data` are set, `data` being the daemon's `/status/attention` `data` as
received. With `unavailable`, `reason` is set, `address` is the URL dialed
(null when none was derived) and the rest are null.

#### The `[Model access]` block and the `model_access` member

Beside that read, and within the same 5 s, `routectl doctor` sends one
`GET /status/health` to the same daemon and lists the models it has learned
[one Codex account may not use](#a-model-one-codex-account-may-not-use-model_access):
the lane, the action, how long ago it was learned and when it expires. With
none learned nothing is printed. When the list cannot be read the block is
one line with the reason, from the same closed set. It never changes the exit
code.

In `--json`, `model_access` is a top-level member with the shape of
`attention`; it joined schema 33 without a version change. Its `data` is
`{"restrictions": [...]}`, each with `lane`, `action`, `age_ms` and
`expires_at_ms`, any of them null when the daemon did not send it. An answer
with a newer `schema_version` than this build knows is refused as
`unrecognized`; an older daemon lists none.

The needs-attention reader follows one rule for its out-of-process contract: it refuses
any `schema_version` but 1, tolerates kinds, tokens and fields it does not
know (an unknown kind still prints with its subject, cause and raw token),
and sanitizes every string it prints. An answer over 1 MiB or with more
than 512 items is refused whole as `unrecognized`, never truncated.

`attention.data` strings are untrusted text from whatever answers on the
configured port. The JSON on stdout is pure ASCII (every non-ASCII
character and DEL is written as a `\uXXXX` escape), but a decoded value is
not terminal-safe: `jq -r` or any other decoder can turn it back into
control characters or bidirectional overrides, so sanitize before printing
it to a terminal.

### `/status/query` is UNSTABLE pre-1.0

The running server's `/status/query` endpoint answers a grouped, windowed
aggregate over the local usage ledger. Like `--json` above, its payload
carries a `schema_version` (currently `10`) and its shape is UNSTABLE before
1.0 -- metric names may be added and the envelope may be restructured. The
`schema_version` bumps on any semantic change or removal; purely additive
changes (a new metric, a new grouping or window token) do not bump it.

It answers the `QUERY` method only; every other method on that path is a
405. The request body is a closed vocabulary -- an unknown key or token is
refused with HTTP 400 and the fixed code `invalid_query`, and a body the
server can read but a ledger it cannot is HTTP 200 with an unavailable
panel, never a 400.

```
QUERY /status/query
{"window": "week", "group_by": "model"}
```

`window` is one of `today`, `week`, `month`, `last24h`, `last7d`, `all`
(`last24h` and `last7d` are the trailing 24 hours and 7 days ending at the
request, the rest local calendar windows, as for `routectl usage`; a series
on a trailing window starts its buckets at the window's start); `group_by` is one of
`model`, `alias`, `provider`, `seat`, `client` (`seat` groups by the credential each
request was served with, by the same rule as `routectl usage --by seat`: the
recorded seat, `#<entry>`, `(client-provided)` or `(unattributed)`, never
read from the current config; `client` groups by the program that sent the
request, `claude_code`, `codex_cli` or `other`, by the same rule as `routectl usage
--by client`); optional `alias`, `provider` and `model` keys narrow
the result to one routing alias, served provider or model. `model` matches the
model label the `model` grouping shows: the served model, or the requested model
for a request that was never dispatched. An optional `bucket` key, `hour` or
`day`, also returns a time series at that granularity as `series`; without it
`series` is null. The server widens the buckets itself to keep a series within
1000 of them (`MAX_BUCKETS` in `crates/routectl-cli/src/commands/usage.rs`)
and reports the width it used as `series.bucket_ms`; each entry of
`series.buckets` carries its own `start_ms` and `metrics`. A blank filter
value, or any other key, is refused with the 400.

Each group carries its `label` and `metrics`. A `seat` group also carries
four identity fields, resolved from the served config the same way
`/status/accounts` resolves them: `account` (the recorded seat or
`#<entry>` account, the key `/status/accounts` lists it under), `provider_entry` (the `[providers]` entry
it is reported under), `login_label` (the `<label>` of an
`oauth://<provider>#<label>` login, null for an unlabeled one) and
`display_name` (the account as `/status/accounts` names it). A recorded
seat or entry the config no longer names keeps its `account` with null for
the other three, and the `(client-provided)` and
`(unattributed)` groups carry null for all four. `display_name` is also null where the name
would read like another group's. Show `label` where it is null. Read these fields; never split the label. Groups of the
other groupings carry no identity fields. Do not build a durable
integration on the response shape before 1.0.

An `alias` group also carries how its sent requests spread over the chain its
label resolves to. The label is the model name the client sent, so the chain
is the one the router would pick for that name today (an exact `[aliases]`
key, the longest matching glob, a model nickname, then `default`), read from
the config the request was priced against. `steps` lists each top-level entry
of that chain in order as `{step, kind, requests}`: `kind` is `model` for a
model nickname and `alias` for an entry naming another alias, whose
`requests` count every model that alias expands to. A model the chain names
twice counts at its first position. `off_chain` counts requests served by a
model the chain does not name (the config changed since, for example), and
`not_dispatched` the ones with no provider recorded. None of the three counts
a request that was not sent to a provider, even when it names the model it was
held back for: the group's `not_sent_total` counts those, so `steps`,
`off_chain`, `not_dispatched` and `not_sent_total` always sum to the group's
`requests`. Before schema 9 the first three counted those requests too and
summed to `requests` on their own. A label that resolves
to no chain carries `steps: []`. All three count the requested `window` only.
Groups of the other groupings carry none of these fields.

Beside `groups`, `totals` and `series`, the payload carries `earliest_ms`:
the start time (epoch ms) of the oldest inference request in the whole
ledger (token-count requests are excluded, as from every other figure),
whatever the requested `window` and filters, or null when the ledger holds
no inference request. A window with no requests over a ledger that has some
therefore answers zero totals with `earliest_ms` set, which tells it apart
from a ledger that has never recorded anything.

The server runs one query read at a time. A query that arrives while another
is still reading answers at once with an unavailable panel carrying `db_busy`;
retry it once the first answers. The read has 10 s; a read that runs longer
answers `query_timeout`. The budget starts when the body
has been read, so time spent waiting for a worker counts against it, and a
read whose budget ran out before it started answers `query_timeout` without
touching the ledger. A client that disconnects mid-read stops its read, so the
next query does not wait out the abandoned one. The other `/status` panels do
not share this limit and keep answering while a query reads.

Every metric set (groups, totals, and each series bucket) carries two cost
fields side by side, each with its own status. Both are estimates at API
prices, both follow the credential recorded with each request, and neither is
ever folded into the other. Both are `null` rather than `0` when nothing
contributed.

`cost_usd` is the estimate for requests served with a configured credential:
an API key, a cloud identity, or a subscription token pasted into the config,
which is recorded like a key. It is not real spending and does not say who
paid. It never includes usage of a managed login, of the client's own
credential, or of an unknown source. On every metric set it equals
`credential_sources.configured_credential.estimated_cost_usd` (below), and is
`null` when that entry is absent. Before schema 7 it followed the provider's
current config instead, so changing a provider's credential moved its past
usage in or out. Usage that older versions recorded without a credential
source, past subscription use included, reads as `unknown`: it is not in this
field, and it stays in the sum of `credential_sources`. Changing a provider's
credential, or renaming or removing the provider, moves no past request in or
out of `cost_usd`. Its amount can still change with the prices, or when the
name comes to mean another endpoint of the same kind: see the limits under
[Model prices](#model-prices-modelsxpricing).

`cost_status` describes `cost_usd` alone, over the requests that have a
credential source:

- `priced`: every request used a configured credential and had a price for
  everything it used.
- `subscription`: every request used a managed login. `cost_usd` is `null`.
- `partial`: the set mixes requests that belong in `cost_usd` with others,
  mixes managed-login requests with client-provided or unknown ones, or has
  some with no price or a price for only part of their usage. `cost_usd` leaves
  those out, and can be `null`.
- `unpriced`: nothing is in `cost_usd`, and no request used a managed login.
  This does not mean that there is no estimate: a set of client-provided
  requests alone reads `unpriced` and has its estimate in
  `credential_sources`.

`equivalent_cost_usd` is the same estimate for the set's subscription
requests, the ones served with a managed login. `equivalent_status` is one of three tokens. `none` means the set holds no
subscription requests. `complete` means every subscription request was
valued at a price for every dimension it used, so `equivalent_cost_usd` is
the whole value. `partial` means at least one subscription request used a
dimension with no price (it is named in `missing_price_dimensions`), so
`equivalent_cost_usd` is the value of the requests and dimensions that had
one, and is `null` when none did. A present `equivalent_cost_usd` is
therefore not by itself complete: read `equivalent_status`. A request whose
only unpriced usage is cache writes with no recorded lifetime adds the value
of the rest of its usage and makes the set `partial`. Only subscription
requests can make the set `partial`: a missing price on any other request
(for example a passthrough step under the same alias) is listed in
`missing_prices` but leaves `equivalent_status` as it was. Totals are
`partial` when any group is.

Every metric set also carries `credential_sources`, an object that splits its
requests and its estimated dollars by the credential each request was served
with, as recorded with the request and never read from the current config:

- `managed_login`: a login routectl manages.
- `configured_credential`: a credential from the provider's config, such as an
  API key, a cloud identity or a pasted subscription token.
- `client_provided`: the client's own credential, forwarded.
- `unknown`: the request does not record enough to tell, as for requests
  recorded by older versions.

Each entry is `{requests, estimated_cost_usd}`. The source says which
credential was used, not who paid. The amounts of a set add up to every dollar
priced for it, each counted once, so their sum is the set's whole estimate.
Never add `cost_usd` or `equivalent_cost_usd` to it: those repeat two of its
amounts. `estimated_cost_usd` is `null`, never `0`, when nothing of that source
was priced or the sum is too large to represent; a price of zero is `0`. It
leaves out usage with no price, which `missing_prices` names. An entry is
present only when the set has a request of that source, and the object is `{}`
when it has none. Accept keys not listed here: a later version may add one. The
entries' `requests` can sum to less than the set's `requests`, because a
request recorded with no provider or no attempt, and with no usage, has no
source. That does not mean it was never sent: a request dropped in flight can
be recorded that way.

The groups and `totals` are priced over the whole window, and are the same
whether or not a `bucket` series was requested. Each series bucket is priced
and derived over its own requests alone. The counts of the buckets (requests,
tokens, errors) sum to `totals`, but their costs need not. A cache write with
no recorded lifetime is never priced, so the window holds only the priced
part of its requests' cost and reads `partial`, while a bucket that holds
none of that write prices the same requests' share in full.

Every metric set also carries `cache_write_tokens`, the cache-write tokens
of every lifetime summed over both ledger eras, and `cache_write_present`,
the count of requests that reported a cache-write value (an observed zero
counts, a request reporting nothing does not). `cache_write_5m` and
`cache_write_1h` sum only rows written before usage schema 21; newer rows
leave those columns empty, so read `cache_write_tokens` for the write
volume. The `/status/usage` panel (schema 9) carries the same two fields,
with the same meaning, on its `totals` and on every group, and the
dashboard's cache-write figures read `cache_write_tokens`.

Every request of a metric set is in exactly one of five counts: `ok`,
`errors`, `client_disconnect_total`, `cancelled_total` and `not_sent_total`,
which sum to `requests`. `errors` counts the requests that failed after
routectl sent them to a provider or tried to. `not_sent_total` counts the
ones it held back, refused or could not prepare (the ledger's `gate_blocked`
outcome). Before schema 8 those were in `errors` and `errors_by_class`. The
`/status/usage` panel has the same counts since schema 9. `not_sent_total` is
not the `not_dispatched` of an `alias` group: that one counts the other requests
with no provider recorded, such as one whose client left before a provider was
picked. No request is in both.

Every metric set also carries `errors_by_class`, an object mapping each
failure class to its count of error requests. Its counts sum exactly to
that set's `errors`, under the same `alias` / `provider` / `model` narrowing and in
each series bucket. An error request with no recorded class counts under
`unclassified`, and a class token this build does not know keeps its own
key. A set with no errors carries `{}`. The class is a measure, never a
`group_by` token. The `/status/usage` panel's `errors_by_class` uses the
same class vocabulary. It counts inference requests only: token-count
rows are left out, as they are from the rest of the metric set.

The timing, throughput, context and cache-hit figures of every metric set
mean what their names say. `ttft_avg_ms` and `ttft_max_ms` are the mean and
the largest time to first token over streamed successes; `latency_avg_ms` and
`latency_max_ms` the mean and the largest end-to-end latency over every
request sent to a provider, failures included. The percentiles are
`ttft_p50_ms`, `ttft_p90_ms` and `ttft_p99_ms` over the same streamed
successes, and `latency_p50_ms`, `latency_p90_ms` and `latency_p99_ms` over
the same sent requests: nearest-rank, in whole milliseconds. Each figure is
null when the set has no such request. Before schema 10 the latency figures
counted the requests in `not_sent_total` too. At schema 3 `ttft_p50_ms` and
`latency_p50_ms` held a mean; since schema 6 they are true medians.
`throughput_tok_s` is the output
tokens of streamed successes divided by their summed generation time (the
latency after the first token), so a long slow stream weighs as much as its
tokens. `ctx_avg` and `ctx_peak` are the mean and the largest per-request
prompt: fresh input plus cache read plus cache write, over requests that
reported any of the three. `cache_hit_pct` is the share of prompt tokens
served from cache, weighted by tokens, the same rule as the `routectl usage`
hit rate. It is decided per request: a request that reported a cache read
counts with its whole prompt (fresh input plus cache read plus cache write),
a reported zero included, and a request that reported none is left out of
both sides. It is null when no request reported one, or when those that did
have no prompt tokens. Before schema 7 it was decided per group of requests
that share a model, provider, upstream, alias, provider kind and seat, and
one report brought in the prompt of the whole group. Each set
also counts `cache_read_present` and `server_tool_present` (requests that
reported a cache read or a server-tool map, a reported zero included) and
`client_disconnect_pre_dispatch` (client hangups before a model was served).

Every metric set also carries `missing_price_dimensions`, a sorted list of
the dimensions its requests used that had no price, whichever credential
served them: the reason an estimate is absent or leaves usage out. It is
`[]` when every used dimension was priced. The names are the ones
`routectl doctor` uses: `input`, `output`, `cache read` and
`cache write <duration>` (for example `cache write 30m`). Reasoning tokens
billed at the output rate count as `output`. Three other reasons have their
own names: when no price source covers a model at all, every dimension its
requests used is listed; cache writes with no recorded lifetime, or a
lifetime split above its total, read `cache write (unknown lifetime)`; and
reasoning tokens on a request whose provider kind is unknown read
`reasoning`. A request with no recorded provider adds nothing. Totals and
series buckets carry the union of their requests' names. Naming a missing
dimension never adds any API-equivalent amount to `cost_usd`.

`missing_prices` lists the same reasons per model: one
`{model, dimension, config_key}` entry for each distinct served model and
missing dimension, sorted by model then dimension, so its distinct
`dimension` values are exactly `missing_price_dimensions`. `model` is the
served model's nickname, whatever the grouping. `config_key` is the
`config.toml` key that would price the dimension, read from the config that
priced the request, for example
`models.sonnet.pricing.cache_write_per_mtok.30m` or
`models.sonnet.pricing.output_per_mtok`. It is null where no key can: for
`cache write (unknown lifetime)` and `reasoning`, which no rate fixes, for a
model the config no longer names under `[models]`, and for a nickname that
cannot be written as a plain dotted key. `cache_write_unknown_tokens` sums
the cache-write tokens recorded with no lifetime, the writes behind
`cache write (unknown lifetime)`; a request whose lifetime split sums above
its total adds nothing to it.

### `provider probe [<name>]` -- reachability, free-only

`routectl provider probe` reports one reachability outcome per configured
provider (or just `<name>` when given). It is FREE-ONLY by construction:
it never makes a billed upstream call and never mutates a credential.

- **No free endpoint -> WARN, never a silent charge.** A provider kind
  with no cheap reachability check reports WARN with the detail
  `no free reachability probe available` and the remediation
  `this provider kind has no cheap probe; verify it with a real request`.
  routectl does not spend money to turn a WARN into a PASS. This is a
  warning (exit 0), not a failure.
- **Forwarded providers are SKIPPED.** A `credential = "forwarded"`
  provider (see
  [Forwarded credential](#forwarded-credential))
  short-circuits before any build or upstream call and renders an
  informational PASS line -- there is no routectl-managed credential to
  probe.
- **OAuth is probed read-only, one account per entry.** An `oauth://`
  provider is checked against the stored login its own reference names:
  the account labeled `<label>` for `oauth://<provider>#<label>`, the
  default account for a bare `oauth://<provider>`. Another stored login
  of the same provider does not count, so each entry of a pool is checked
  on its own account. A stored login that is usable reports `reachable`.
  A missing one reports FAIL `not logged in`, and one whose access token
  has expired with no refresh token stored reports FAIL `token expired`.
  Both name the login command for that entry, with `--label <label>` for
  a labeled account and `--config <path>` when the file was chosen with
  `--config` or `ROUTECTL_CONFIG`, for example
  `` run `routectl login anthropic --label work` to re-authenticate this
  provider ``. When the label holds a control or invisible character, no
  command is printed and the fix line reads `this seat's label holds a character that cannot be shown, so its login command cannot be printed; in the provider entry's oauth:// reference, delete the label and type it again using only ASCII letters, digits, hyphens and underscores, then log in with that label`. When only the config
  file's path holds one, it reads `the config file's path holds a character that cannot be shown, so this seat's login command cannot be printed; run the login against that same config file`.
  When neither holds one but the command would hold a backtick, it names
  no cause and reads `this seat's login command cannot be printed exactly, so none is shown`.
  When the credential store cannot be opened (no config folder, or a
  credentials file that is unreadable, corrupt or readable by other
  users), each `oauth://` entry whose provider this build knows reports FAIL
  `oauth credential store unavailable` with the fix
  ``run `routectl doctor` to see why the credential store cannot be
  opened``; doctor's auth section names the cause. An entry whose
  `oauth://` provider this build does not know reports FAIL
  `oauth provider is not recognized by this build`, with the same
  correction `routectl doctor` prints.
  The probe reads the credential store without network access and never
  refreshes a token, so the store is byte-identical afterward.
- **Static-credential and bedrock providers** (`env://` / `file://`,
  bedrock) build the provider and call its free reachability
  check.
- **Unreachable -> FAIL.** A provider that cannot be reached (network
  failure, a credential store that will not open, or a probe that overruns
  the shared deadline) reports FAIL with a remediation.

The probe is a one-shot process: it reports static reachability, not live
runtime state. The per-seat circuit-breaker readout an operator watches
during traffic is NOT part of `provider probe` -- that state belongs to a
running `serve` instance, not a one-shot command.

Outcome-to-status summary:

| Outcome | Status | Exit |
|---|---|---|
| reachable | PASS | 0 |
| skipped (forwarded) | PASS | 0 |
| no free endpoint / cannot verify | WARN | 0 |
| auth failed (not logged in / expired) | FAIL | nonzero |
| unreachable (network / store / deadline) | FAIL | nonzero |

A config file that does not load exits 1 before any provider is probed; see
[Exit codes](#exit-codes).

### `routectl doctor` -- the health battery

`routectl doctor` runs a fixed ordered battery of read-only sections and
prints a finding list plus a summary line (`summary: PASS n  WARN n  FAIL
n`). It loads config through the never-migrating loader and reads the raw
bytes for a schema-version preflight that never stamps the file.

`doctor` NEVER auto-fixes anything. Every WARN or FAIL finding carries a
remediation that NAMES the fix (`` run `routectl login anthropic` ``,
`` run `routectl init` ``, ...) for the operator to run -- the command
diagnoses, it does not mutate.

The battery sections, in render order:

| Section | Checks |
|---|---|
| Provider activation (`inventory`) | Whether each known provider's credential is present and usable; an unusable provider that an alias reaches, directly or through a pool, is a WARN. |
| Config schema version (`version`) | The config's schema version against the binary; a too-old or versionless config FAILs with a move-aside-and-`routectl init` remediation, a too-new one FAILs with an upgrade remediation, a present-but-broken config FAILs rather than reporting all-PASS. |
| Config validation (`config`) | The static validator suite (the same one `config check` runs) plus a read-only secret-presence scan. Every message names the ref SCHEME, never the secret value, path, or env var name. When the config folder still holds any of `catalog_overlay.json`, `catalog_overlay.json.lock`, `catalog_state.json` or `catalog_import_state.json`, one PASS `leftover catalog files` row names the ones present: routectl no longer reads them, prices come from `routectl prices refresh` and `[models.X.pricing]`, and the files can be removed. The row is informational and never moves the exit code. |
| OAuth credentials (`auth`) | Stored OAuth seats and their expiry; no seats logged in is a WARN, an expired seat is a WARN, a credential store that will not open is a FAIL. On the daemon's `/status/doctor` only, each dispatch seat whose credential account the upstream rejected (and the router parked) is one WARN `parked seat <state_key>` naming the reason (`credential-expired` / `credential-invalid`) and when the park lapses. A park covers the whole account (an OAuth seat, or one `[providers]` entry for any other credential), so N models on one parked account are N rows; the CLI cannot see daemon state and reports no parks. A park lifts on a success through any model on the account, after its hour lapses, or on a reload that may have changed its credential: a credentials reload lifts each OAuth seat whose stored record changed (routectl's own token refresh writes the rotated record and then updates its in-memory copy to match, so the reload that write triggers sees no change for that seat), and an accepted config reload lifts the non-OAuth account of each `[providers]` entry it added, removed or changed, and no OAuth seat (an unchanged entry keeps its park, so a secret rotated behind an unchanged `env://` or `file://` ref waits for the re-test). Also on `/status/doctor` only, each dispatch seat whose credential the daemon holds as unusable is one WARN `unusable seat <state_key>`: its detail names the reason (`credential_unusable`), the cause (`not_logged_in`, `unreadable`, `expired` or `revoked`) and the UTC time the seat was first marked, and its remediation is the fix, for a seat whose failed token refresh is why it is unusable the advice of its `account_refresh_failing` item, else: `routectl login <provider> --label <label>` for a labeled OAuth seat, `routectl login <provider>` for an unlabeled one, and for an `env://` or `file://` credential the provider entry and scheme to correct before a restart (`env://`) or a config reload (`file://`), never the variable name, path or value. A label with any character outside `A-Z a-z 0-9 _ . -` is single-quoted so the command pastes into a shell as one word; a label holding a control or invisible character gets no command, only `this seat's label holds a character that cannot be shown, so its login command cannot be printed; in the provider entry's oauth:// reference, delete the label and type it again using only ASCII letters, digits, hyphens and underscores, then log in with that label`; a label that prints but holds a backtick gets `this seat's login command cannot be printed exactly, so none is shown`, which names no cause; and an `oauth://` ref whose provider `routectl login` does not accept gets a correction naming the entry and the setting that holds it instead of a login command. Like a park, the mark covers the whole account, so N models on one unusable account are N rows. The mark lives only in the running daemon's memory, so the CLI `routectl doctor` cannot see it and reports no unusable seats. |
| OAuth seat pools (`pools`) | One row per `[pools.<name>]` block naming its members and the seat each one's ref names, its `seat_selection`, whether it accepts new logins, and any member the credential store holds no seat for; then one purely informational PASS row per `oauth://` reference on a provider entry NO pool claims (a bare ref pins the default seat, a `#label` ref that one seat; neither carries a strategy). A pool missing a member's stored credential is a WARN naming the member, and a pool no member of which has one is a FAIL -- requests to every model naming it are refused locally with `credential_unusable` until a member has a credential. When the credential store will not open, presence reads as unknown and the section claims neither (the `auth` section owns that FAIL). LIMIT: this section builds no router, so it reports CONFIG-and-STORE presence -- a member whose credential is stored but which the daemon could not use is visible only to a surface that has a built router: the daemon's `/status/doctor` names each such seat in the `auth` section as `unusable seat <state_key>`. |
| OAuth seats (`seats`) | Stored OAuth seats no provider entry's `oauth://` ref reaches surface as a WARN naming the seat. Matching is by full seat identity: every ref names exactly one seat, so a bare `oauth://<provider>` ref vouches for the DEFAULT seat alone and a labeled seat is reached only by a ref naming it -- in a pooled configuration, that pool member's own pinned ref. Read-only -- a stored credential is NEVER auto-deleted or refreshed, and the finding names only the seat key, never token material or a storage path. The fix references the seat from a provider `credential` or runs the exact `routectl logout` command for it; a seat whose label holds a control or invisible character gets no command, only `no provider entry uses this seat, so it is safe to leave; its label holds a character that cannot be shown, so its logout command cannot be printed`, and an expired one gets the matching login sentence in the `auth` section instead of the one that points at a provider entry. When the config does not load, no seat is known to be unused: this section reports nothing, and an expired seat whose label holds such a character reads `this seat's label holds a character that cannot be shown, so its login command cannot be printed; once the config loads, routectl doctor says what to do for this seat` in the `auth` section. |
| Managed secrets (`secrets`) | Managed secret files not referenced by any provider surface as a WARN. The scan is a read-only directory diff; a stored secret is NEVER auto-deleted. |
| Provider reachability (`probe`) | One finding per provider through the SAME probe seam `provider probe` uses, so the two surfaces never diverge on status, detail, or remediation. |
| Capability (`capability`) | The learned-capability findings NOT absorbed by the capability matrix panel below: a WARN when the config layer could not be parsed (so the panel is honestly degraded rather than silently empty), and, for a config that loads with `[capability] enabled = false`, one WARN `learning` reading "Learning is off. Stored entries are not used or updated. Eligible requests can still be repaired after rejection, within the per-request limit." (the daemon's `/status/doctor` panel, and so the dashboard doctor tab, carries the same row for the config it accepted). Never emits a FAIL, so it can never flip the exit code. |
| Cost pricing (`pricing`) | One `price tables` row with the date of each price table read (`none` for an absent one), said once since every model reads the same tables; then one row per configured model listing its known prices, resolved as in [Model prices](#model-prices-modelsxpricing) and as `routectl usage` prices, in the shape `in $5.00, out $25.00, cache read $0.50, write 5m $6.25 / 1h $10.00` (a cache write for each other lifetime a source prices joins the `write` list in duration order, `write 5m $3.75 / 30m $4.50 / 1h $6.00`). A price from a price table (`refreshed`, `shipped` or `derived`) is the usual case and names no source; prices the model's own `[models.X.pricing]` sets are named after them (`output from [models.X.pricing]`, or `prices from [models.X.pricing]` when it sets every known one). A dimension no source prices is named with where to set it, `no price for cache read, cache write 5m - set in [models.X.pricing]`: usage reports no cost for traffic that uses it. A known zero reads `$0.00`, never left out. A model no source prices reads that clause alone, `no price for input, output, cache read, cache write 5m, cache write 1h - set in [models.X.pricing]`. A model on a pool is priced through the pool's first member, as usage bills it. When a `[models.X.pricing]` block sets the 5m or 1h write under both `cache_write_5m_per_mtok` / `cache_write_1h_per_mtok` and a `cache_write_per_mtok` key, at different values, the row notes that the legacy key's value is used; the row stays PASS. A managed subscription (`oauth://`) row is billed by seat, so it reads `subscription; API prices in $8.00, out $40.00, cache read $0.20, write 5m $10.00 / 1h $16.00`: those prices are the basis of the API-equivalent value, and the row adds which dimensions that value lacks when it lacks any. Two subscription models on one upstream with the same effective prices read the same sentence. The CLI reads `prices.json` once per run and `/status/doctor` uses the running daemon's. Nothing from a price table but its prices and date is shown. Never FAILs, so it can never move the exit code. |
| Model knobs (`knobs`) | One row per configured model naming the `max_tokens` fill its egress sends when the caller omits one and WHERE it comes from, in the `model-config` and `learned` vocabulary `config show --effective` and the status config panel use: `model-config` when `[models.X] max_output_tokens` is set, `learned` when the resident ceiling learned from an upstream refusal on one of its lanes lowers that value (or the egress baseline), else the Anthropic-shape egress baseline. A learned value is shown only when capability learning is enabled, the lane's kind is one field repair admits, and no `force_supported` override masks `max_tokens` for the model. A `default` fill reads `sends 64000 when the client sets no limit; set max_output_tokens on a model whose ceiling is lower`, the same words for every model on that baseline. An egress that forwards caller omission untouched has no fill: with `max_output_tokens` unset the row reads `no default limit`; with it set the row names the value as `model-config` and says it sizes the window-gate reserve (on `bedrock`, also the limit Converse sends under legacy `enabled` thinking), not a fill. The learned value is the resident ceiling; the pre-flight's per-request gates (writer health, verdict quorum) are not reflected, so a given request may still go unclamped. A `model-config` or `learned` row names the model's `(kind, upstream)`. Never FAILs, so it can never move the exit code. |
| Resolved tuning (`tuning`) | One PASS row per `[providers.X]` entry (pool members included), named `provider <id>`, then one per `[models.X]` entry that sets its own `stream_first_byte_timeout_ms`, named `model <nickname>` (one row per seat, named `model <nickname>#<member>`, for a model on a pool). The detail lists only the cells among `circuit_failures`, `circuit_cooldown_ms`, `rpm_limit`, `request_timeout_ms` and `stream_first_byte_timeout_ms` that the target's own `model`, `provider` or `pool` tier sets, as `key=value (source)` (`relay: circuit_cooldown_ms=30000 (provider)`); a breaker turned off renders `off`, an unlimited RPM `none`. A target that sets none reads `no tuning of its own`. A `[retry]` global or a shipped default applies to every target alike and is not listed; `config show --effective` prints every cell with its tier. Read from the config alone. Never WARNs or FAILs, so it can never move the exit code. |

One structured panel renders after the sections:

- **`panels.capability_matrix`** -- the learned-capability truth matrix:
  learned lanes by capability keys, one resolved display cell each. A lane
  is `<provider>#<upstream>` -- the `[providers]` entry that egresses and
  the upstream model id -- printed exactly as `routectl capability purge`
  accepts it; each row also names its provider kind and the model nicknames
  that map to it (two nicknames on one upstream of one provider entry share
  a lane, and a pooled model has one lane per member entry). A learned lane
  the loaded config no longer maps is marked `(unrouted)`. Every cell merges
  the signal layers -- an operator `header_extras` `anthropic-beta`
  wire pin, whether the lane can carry the flag at all, operator overrides,
  the learned ledger-replay registry, and the shipped beta seed -- through
  the same precedence resolution dispatch uses, so the panel cannot drift
  from dispatch; each cell carries its shown layer
  (`pin` / `representability` / `override` / `learned` / `seed`)
  and evidence source, `overrode_layer` (the next layer below the deciding
  one that had an opinion, or null), the routing action dispatch takes
  (`drop` / `route_away` / `adjust` / `strip` / `withhold` / `reprobe` /
  `allow` / `none`), the learned
  entry's first-seen / last-seen / expiry times, its
  age, a staleness flag, and `value`: the value the learned verdict applies
  (`shape:<v>` / `ceiling:<n>`), null when no learned entry backs the cell or
  its verdict writes none (a drop, a catalog key). When `value` is a ceiling,
  `ceiling` carries its token count and `ceiling_usable` whether that count
  passes the 4096-token floor every learned ceiling must reach, independent
  of `action` (a usable ceiling with learning off still reads `true`, with
  action `none`). A value below the floor is ignored by the clamp and cannot
  exempt a request from a learned demotion that otherwise applies; both
  fields are null for any other cell. For a refused request setting, `action`
  says what normally happens to a request that carries it: `adjust` when
  routectl removes or changes the setting and the target keeps its place, and
  `route_away` when the repair will not be made before sending, so the target
  is tried after the others ([which refusals change the
  order](#which-learned-refusals-change-the-order-of-a-chain)). `none` on a
  refused setting means that it is sent as asked and the target keeps its
  place: learning is off, or the setting is one that never changes the order
  and routectl does not repair it there (the provider entry forwards the
  client's own credential, or this version knows no repair for the stored
  key). A single request can still go another way: its limit is already
  within the learned one, the replacement value is refused there too, it also
  carries something the target refused and the request depends on, or it is
  the one that tests the setting again. A learned output ceiling is `adjust`
  only while it is usable; with `route_away` a request whose explicit limit is
  at or below a usable ceiling still keeps the target, while an unusable one
  exempts no request. `routectl doctor` without a running daemon says what a
  daemon started on this usage database would do: it takes each stored refusal
  as confirmed and database writes as working. `/status/doctor` and the other
  daemon routes read the daemon's own state. A cell whose shown layer
  is `learned` also carries `evidence`, how strong the learned evidence is:
  `pending` (one unconfirmed suspicion), `advisory` (a corroborated live
  suspicion, which routing ignores until a probe settles it),
  `authoritative` (an explicit rejection, a probe-confirmed negative, or one
  lapsed into a re-probe) or `verified` (a confirmed positive); it is null
  when the shown signal is not learned or the nicknames show different
  signals (verdict `mixed`). Nicknames that show the same signal but take
  different actions keep the evidence they agree on. Each `nickname_actions`
  entry carries its own `evidence` the same way. `evidence` grades the fact;
  `action` still says what routing does with it. The text grid leads a
  learned cell with the word for its evidence instead of the verdict token:
  `suspected (1 observation)` and `possibly ignored`, each followed by
  ` routing unaffected` (with learning off and a seed withhold below, by
  ` not in use` instead, as described below), and `refused` and `verified`, each followed by
  `->action` (for example `possibly ignored[live] routing unaffected`,
  `refused[live]->route_away`, `verified[live]->allow`). A suspicion never
  takes an action: when the shipped seed below it still decides a beta
  flag, the seed is named after it as a separate fact
  (`suspected (1 observation)[live] routing unaffected; withheld by default[seed]->withhold`).
  With learning off a learned cell takes no action either, so a seed
  withhold below any learned word is named the same way, the learned word
  followed by ` not in use`
  (`refused[live] not in use; withheld by default[seed]->withhold`).
  The shipped seed's withhold reads
  `withheld by default[seed]->withhold`, since no provider refused the
  flag; its JSON verdict stays `broken`. A learned output ceiling with
  routing authority reads as the limit it names, in grouped digits:
  `limit 8,192 tokens[live]`, or `unusable limit[live]` for a value below
  the floor. A note follows for two actions: with `adjust`
  ` higher limits are normally lowered to 8,192`, and with `route_away`
  ` may use fallback above 8,192` for a usable ceiling or
  ` may use fallback when a limit is sent` for an unusable one. A lapsed
  ceiling keeps the target and re-probes, so it reads
  `limit 8,192 tokens[live]->reprobe` with no note, and with learning off
  no note shows. A pending or advisory ceiling keeps its suspicion
  words, with no limit.
  The grid has two header rows: each column's plain-language name (for
  example `Output limit`, `Web search`), then its technical key, the form
  `[capability.overrides]` takes. Override, pin, representability and
  cleared-seed cells keep their verdict tokens. A mixed cell reads
  `mixed(<nickname>=<action>,...)`, each entry adding `[<word>]` when the
  verdicts differ, the word chosen as for a single cell without its source
  tag (`mixed(first=none[suspected (1 observation) routing unaffected],second=allow[forced_supported])`);
  a learned output ceiling's entry reads its limit, never `refused`, with
  the note of that nickname's action
  (`first=adjust[limit 8,192 tokens higher limits are normally lowered to 8,192]`).
  The grid ends each
  cell a learned entry backs in ` value=<token>` (`value=-` when there is
  none) and a stale verified cell in `(stale)`; its age and times are in the
  JSON (`--json`) and the dashboard only. A pinned beta flag reads `forced_supported`
  from layer `pin` with action `allow` whatever the learned layer holds; a
  client beta flag on a Converse lane whose model refuses the beta field
  reads `unrepresentable` from layer `representability` with action
  `withhold`. The ledger source
  reports a first-class tri-state (available / an honest empty / unavailable
  with a path-free class code, including `open_failed` / `query_failed`
  when the slice after the replay boundary could not be read) so "could not
  read" is never collapsed into "nothing learned"; whenever the replay ran,
  `replay` reports the rows read, replayed, and skipped by reason
  (`skipped_vocab`, `skipped_owner`, `skipped_revision`, `skipped_lane`,
  `skipped_unknown`, `skipped_namespace`; `skipped_revision` is always 0, since no verdict is
  dropped for its catalog or overlay revision). On a `bedrock` lane every
  flag the shipped beta seed withholds appears as a `beta:<flag>` column
  even with no learned row: the
  cell reads `broken` from layer `seed` with action `withhold` (the seed acts
  even with `[capability] enabled = false`), or `cleared` with action
  `allow` once a successful re-probe or `routectl capability purge` lifted
  it for that lane. A learned verdict on the flag outranks the seed, and a
  learned `beta:` negative shows action `withhold` rather than `strip` or
  `route_away`.

  The running daemon's `/status/health` (schema 10) lists the same resident
  learned entries under `learned_negatives`, one row per entry (a
  `verified` positive included), each resolved the same way against the
  served config. Beside `state_key`, `capability_key`, `verdict`,
  `signal_tier`, `observations`, `phase`, `source` and `last_seen_ms`, a
  row carries `action`, `layer` and `overrode_layer` in the matrix's own
  vocabulary (`mixed` action and null layer when the lane's nicknames
  disagree), `age_ms` (time since the entry was FIRST seen; the matrix's
  `age_ms` counts from the last sighting), and `expires_at_ms`: when the
  negative lapses into a re-verification under the runtime rule, its decay
  deadline or, for a negative only the free token-count re-check can
  clear, that deadline plus a 48-hour backstop; null for a `verified`
  positive; `value`, the same token the matrix cell carries; and
  `ceiling` / `ceiling_usable`, as on the matrix cell. The matrix's `expires_at_ms` stays the raw decay deadline.
  Each `/status/health` target row also carries `account`, the credential
  account its park and unusable mark cover (`<provider>[#<label>]` for an
  `oauth://` seat, `#<entry>` for any other own credential, null for a
  forwarded one), `login_label`, the `<label>` of an
  `oauth://<provider>#<label>` credential (null for an unlabeled seat, any
  other credential and a forwarded one; `seat_label` is the pool member's
  provider entry, not the login), and `eligibility`: `reason` is why a request cannot
  dispatch to the target right now (`credential_unusable`, `account_parked`,
  `breaker_open` or `rate_limited`, read from the same side-effect-free
  snapshot placement reads; null when it can), `cause` the unusable cause
  (`not_logged_in`, `unreadable`, `expired` or `revoked`), `since_ms` when
  the reason began (the first unusable mark or the breaker opening; null for
  a park or a rate limit, whose start is not recorded), and what readmits an
  unusable seat: `fix`, the bare command copyable as is (`routectl login
  <provider> --label <label>` for a labeled `oauth://` seat, `routectl login
  <provider>` for an unlabeled one), or, for an API-key, cloud or other seat
  no single command readmits, a null `fix` and `remediation`, the correction
  in plain words (the provider entry and credential scheme to fix, then a
  restart for an `env://` credential or a config reload for any other;
  never the variable name, path or value). When a failed token refresh is why
  the seat is unusable, they follow from that failure instead (see
  `account_refresh_failing` under
  [Needs-attention list](#needs-attention-list-on-statusattention)). A login seat
  whose label holds a control or invisible character has a null `fix` too,
  and `remediation` reads `this seat's label holds a character that cannot be shown, so its login command cannot be printed; in the provider entry's oauth:// reference, delete the label and type it again using only ASCII letters, digits, hyphens and underscores, then log in with that label`. The label is quoted and an unknown OAuth provider
  handled as in the doctor's `auth` section above. `fix` and `remediation`
  are never both set, and both are null for every reason but
  `credential_unusable`. Every key is always present. `pools` lists each
  pool's `configured` and `eligible` seat counts and `by_reason` (`reason`,
  `seats`) for the others, highest
  priority first; `seat_driver` is the background refresh driver's health (see
  [Background refresh of managed logins](#background-refresh-of-managed-logins))
  and `usage_poll_driver` the background usage poll's, with the same keys
  (see [Background usage poll](#background-usage-poll)).
  Reading the panel spends no rate-limit token and claims no half-open
  probe slot.

The ordered section list is the command's single extension point
(`SECTIONS` in `crates/routectl-cli/src/commands/doctor/mod.rs`); the
offline status surface renders the same list minus `probe`.

#### The seat-pool readout (`pools`), shared with `config check`

`doctor`'s `pools` section and the `oauth seat pools:` block `routectl
config check` prints are the SAME rows rendered two ways, so the two
surfaces can never disagree about a pool. Read them for the answer to
"which account will actually serve this model, and is it logged in":

- **One line per `[pools.<name>]` block** -- its members and the seat each
  member's `credential` names (`<entry>=<seat>`, `=none` for a member
  declaring no `oauth://` ref to a known vendor), its `seat_selection`, and whether it
  `accepts_new_logins`. A member the credential store holds no seat for is
  named explicitly.
- **Then one line per `oauth://` provider entry NO pool claims.** An entry
  with an unknown vendor has no line: the config refusal names it. A bare
  ref reads as "pins the default seat", a `#<label>` ref as "pins 1 seat";
  neither carries a strategy, and the line says so -- `seat_selection` is a
  property of a pool, so a standalone entry has nothing to select between.
- **Member entries are not repeated as standalone rows.** The pool line
  already names every member and its seat; a second per-member line would
  read as an independent dispatch target.

In `doctor` the same rows carry a status: a pool whose every member has a
stored credential is PASS, a pool missing SOME member's credential is a
WARN naming the members to log in (or remove), and a pool NO member of
which has one is a FAIL -- requests to every model naming that pool are
refused locally with `credential_unusable` until one member has a
credential. The per-entry rows are always informational
PASS. When the credential store will not open, presence is reported as
unknown and neither status is claimed (the `auth` section owns that FAIL);
`config check` renders the same rows with the counts as unknown. Its own
exit is decided by config validation and by whether each pool member can
be built, never by this block.

The block is omitted entirely when the config declares no pool and no
provider entry carries an `oauth://` ref to a known vendor, so an
api-key-only config gets no header noise.

Limit worth knowing before trusting it: the readout builds no router, so it
reports only what the config names and what the credential store holds.
`config check` separately tries to build each member of every pool a model
uses, and reports a member that cannot be built as an error. An account
whose stored credential the running router cannot use is shown by that
router: on `/status/health`, and in the `auth` section of `/status/doctor`
as `unusable seat <state_key>`.

Neither command reads a secret it does not need: a probe or doctor run
reads only what it classifies and never discloses a credential value.

## Validating config

```bash
./routectl config check --config <path>    # validates schema before serve
./routectl config show                     # prints resolved config (inspection)
```

`config check` runs the same startup validation `serve` does -- secret
refs resolve, provider kinds map to known impls, alias chains reference
existing model nicknames.

Each `[server.auth].tokens` entry is checked by the rules `serve` applies
at startup, in order, and the first one `serve` would refuse is reported
by its position and the reason (`[server.auth].tokens entry #2: ...`): an
entry that does not parse names the parse problem, one that resolves to a
blank value says so, and one that cannot be resolved names only its scheme.
Every entry with an unknown `oauth://` vendor is reported, not only the first.
Unlike `serve`, the check logs no `secret resolution failed` line for a
token entry, so neither output names the token's variable, file path or
value.

On a config declaring pools or `oauth://` refs, `config check` also prints
the seat-pool readout ahead of its warnings and errors -- the same rows
`doctor`'s `pools` section renders, documented under
[The seat-pool readout](#the-seat-pool-readout-pools-shared-with-config-check).

**How names appear in diagnostics.** One rule covers `config check`,
`doctor`, the WARN a declined hot reload logs, and the daemon's activation
log lines:

- Names you write (provider entries, pools, pool members, model
  nicknames) are shown filtered and capped: control, bidirectional,
  zero-width and other invisible characters are removed, an ANSI escape
  sequence goes with its ESC, and a name longer
  than 128 bytes is replaced by `<N-byte name withheld>`, so a name never
  spans or recolors a line.
- Seat labels are shown. A pool line names each member with the seat its
  `credential` pins (`work-seat=work`), filtered the same way.
- An `env://` or `file://` credential appears only by its scheme: the
  variable name, file path or value behind it is never printed. An
  `oauth://` reference may be shown with its vendor and seat label
  (`oauth://anthropic#work`); neither is secret, and the token itself is
  never printed.
- Each finding is one line. A name holding a newline cannot split a
  finding in two, and `provider add`, `login` and `init` print a rejected
  edit's findings with the same filter as `config check`.

`config show` prints the post-merge view: `env://`, `file://`, and
`oauth://` references remain as opaque URIs (they are non-secret
pointers, not credential values), except that an `env://` reference
whose text is not an environment variable name (ASCII letters, digits
and `_`, not starting with a digit) prints as
`env://<a value that is not an environment variable name>`, a `file://`
reference without an absolute path prints as `file://[REDACTED]`, and an
`oauth://` reference that is malformed or names an unknown login provider
prints as `oauth://[REDACTED]`; defaults
are filled in; layered overlays NOT yet applied (those compose per
request, not at startup). Credential-bearing values
are redacted and `base_url` is reduced to its origin, as listed under
[Inspecting the effective config](#inspecting-the-effective-config-config-show---effective).
Useful when
chasing
"why is my model picking provider Y instead of Z" without flipping
trace logging.

For active triage of a specific failing request, combine `config show`
with `ROUTECTL_LOG=routectl=debug` and the `request_id` correlation
workflow -- see [LOGGING.md](LOGGING.md) for the full triage recipes.

### Error messages: did-you-mean + source lines

routectl parses `config.toml` through a single funnel, so the same
diagnostics reach every surface that loads config -- `config check`,
`serve`, and hot reload.

- **Did-you-mean suggestions.** An unknown field, or an unknown enum
  variant (a mistyped `[providers.X] format` value, a bad class name under
  `[retry.classes]`), is rejected with the valid names AND a `did you mean `Y`?`
  hint naming the closest real name -- when one is close enough. An unknown
  key is named with its table as in [Unknown keys](#unknown-keys); an unknown
  value is never shown. A token
  far from every known name gets no guess rather than a misleading one.
  The candidate list is exactly the one the TOML/serde parser already
  emits, so it can never drift from the real fields. These fire wherever
  config is parsed (check / serve / hot reload).
- **Source lines on `config check`.** Semantic validation errors -- an
  alias chain naming a missing nickname, a model referencing an unknown
  provider, a reserved `[retry.classes] feature-unsupported` count --
  are
  prefixed with `(line N): ` pointing at the line in your `config.toml`
  that produced them. This locating runs on `config check` only; it is a
  display aid that never changes which configs are accepted or rejected,
  and falls back to the plain message when a line cannot be resolved.

## claude-code as a gateway client

### Why route claude-code through routectl

claude-code speaks Anthropic Messages on the wire. routectl reads each
request into its own request model, then writes it out again as Anthropic
Messages for `api.anthropic.com`, translates it into Bedrock Invoke /
Converse, or routes it across a fallback chain. Supported fields are
carried through; the bytes sent upstream are not promised to equal the
bytes received.
Pointing claude-code at routectl implements the LLM gateway pattern
Anthropic publishes at <https://code.claude.com/docs/en/llm-gateway>.

**Operating envelope.** Anthropic's documentation for the Agent SDK says:
"Unless previously approved, Anthropic does not allow third party
developers to offer claude.ai login or rate limits for their products,
including agents built on the Claude Agent SDK."
([Agent SDK overview](https://code.claude.com/docs/en/agent-sdk/overview),
read 2026-12-05.) The `oauth://anthropic` ref is for your own use with your
own subscription login. Do not run a routectl that answers other people's
requests with it. routectl does not support or condone usage beyond what
the provider permits; see
[Responsible use](../README.md#responsible-use) in the README.

**Managed token host containment.** A `credential` (or `account_id_ref`)
of `oauth://anthropic` or `oauth://anthropic#<label>` is the subscription
token, and it is accepted only on an entry with
`format = "anthropic-messages"`, `auth = "bearer"`, and a `base_url` that
is `https://` on exactly `api.anthropic.com` with no `user:pass@` prefix
and no explicit non-default port. Any other format, a `cloud` carrier, and any other
host (a gateway, a passthrough, a loopback address, a lookalike or
subdomain of the Anthropic host) are rejected. Static `env://` and
`file://` credentials are not affected, so an `anthropic-messages`
provider on `https://gateway.example/api` with an `env://` key, or on
`http://127.0.0.1:18080` with a `file://` key, stays valid.

- **Symptom.** `routectl serve` refuses to start, and `routectl config
  check` reports an error, naming the provider and the vendor's rule
  (`provider `<name>`: the managed `oauth://anthropic` credential is
  accepted only with ...`). The message withholds
  the `base_url` and the credential ref; read them from your own
  `config.toml`. On a hot reload the same error makes the reload fail:
  the daemon logs `config reload failed; keeping previous config` at
  WARN and keeps serving the previous config. A stored-seat change that
  rebuilds the router against a config carrying the shape is likewise
  refused and keeps the previous router.
- **Fix.** For a gateway or passthrough, give that provider its own
  static credential (`credential = "env://VAR"` or `"file:///abs/path"`)
  issued for that destination. Never copy the subscription token into an
  env var or file to send it elsewhere. To use the subscription itself,
  set `base_url = "https://api.anthropic.com"` and `auth = "bearer"`, as
  `routectl login anthropic` prints.
- **No override.** There is no flag, config key, or loopback exception
  that relaxes this check; loopback is not treated as local because a
  loopback port can be a tunnel to another machine.

The managed Codex, xAI, and Antigravity subscription tokens follow the
same rule, each pinned to its own first-party lane:

- `oauth://codex` or `oauth://codex#<label>` (in `credential` or
  `account_id_ref`) is accepted only with `format = "openai-responses"`,
  `auth = "bearer"`, and a `base_url` that is `https://` on exactly
  `chatgpt.com`.
- `oauth://xai` or `oauth://xai#<label>` (the xAI subscription login,
  under development, not ready to use) is accepted only with
  `format = "openai-chat"`, `auth = "bearer"`, and a `base_url` that is
  `https://` on exactly `api.x.ai` (the path is free, so both
  `https://api.x.ai/v1`, which `routectl login xai` writes, and
  `https://api.x.ai` are valid).
- `oauth://antigravity` or `oauth://antigravity#<label>` (the Gemini
  subscription login, under development, not ready to use) is accepted only
  with `format = "gemini-cloud-code"`, `auth = "bearer"`, and a
  `base_url` that is `https://` on exactly `cloudcode-pa.googleapis.com`
  or `daily-cloudcode-pa.googleapis.com`.

For each, a `user:pass@` prefix, an explicit non-default port, a trailing
dot, a lookalike or subdomain host, `http://`, and loopback are all
rejected. The error names the provider and the rule (`provider `<name>`:
the managed `oauth://codex` credential is accepted only with ...`, and
the same for `oauth://xai` and `oauth://antigravity`) and withholds the
`base_url`, the ref, and the seat label; the startup, `config check`, and
hot-reload behavior is the same as above. A staging shard, mirror, or
mock for the Responses lane takes a static credential (`credential =
"env://OPENAI_JWT"`), and an xAI-compatible gateway
or mock takes an `env://` or `file://` key; both stay valid on any host.
There is no override.

### Operator setup checklist

Five steps, in order.

**Step 1. Build and run routectl.**

```bash
cargo build --release
./target/release/routectl serve --config ~/.config/routectl/config.toml
```

**Step 2. Configure the Anthropic provider** in
`~/.config/routectl/config.toml`. Two options:

**routectl-managed OAuth (recommended).** Run
`routectl login anthropic` once. It opens the browser to the
claude.ai consent flow, captures the subscription access token, and
saves it to `~/.config/routectl/credentials.json`. It then offers
the config change that makes the new account reachable, prints that exact
change, and writes it on confirmation:

```text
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

Answer the confirmation (or pass `--yes`, which skips the PROMPT but
never the printed delta) and the entry plus its pool land in the file.
Declining writes nothing and exits 0. The credential is stored
either way, so the block above is also what to paste by hand. Points
worth knowing:

- The entry is `anthropic-default`, not the bare `anthropic`: the
  plain family name belongs to the POOL, and providers, pools and
  model nicknames share one namespace.
- `accepts_new_logins = true` is written only for a pool this login
  CREATES. It is what lets a later
  `routectl login anthropic --label <name>` offer to join its new account
  to the same pool; login never flips an existing marker.
- A re-login for an account the config already reaches proposes nothing.
- Login never CREATES `config.toml` (that is `routectl init`),
  and never edits one this build must not write: it prints the block
  and exits 0 instead.
- After the write it names whatever routing is still missing: a
  `[models.X]` naming the pool, or an `[aliases]` entry reaching that
  model. The upstream model id is never guessed.

The `oauth://anthropic` ref resolves at request time against the
credentials store; `auth = "bearer"` emits
`Authorization: Bearer <token>` instead of `x-api-key`. Because the
credential is the managed login and the host is `api.anthropic.com`,
the entry also emits the built-in Claude Code identity (stainless header
pack, default `user_agent`, session and request ids, the body cloak).
Any other credential (an `env://` or `file://` bearer included) or any
other host gets none of it, and only what you set explicitly in
`header_extras` or `user_agent` is sent.

Unless `cloak_mode = "never"` is set, every request on such an entry goes
out with a Claude Code identity line at the start of `system`, because
Claude accepts the line only as a block of its own there. With the
default `cloak_mode`, a Claude Code request whose first `system` block, or
whose whole `system` string, is exactly an identity line gets no other. One
character more or less, a space or a line break included, and it does not
count; neither does a line in a later block. In every other case "You are
Claude Code, Anthropic's official CLI for Claude." is added as the first
block, with no cache marker, and the client's blocks follow in their order.
A token count includes the added line. Claude Code's billing block is
removed first, so a line right after it counts as the first block.

Whatever the `cloak_mode`, routectl removes Claude Code's billing block from
`system`, and automatic caching (see `[cache]`) can put its cache marker on
a `system` block.

The offered entry needs nothing more for that identity. Do not add a
`user_agent` or a `header_extras` table to get it: those two keys are
overrides, and each replaces the built-in value it names. The one optional
addition is `forward_client_headers`. By default routectl drops the
`x-claude-code-*` headers a client sends and uses its own session id. List
a header name there only when the upstream must receive the client's own
value instead:

```toml
[providers.anthropic-default]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic"
auth       = "bearer"
forward_client_headers = [
  "x-claude-code-session-id",
  "x-claude-code-agent-id",
  "x-claude-code-parent-agent-id",
]
```

Keep it as one entry: a second entry naming the same
`oauth://anthropic` login makes a later login ambiguous, and it refuses
to guess which of the two a pool should grow around.

**Anthropic API key (no OAuth).** Standard pattern, no `routectl
login` needed:

```toml
[providers.anthropic-api-key]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "env://ANTHROPIC_API_KEY"
auth       = "x-api-key"
```

**Step 3. Add models and aliases** for the model names claude-code sends.
claude-code 2.1.x has been seen to send `claude-haiku-4-5-...`,
`claude-sonnet-4-...` and `claude-opus-4-...` names; the glob aliases
below match each family whatever the version suffix. The alias names are
examples and were not checked against a client for this release. The
`upstream` ids are ones Anthropic lists as current; use the ids your account
can call.
Point the models at the pool, not at the member entry, so a second
subscription account added by a later login serves the same models with no
further edit:

```toml
[models.anthropic-haiku]
provider = "anthropic"
upstream = "claude-haiku-5-5"

[models.anthropic-sonnet]
provider = "anthropic"
upstream = "claude-sonnet-5-6"

[models.anthropic-opus]
provider = "anthropic"
upstream = "claude-opus-5-6"

[aliases]
"claude-haiku-*"  = "anthropic-haiku"
"claude-sonnet-*" = "anthropic-sonnet"
"claude-opus-*"   = "anthropic-opus"
```

**Step 4. Point claude-code at routectl.** Set two variables in your shell
profile (`~/.bashrc`, `~/.zshrc`). `127.0.0.1:8787` is routectl's default
address; use your own if the config sets `[server] host` or `port`:

```bash
export ANTHROPIC_BASE_URL=http://127.0.0.1:8787
export ANTHROPIC_API_KEY=placeholder
```

claude-code sends `ANTHROPIC_API_KEY` as the `x-api-key` header. routectl
does not send it upstream: the request goes out with the credential of the
provider entry from step 2. Any value works unless the config sets
`[server.auth] tokens`
(see [Listener auth + routing](#listener-auth--routing)); then use one of
those tokens, and set it for claude-code only (in front of the `claude`
command, or in the `env` block of a Claude Code settings file that only you
can read) rather than in your shell profile, so other programs started from
that shell do not send it to Anthropic.

Check that `~/.claude/settings.json` does not set the same variables to
something else. Claude Code's documentation says: "When the same variable
is set in both your shell and a settings file `env` block, the settings
file value applies in most sessions."
([Environment variables](https://code.claude.com/docs/en/env-vars), read
2026-12-05.)

**Step 5. Verify the round trip.**

```bash
claude --print "say hi"
```

The `routectl serve` log should show an `INFO` line with
`request finished ... outcome=ok http_status=200 harness=claude_code`; see
[`request finished`](LOGGING.md#request-finished-info). A request that
routectl refused before recording it shows
[`request refused`](LOGGING.md#request-refused-info) instead. routectl
refreshes the `oauth://anthropic` token itself (see
[Background refresh of managed logins](#background-refresh-of-managed-logins)),
and retries after an upstream 401. The retry uses the current token when
the rejected one was replaced meanwhile, or a newer login from the
credentials file; only when there is neither does routectl refresh, once
per login and request. A token refreshed because of a rejection that is
rejected as well, before it has served any request, is not refreshed again
for a minute: the rejection stands. So it does for a newer login from the
credentials file, until routectl has reloaded that file. A refresh that has begun is finished and
stored even when the client disconnects or the request's own timeout ends
first. Other requests on that login wait for it, and its call to the
provider ends after 30 seconds at most.

A refresh ahead of expiry can fail without the provider refusing the login:
no connection, a timeout, an error status or an answer without a token. The
request then goes out with the stored token while that has at least 10
seconds left. After each such failure
routectl waits before it tries again, 5 seconds at first and up to a minute;
requests go out with the stored token meanwhile. The wait of every login ends
early when `credentials.json` changes, for example by a new login, or is
read again after routectl could not read it, and on `SIGHUP`. routectl's own
save of a refreshed login does not end it, and neither does writing the content
that routectl saved last once more: send `SIGHUP` to have it try again at once.
A new login stored during a
failed refresh does not have to wait: if the provider rejects it as well, or it
comes due, it gets one refresh of its own. Requests also go out with the stored
token while a refreshed login waits for a locked `credentials.json`, unless the
provider rejected that token and it has served no request since; then they wait
for the new one, up to the time limit of an attempt. A refreshed login that
could not be written for another reason is used from memory at once and saved
later; see [Background refresh of managed logins](#background-refresh-of-managed-logins).
A token with less than 10 seconds left is not sent. When its refresh
fails, or a rejected token cannot be refreshed, the request goes on to the next login or model, and the client gets
an error only when none of them serves it (see
[Same-target retry counts](#same-target-retry-counts-retryclasses)).

A stored login with no refresh token
cannot be refreshed. A login whose rejection stands and which the
upstream names invalid is set aside (`account_parked`) and tested again
after an hour or when its login changes. A 401 that persists, or a
`credential_unusable` refusal, means the stored login was refused:
re-run `routectl login anthropic`.

### Background refresh of managed logins

`routectl serve` runs two background jobs over the managed logins: this
refresh, and the [usage poll](#background-usage-poll) that reads each idle
seat's subscription usage. Both run only when the daemon has a credential
store.

While `routectl serve` runs, a background seat driver checks once a minute
every Anthropic and Codex managed login (`oauth://anthropic[#label]`,
`oauth://codex[#label]`) that a `[models]` entry reaches, directly or through
a `[pools]` member. Logins no entry names, and the other managed providers
(xAI and Antigravity, both under development, not ready to use), are
left alone. A login is refreshed only when it is due, by the rule a
request-time refresh uses: less than 5 minutes are left until its access token
expires, or less than half of the token's life where that is shorter (a token
issued for 200 seconds is due when less than 100 are left). A token whose
lifetime is unknown, because the provider stated no usable one, is taken to
live one hour from its issue. Otherwise the check sends nothing.

- A refused refresh token, or a configured seat with no stored login, makes the
  seat unusable at once: every model on it answers `credential_unusable` and is
  skipped. It rejoins after `routectl login <provider> [--label <label>]`, with
  no restart. Until then the driver does not retry it.
- Any other failure (a network error, an error status that is no refusal) keeps the seat in service until its access
  token actually expires; then it is marked `expired` until a later refresh
  succeeds or a later check finds the token renewed, by a request for example.
- A refreshed login that waits because another routectl process keeps
  `credentials.json` locked is not marked, even when its old token has expired.
  The check waits for it for 5 seconds at most and goes on to the next login.
- A renewed login that could not be saved for another reason stays in service
  from memory. Each check tries to save it first, which sends nothing.
- A revocation is only seen when a refresh is attempted, so it can surface up to
  one access-token lifetime after it happened.
- The driver's health (running, last sweep, last sweep with no failure, sweep
  and failure counts) is held in memory only and starts from zero on restart.
  `/status/health` shows it as `seat_driver`: `running`, `last_sweep_ms`,
  `last_good_sweep_ms` (epoch ms, null before the first such sweep), `sweeps`,
  `transient` and `definitive`. `running` is false on a daemon with no
  credential store, which runs no driver.

Each background refresh rewrites `credentials.json`, so the credentials watcher
reloads once per seat per token lifetime.

### Background usage poll

While `routectl serve` runs, a second background job reads the subscription
usage of the same managed logins the refresh covers, for the seats that have
no fresh accepted reading. Anthropic seats are read from `https://api.anthropic.com/api/oauth/usage`
and Codex seats from `https://chatgpt.com/backend-api/wham/usage`, each with the
seat's own access token (and, for Codex, its ChatGPT account id). No other host
is contacted and redirects are never followed.

- A seat's usage call, Anthropic or Codex, sends the `user_agent` of the
  `[providers]` entry the seat is reported under (for a login several entries
  name, the lexicographically smallest, the same entry `/status/accounts` shows
  as `provider_entry`), or the vendor's built-in `User-Agent` when that entry
  sets none: the Claude Code one for Anthropic, and for Codex the Codex CLI one,
  which follows `codex_version`. Each poll reads the running config, so a reload
  that changes the value applies to the next poll. A value that is not a valid
  HTTP header value is not sent: the poll sends the built-in default instead
  and logs a WARN (see [LOGGING.md](LOGGING.md#background-usage-poll-lines)).

- A seat is polled only after 5 minutes (plus a per-seat random jitter of up to
  a minute) without an accepted reading from either a response or an earlier
  poll. It is an accepted reading that suppresses the poll, not traffic: a
  seat whose responses carry no quota headers, or whose header reading is
  refused, is still polled. A fresh daemon gives each seat a
  random first due time within its first 5 minutes. The poll sweeps once a
  minute and polls at most one seat per vendor per sweep, so seats of one vendor
  that are due together are polled one per minute, and a larger set of one
  vendor's seats takes correspondingly longer than 5 minutes to be read.
- A seat whose access token is due for a refresh is skipped: the poll never
  refreshes a token, it waits for the refresh job.
- A failed poll backs that seat off for 5, then 10, then 15 minutes (the cap)
  before it is tried again. A 429 pauses the whole vendor for the
  `Retry-After` it names, capped at 1 hour, or 15 minutes when it names none.
- A poll changes only the seat's reading and the poll's own state. It never
  marks a seat unusable, opens a breaker or touches a credential, whatever the
  endpoint answers.
- An accepted reading feeds [pace placement](#pace-placement-on-seat-pools)
  exactly as a response header reading does. Accepted readings of both kinds
  are kept in the usage database's `account_readings` history: for each
  account and window, the highest reading of every 5 minutes, plus a second
  one when the window reset within them. The poll's state and the meter are
  memory-only: after a restart every seat starts with no reading. A seat also
  starts again with no reading when the credentials file reloads with any
  change to its stored login record: a `routectl login` of another account, a
  hand edit, or a token refresh by another routectl process (a `routectl
  refresh`, a second daemon). This happens even when the router rebuild that
  reload needs fails. A refresh the running daemon made itself normally keeps
  the reading, but one that lands while the file is being reloaded can drop it
  too; a dropped reading costs only one extra poll.
- `/status/health` shows the poll driver's health as `usage_poll_driver`, with
  the same keys as `seat_driver`; a poll failure counts as `transient` and never
  as `definitive`.
- `[usage] poll = false` turns the poll off for every managed login: no usage
  request is sent at all. It is a standing setting, not a fault: the poll
  calls vendor endpoints that are not a public API, and this is how an
  operator declines that traffic. **The trade-off:** with the poll off an
  account gets a reading only from its own responses' headers, so an idle
  account has no fresh reading, and placement then steers new conversations
  toward the busy accounts whose readings are fresh. The switch hot-reloads:
  turning it off stops polling at once, including any seat still waiting in a
  sweep already under way (its token is not read), and a poll already in
  flight when it went off is discarded when it returns, without changing the
  reading, the history or the poll's state. Turning it off also clears each
  seat's poll schedule (its last attempt, result and failure run; vendor
  pauses are kept), so once it is back on each seat is polled as soon as it
  has gone 5 minutes without an accepted reading. `/status/accounts` reports
  each managed login as `off` meanwhile, and the poll driver keeps running
  (`usage_poll_driver.running` stays true).

#### Account readings on `/status/accounts`

The running daemon's `/status/accounts` panel (schema 2, also under
`panels.accounts` on the `/status` aggregate) shows every configured
credential account with what the account meter holds for it, the usage
poll's state and whether its credential can be used. It is read from memory only: no usage database read and no
vendor request, so it is cheap at the dashboard's poll rate. Every key is
always present; times are epoch ms and durations ms.

- `accounts`: one row per credential account a model dispatches on, in
  account order: each `oauth://` login once, however many entries or models
  name it, and each other own credential (an `env://` or `file://` key, an
  AWS cloud credential) as `#<entry>`. A forwarded credential is not an
  account, and an account the config no longer names is not listed, even
  while the meter still counts it. Each row carries:
  - `account`, the key other panels carry (the `/status/health` targets'
    `account`); `provider_entry`, the `[providers]` entry it is reported
    under (for a login two entries name, the lexicographically smallest);
    and `login_label`, the `<label>` of an `oauth://<provider>#<label>`
    login (null for an unlabeled login and any other credential). The three
    are separate keys: never split `account` to find the other two.
  - `display_name`, the account as the dashboard and the needs-attention
    list name it: `provider_entry`, then `login_label` in parentheses unless
    the entry equals the label or ends in it after a `-`, `_` or `.`
    (`anthropic-home` with the label `home` reads `anthropic-home`). An entry
    that holds ` (` or starts with a quote mark is written as a quoted
    string, so two accounts never read the same.
  - `report`: `no_reading` (nothing accepted since the daemon started),
    `windows`, or `no_windows` (the latest complete poll said the account
    has no usage windows). An API-key or cloud account always reads
    `no_reading` with no windows.
  - `windows`: each held window, ordered by length then scope, with `class`
    (`short` up to 24 hours, `long` beyond), `length_secs`, `scope` (null for
    an account-wide window), `used` (fraction 0 to 1), `remaining` (`1 -
    used`, null while the reading is stale, so a stale reading never shows
    room), `reset_at_ms` (null when not reported; for an unstarted window,
    where it would end if it began at the reading), `started` (`yes`, `no`
    or `unknown`), `source` (`response` for a response header, `poll` for
    the usage poll), `observed_at_ms`, `age_ms` (null when the clocks cannot
    order it), `stale` and `kept`. A reading is stale once it is more than 7
    minutes old, once a running window's reset has passed, or when its age
    cannot be read. `kept` is true for a running window a complete poll
    no longer reported, which still binds placement until it is known to be
    gone (see [Pace placement on seat pools](#pace-placement-on-seat-pools));
    such a row can appear while `report` reads `no_windows`.
  - `last_accepted`: `observed_at_ms` and `source` of the latest accepted
    reading, or null.
  - `poll`: `applicability`, one of a closed set: `polled` for a managed
    Anthropic or Codex login the running poll reads; `awaiting_login` for
    one the router holds as revoked or not logged in, which the poll skips
    until a fresh login (its schedule state is dropped, so the fields below
    read null until it is polled again); `off` for a managed Anthropic or
    Codex login while `[usage] poll = false` (a setting, not a fault; the
    fields below read null, and it takes precedence over `awaiting_login`);
    `not_polled` for any other
    credential or a daemon running no poll. `vendor` (`anthropic`, `codex`,
    or null for `not_polled`), `last_attempt_ms`, `last_result` (the last poll's
    outcome: `accepted`, `no_windows`, `token_not_ready`, `paused`,
    `redirect`, `auth`, `http`, `timeout`, `transport`, `too_large`,
    `malformed` or `superseded`) and `next_due_ms`, each null before the
    poll has attempted or scheduled the seat. `failure_since_ms` is when the
    seat's current run of failed polls began: set by the first `paused`,
    `redirect`, `auth`, `http`, `timeout`, `transport`, `too_large` or
    `malformed` result after an accepted poll (or since the daemon started),
    kept through further failures, cleared to null by an `accepted` or
    `no_windows` result or by any accepted reading newer than it (a response
    header reading included, which also holds the poll off), and left as it
    was by `token_not_ready` and `superseded`. It is the input for "a usage poll failing for 15 minutes":
    `now - failure_since_ms`. A backward wall-clock step pulls it back to
    the new time, never into the future.
  - `pools`: the `[pools]` keys whose members dispatch on this account,
    sorted; an account several entries name lists every pool any of them
    is in, and an account in no pool lists none (`[]`).
  - `subscription`: `true` when the account bills as a managed-OAuth
    subscription (an `oauth://` credential, the same rule the cost figures
    use), else `false`.
  - `credential`: whether the account can be dispatched on now, with
    `state`, `cause`, `since_ms`, `until_ms`, `fix` and `remediation`.
    `state` is one of a closed set: `usable`; `unusable` (marked not logged
    in, unreadable, expired or revoked; only a fixed credential readmits
    it), with `since_ms` when it was first marked and what readmits it:
    `fix`, the bare command copyable as is (the `routectl login` command
    for a login), or, for an API-key, cloud or other account no single
    command readmits, a null `fix` and `remediation`, the correction in
    plain words (the provider entry and credential scheme to fix, then a
    restart for an `env://` credential or a config reload for any other;
    for a login whose label holds a control or invisible
    character, the sentence saying to change that label in the provider
    entry's `oauth://` reference and log in with it);
    `parked` (the provider
    refused the credential; the park lapses into a re-test on its own), with
    `until_ms` when it lapses and no `fix`; or `not_built` for an account
    whose every configured model failed to load because its provider did not
    build (the page reads `failed to load`; the reason is in the
    `model_not_loaded` item on `/status/attention`). One loaded model is
    enough for the account to carry its own state, and an account no model
    names has no row at all. An unusable mark outranks a park.
    For a login whose failed token refresh is why it is unusable, `fix` or
    `remediation` follows from that failure instead, as in its
    `account_refresh_failing` item.
    `cause` is the plain-words reason with its age ("Not
    logged in, for 2 h", "Credential refused by the provider, retried in 8
    min"), worded by the same function as the
    daemon's needs-attention item for the same account. It, `since_ms`,
    `until_ms`, `fix` and `remediation` are null where the state gives
    none; `fix` and `remediation` are never both set.
- `vendor_pauses`: each vendor whose polling is paused after a 429, with
  `vendor` and `paused_until_ms`.
- `rejections`: the meter's running refusal counts by reason
  (`invalid_utilization`, `expired_reset`, `implausible_reset`, `overflow`,
  `contradictory`, `unknown_length`, `invalid_started`, `malformed_body`),
  and `refused_by_admission`, readings refused because their account is not
  configured.
- `corrections_confirmed`: lower readings the meter accepted after three
  agreeing readings in a row, replacing a higher stored value.
- `placement`: the pace placement rule (see
  [Pace placement on seat pools](#pace-placement-on-seat-pools)), top level
  because one account can rank differently in each pool and model:
  - `rule`: `pace_v1`, the id the usage ledger's `extra.placement` record
    carries; `since_start`: `true`, every count below runs from the daemon's
    start.
  - `births`: won placements of a new conversation (a request with no
    session key included) by the placed seat's tier: `roomy`, `low_room`,
    `unread`. `moves`: pinned conversations re-placed, by the reason they
    left their seat: `credential_unusable`, `account_parked`,
    `breaker_open`. `cap_forced_moves`: the `breaker_open` moves whose old
    seat stood `low_room` at the move. These are the `rc_placement_*`
    metrics totals.
  - `pools`: one entry per `sticky-least-loaded` pool of two or more seats
    and per upstream model routed at it (two models on one upstream share
    an entry), in pool then model order, each with `pool`, `model` (the
    upstream model id) and `seats`, one per member in member order:
    `account` (the `accounts[].account` key; null only for a member that
    forwards the client's credential), `rank`, `tier` (`roomy`, `low_room`
    or `unread`), `score` (the pace rounded to two decimals; null for an
    `unread` seat) and `reason`. `rank` counts from 1 and is dense: seats
    that tie share a rank, and the rank-1 seats are exactly the seats the
    next new conversation on that model picks among (by RPM headroom, then
    rotation). A half-open seat ranks below every closed seat. `rank` is
    null while no request could go to the seat, and `reason` is then the
    refusal: `credential_unusable`, `account_parked`, `breaker_open` or
    `rate_limited`. Otherwise `reason` is what decided its standing:
    `overage`, `no_cap`, `no_reading`, `stale_reading`, `low_room`, `pace`
    or `unstarted`. When several models route one upstream model at a pool,
    a seat counts as available when any of them could use it. A pool none
    of whose seats has a login is listed with every seat `unread`; a birth
    there ranks on headroom and rotation alone. Reading the panel never
    changes a ranking, pin, rotation, rate limit, breaker probe or count.
- `history`: the `account_readings` history writer's counts of the accepted
  readings sent to it, from response headers and the poll: `enqueued`,
  `dropped_full`, `dropped_closed`, `persisted` (stored, or already covered by
  a stored reading) and `write_errors`. A reading no higher than the last one
  sent for the same 5 minutes is not sent again, so the counts are below the
  number of answered requests.
- `poll_driver`: the usage poll driver's health: `running`,
  `last_sweep_ms`, `last_good_sweep_ms`, `sweeps`, `transient` and
  `definitive`, today the same values as `/status/health`
  `usage_poll_driver`.
- `poll_switched_off`: `true` while `[usage] poll = false` in the served
  config. The driver keeps running (`poll_driver.running` stays `true`) and
  polls nothing; the page then reads `Off`. `false` on a daemon running no
  poll.
- `refresh_driver`: the background token refresh driver's health, with the
  same keys as `poll_driver` and read from its own counters (today the same
  values as `/status/health` `seat_driver`).

Every count resets on restart. The panel carries no token, credential
reference, response body or header, and no vendor account id.

Each quota line under the `routectl usage` table is the last reading the
ledger holds for that account name, not a live check:
`quota[anthropic#work]: status=allowed utilization=64% overage_status=rejected reset=2027-01-15 09:00 read=3 h ago`.
`read` is the reading's age, counted from the start of the request that
carried it. The ledger does not record a new login under the same name, so an
old reading may predate the current one. `reset` belongs to the same window as
`utilization`: Anthropic's 5-hour window, or a Codex account's primary window,
whose length varies. It reads `-` when that reset was not recorded, even if
another window's was. `overage_status` is the status the provider sent, not
proof that anything was billed.

The quota lines follow the same configured rule: a seat appears only while
the config names it, and a row with no seat recorded is not shown. A retired
seat's ledger rows stay and still count in the traffic and cost figures.
`/status/usage` carries no per-seat quota list
(it was removed at usage schema 8); read each account's usage windows from
this panel.

#### Needs-attention list on `/status/attention`

The running daemon's `/status/attention` panel (schema 1, also under
`panels.attention` on the `/status` aggregate) is the list of current
conditions that need the operator, with a one-line verdict and counts. The
daemon decides every condition, severity, wording, age and fix; a client
renders the payload and adds none of its own. It is read from memory plus a
no-network doctor report: no vendor request and no usage database scan of
its own.

On the aggregate the list is built from the Fail findings of the doctor
report the `doctor` panel built for the same request, so one `/status` read
runs the doctor gather once; that is what keeps the aggregate inside its
fixed reserve. A client that polls `/status`
should read `panels.attention` from it rather than also polling
`/status/attention`, which runs a gather of its own.

- `verdict`: `severity` (`ok`, `degraded` or `broken`), `text` (one
  sentence) and `target` (the worst item's own `target`, or null when the
  severity is `ok`). For a `model_not_loaded` item over several models `text`
  counts them, puts the reason in brackets and leaves their names to the
  item's `cause`, e.g. `codex-one: 4 models failed to load (this login is not
  stored)`. Only the routing and account kinds move it: `doctor_failure` and
  `records_dropped` are listed and counted but leave the verdict alone, and
  its text then adds "N other items need attention".
- `counts`: `broken` and `degraded` (active items of each severity),
  `recovered`, and `doctor_fail` (active `doctor_failure` items).
- `coverage`: `doctor` is `current` when a doctor report was built for this
  read, `unavailable` when none could be (no config file bound, or the
  gather or the doctor panel failed). While it is `unavailable` the other
  items are still listed, and a `doctor_failure` item seen earlier is held
  as it was for up to 60 minutes, neither cleared nor marked recovered.
- `items`: active items first, worst first, then recovered ones. Each item
  carries `key` (the item's identity: the kind and its subject), `kind`,
  `severity`, `state` (`active` or `recovered`), `subject` (display form),
  `account` (the credential account, or null), `cause` (plain words with the
  age where one is known), `raw_token` (the machine form, for grep and
  copy), `since_ms`, `until_ms`, `recovered_at_ms`, `fix` (the bare command
  that fixes it, copyable as is, or null), `remediation` (what fixes it in
  plain words when no bare command does, or null), `target` (`accounts`,
  `models`, `traffic` or `doctor`; null when no view shows it, see
  `model_not_loaded` below) and `targets` (the sorted state keys of
  the routes a `provider_failing` item names, or the sorted `[models]` names
  a `model_not_loaded` item names; null on every other kind).
  A `doctor_failure` item carries the
  finding's remediation there and a null `fix`. Times are epoch ms; a key a
  kind does not use is null. Concurrent reads can finish out of order, and
  each source family is ordered on its own: router and daemon items by the
  read's sample, doctor items by its doctor gather, never by wall time. A
  read whose observation of a family is older than one already applied
  leaves that family's history unchanged and lists the family as remembered
  from the newer read: its active items and its recoveries still within
  their hold, whatever the older observation saw. So an older all-clear
  never hides a newer problem, and an older problem never undoes a newer
  recovery. A doctor result whose gather began before the last applied
  gather ended also lists its own findings that nothing remembered holds,
  with null `since_ms` and `recovered_at_ms`. A doctor result applies on its
  own order even when the same read's router sample is older. A `pools`
  section `doctor_failure` is left to `pool_empty` only while that read's
  list shows the pool empty, so a remembered failure is listed again once
  the listed pool is clear, whichever family the read may change. On such an
  out-of-order read, no `since_ms` or `recovered_at_ms` is later than that
  read's own instant: a later one is null, so a recovery recorded after it
  shows as recovered with no time. `verdict` and `counts` always describe
  the items listed.

The kinds form a closed set: `pool_empty` (a pool with seats configured and
none usable; the only `broken` kind), `provider_failing` (two or more
routes dispatching through one `[providers]` entry with open circuits after
the same last outcome; its key names the entry and the outcome, e.g.
`provider_failing:relay/http_5xx`), `route_circuit_open` (a route whose
circuit has opened and has not closed on a success since),
`request_limit_reached` (a model whose `rpm_limit` keeps holding requests
back; see below), `model_not_loaded` (configured models that could not load; see below),
`account_unusable`, `account_parked`,
`account_refresh_failing`,
`driver_stopped` (the token refresh or usage poll driver not running while
managed logins exist), `account_near_limit` (a non-stale window more than
90% used), `account_overage` (the upstream reported billing beyond the
included plan within the last 7 minutes; an older claim raises nothing),
`usage_poll_failing` (a run of failed usage polls at least 15 minutes old),
`records_dropped` (a request-row loss counter rose in the last 5 minutes)
and `doctor_failure` (a doctor Fail finding; a `pools` section Fail about a
pool listed as `pool_empty` is left to that item). A route
blocked by its account's credential is named once, by the account item,
and never joins a `provider_failing` item; open routes a
`provider_failing` item names get no `route_circuit_open` item of their own,
and a route with no settled outcome is never folded. When a
`provider_failing` item drops to one open route, that route is listed as
`route_circuit_open` and the provider item as `recovered`. A failing token refresh on an account whose credential item is listed
is named in that item's `raw_token`, and in its cause when it is why the
login cannot be used. Every kind but `pool_empty`
is `degraded`.

An `account_refresh_failing` item names a stored login of any provider whose
token cannot be renewed at present. It is listed as soon as a renewal fails,
for a request or for the background check, and `since_ms` is the first
failure of the current run. The reason is in `cause` and, as one word, in
`raw_token`, e.g. `refresh_failing (network)`:

| Word | Reason | What to do |
|---|---|---|
| `network` | The provider's login server gave no answer. | Check the network connection. |
| `token_endpoint` | The login server answered without renewing the login. | Wait. If it goes on, sign in again. |
| `refresh_expired` | The provider refused the stored login. | Sign in again. |
| `credentials_locked` | The renewed login has waited over 5 seconds for `credentials.json`, which another routectl process keeps locked. | End that process; the login is then saved by itself. |
| `credentials_file` | The renewed login could not be written to `credentials.json`. It is used from memory. | Make sure the file can be written; routectl then saves the login by itself. Do not restart routectl before that. |
| `credentials_damaged` | The renewed login could not be saved because `credentials.json` is damaged or from another routectl version. It is used from memory. | Repair the file; routectl then saves the login by itself. Do not restart routectl before that. |
| `credentials_unreadable` | The renewed login could not be saved because routectl cannot read `credentials.json`, or, on Unix, because other users can. It is used from memory. | Make the file readable for the user routectl runs as and no one else (mode 0600 on Unix); routectl then saves the login by itself. Do not restart routectl before that. |

`fix` or `remediation` says the same for the login in question. The item
goes once the login is renewed, replaced or logged out. After a renewal that
a provider's rejection asked for, it also goes when the provider accepts the
stored token after all. The item of a renewed login that is not saved stays
while the login serves, until it is saved, replaced or logged out. The
background check, each minute for Anthropic and Codex, tries to save it, and
so does a request that uses the login, for every provider. A login that is out of service for this reason is an
`account_unusable` item with the same words. A login that is not stored, or a
credentials file that cannot be read, is no failed renewal. The state is in
memory, so after a restart an item returns with the next renewal that fails.
A failure of `routectl refresh`, which runs in its own process, is not
listed.

A `request_limit_reached` item names one model. It is listed while both hold
over the last five minutes, counted by the minute with the current one
included: the limit held requests back in at least three of those minutes, and
it held back more requests than it let through. A request is held back only
when it ended with nothing sent to any provider, so one that was sent to
another model of the alias does not count, whether or not that model answered.
It is let through once any account of the model admits it. A request counts
once per model, token counts and routectl's own checks do not count, and the
two totals are in `raw_token`, e.g. `rate_limited (held=99, let_through=1)`.
The remediation names the `[providers]` entry or the pool the limit is set in,
or neither when the model's accounts have limits from more than one place. The
item clears once the rule no longer holds, with or without further traffic.
The counts are in memory, and a restart starts with none. A config reload
keeps them only when the model runs under the same limits before and after it:
its own limit, or in a pool the limit of each account that could be built.
Adding, removing or changing an account's limit starts them over; renaming a
limited account, or adding or removing one without a limit, does not. Two
effects follow from the rule:

- A client that retries by itself counts each time.
- With `rpm_limit = 0` and requests in only one or two of the five minutes
  there is no item; the dashboard's "not sent" count still shows them.

A `model_not_loaded` item covers one `[providers]` entry and one cause,
however many models that entry kept from loading; its key names both, e.g.
`model_not_loaded:codex-one/login_not_stored`. For one model the subject is
the model's name; for several it is the provider entry, and the cause counts
the models and names up to three of them. Its `target` is `accounts` while
`/status/accounts` lists the item's `account` as `not_built`, and null while
another model on that account is loaded or when the item has no `account`. A
`recovered` item keeps the `target` it last had. Entries that fail for the
same cause stay separate items. Everything else keeps working, so the kind is
`degraded`. The item clears once the model loads: after a restart, after a
config reload, or when the login the model waits on changes, which needs no
config reload. When a model it names still fails to load under another item,
because its cause changed for example, the old item is dropped and not shown
as `recovered`. The cause tokens are `login_not_stored`, `logins_unreadable`
(the file with the stored logins could not be read), `no_account_id` (the
login has no ChatGPT account id recorded), `env_not_set`,
`secret_file_unreadable`, `aws_credentials_unavailable` and `other` (the
reason is in routectl's log). When the login itself is why the models did not
load and no model on that login loaded, a failing token refresh on it is named
in this item's `raw_token` rather than listed on its own.

The item is the running daemon's state, while `routectl doctor`'s own
credential checks read the shell it runs in, so a variable set only in that
shell reads as resolved there while the item stays.

A repaired `credentials.json` is read again without a restart. Corrected
permissions alone are not noticed. If routectl has not read the file since it
started, restart it or send `SIGHUP` after the correction. If it has, send
`SIGHUP`: the advice stays until the file is read again. Do not restart it
then, because a login renewed meanwhile may not be saved yet.

If the file with the stored logins cannot be repaired, move
`credentials.json` in the config folder (`$XDG_CONFIG_HOME/routectl`, else
`~/.config/routectl`) aside and log in again; the models load without a
restart. While the file is damaged, `routectl login` and `routectl logout`
refuse and leave it unchanged. This has two costs. Every login stored in the
old file must be made again. The moved file still holds secrets, so keep its
private permissions (mode 0600 on Unix) and delete it once the new logins
work.

A breaker's condition holds from the trip until a request succeeds through
it. Once its window lapses with no success, the route (or `provider_failing`)
item stays listed as `active` and `degraded`, with the same key, its age from
the first opening, and its cause ending ", retrying on the next request" (a
`provider_failing` item says so only when every route it names is retrying);
it counts in `degraded` and moves the verdict like any other active item. A
failed retry keeps it the same item with the same `since_ms`. So a tripped
lane that gets no further traffic stays listed until a request succeeds or
the daemon restarts. The one exception: with the breaker turned off
(`circuit_failures = 0`), a circuit left open by an earlier trip or an
upstream reset closes when its retry fails, and its item is then
`recovered`. A recovered breaker item keeps the cause it was last listed
with, age included, without the retrying words.

A condition that clears stays listed as `recovered` for 60 minutes after the
first read that saw it gone, and is listed `active` again if it returns. An
item listed `active` keeps the `since_ms` it was first listed with for as long
as it stays listed. A
condition named by a worse item, as above, has not cleared: it is not
listed as `recovered`, and is listed `active` again if the worse item
clears while it still holds.
This memory lives in the daemon process only and is reconciled on reads, so
a restart forgets it and a condition that comes and goes between two reads
is never listed.

Schema 1 is additive: a new kind, token or field does not bump
`schema_version`, so a client must accept kinds it does not know. Removing
a field or token, or changing what one means, bumps it.

#### Model rows on `/status/models`

The running daemon's `/status/models` panel (schema 3, also under
`panels.models` on the `/status` aggregate) has one row per
learned lane the served config dispatches to: a `[providers]` entry and the
upstream model id it sends, the key the learned capability store and
`routectl capability purge` use. It is read from memory only: no usage
database read and no doctor gather.

- `started_ms`: when the daemon started; every `transit` count is since then
  and resets on restart.
- `learning_enabled`: the served config's `[capability] enabled`. It
  follows the config the daemon serves, so a reload that flips the switch
  shows on the next read. While it is false the learned cells below still
  report what is stored, but routing does not use those entries and nothing
  updates them.
- `rows`: rows with a problem (a `state` other than `ok`, or a
  `cause_key`) first, then by `lane`. Each row carries:
  - `lane` (`provider#upstream`), `provider` and `upstream`. For an entry
    that uses its own credential, `provider` and `upstream` equal the usage
    ledger's columns for a request served on the lane. An entry that
    forwards the client's credential is the exception: the ledger records
    the client's requested model as `upstream`, while the lane carries the
    configured one.
  - `nicknames`: the `[models]` keys that dispatch to the lane, sorted. Two
    nicknames on one entry and upstream share one row; a pooled model has
    one row per pool member entry.
  - `account` (null for a forwarded credential) and `login_label` (null
    unless the credential is a labeled `oauth://` login).
  - `state`, closed: `ok`, `credential_unusable`, `account_parked`,
    `breaker_open`, `breaker_retrying` or `rate_limited`. All but
    `breaker_retrying` are the same tokens as `/status/health`
    `eligibility.reason`; `breaker_retrying` is a lane whose breaker window
    has lapsed with no request succeeding since it opened, so the next
    request (or the one already in flight) retries it. It never reads `ok`
    until a request succeeds. With several nicknames on the lane it is the
    worst of their targets, ranked `credential_unusable`, `account_parked`,
    `breaker_open`, `breaker_retrying`, `rate_limited`, `ok`. `since_ms` is
    when it began, where known (an unusable login's first mark; for both
    breaker states the breaker's first opening, which a failed retry does
    not move), else null.
  - `cause_key`: the `key` of the `/status/attention` item that names the
    lane's problem, so rows with one cause (for example every route of one
    failing `provider_failing` entry) share one key; null when no item names
    it.
  - `refusals`: every learned negative the lane shows, each with
    `capability`, `verdict`, `action` and `value` (null when the verdict
    writes none). It includes unconfirmed suspicions that route nothing
    (action `none`); the matching `capabilities` cell's `evidence` tells
    them apart from refusals with routing authority. `capabilities`: every
    capability cell `routectl doctor`'s matrix shows for the lane, with
    `verdict`, `supported`, `source`, `layer`, `action` and `evidence` (the
    matrix's own token: `pending`, `advisory`, `authoritative` or
    `verified` for a learned cell, otherwise null), `label` (the
    capability's plain-language name, for example `Output limit`;
    `capability` stays the technical key), `refusal_effect`, `restricted`, and
    `ceiling` / `ceiling_usable` as on the matrix cell. Both are resolved the
    way dispatch resolves them, so an override that outranks a learned
    negative removes it from `refusals`.
  - `refusal_effect`, on each `capabilities` cell: what the learned refusal
    that decides the cell normally does to a request that carries the
    capability. `removed` or `changed`: routectl leaves it out, or sends
    another value, before sending, and the lane keeps its place. `may_move`:
    the lane is tried after the others in its chain. For web search that is
    a request that requires it or offers nothing else; one that offers other
    tools too keeps its place and goes out without the search. `due`: the
    refusal, of whatever kind, is due for a re-test and no request holds that
    re-test now. It does not say what the next request does. It is null when no
    learned refusal acts or is due (learning off, a suspicion), while a request
    holds the re-test, when the nicknames on the lane differ, and, for an acting
    refusal, when the request goes out as asked or is repaired only after a
    rejection and when requests on the lane do not get what `action` names. Examples of the last: a
    capability the lane is never sent, such as web search, an advisor tool or a
    beta flag on an `openai-chat` entry (the lane normally
    keeps its place and serves the request without it); a tool type routectl has no rule for, on an entry that
    is not sent every client's form of it; a beta flag
    on an entry that uses the client's own credential, a beta flag the entry
    adds back, and replayed reasoning, which is left out although its `action`
    reads `route_away`. On the dashboard's Models tab the note under a
    `Refused` row reads `Normally removed before sending`, `Normally changed
    before sending`, `May use fallback when requested` or `Due for a re-test`,
    and null shows no note. An output limit keeps its own note until it is due.
  - `restricted`, on each `capabilities` cell: whether a refusal routectl
    learned, or an `unsupported` override you set, restricts the capability for
    at least one nickname on the lane. True when the lane is dropped or tried
    later for a request that carries the capability, or when the capability is
    left out or changed before sending. Shipped defaults are not counted: a beta
    flag that only the shipped seed withholds reads false, also while a
    suspicion, or a refusal not in use because learning is off, is stored for
    it. The same flag reads true when an `unsupported` override repeats the
    default or a learned refusal of it acts. Also false for a beta flag the
    model's format cannot carry, a suspicion, a refusal due for a re-test, a
    repair made only after a rejection, a learned entry while learning is off,
    and a rule that requests on this lane never meet. Two cases also read
    false although some requests are affected: an `unsupported` freeform tool
    on a lane that leaves the tool out, which is dropped only while another
    target of the chain is sent the tool, and a beta flag that an override or a
    learned refusal withholds and routectl can add back. The dashboard's Models
    list shows `Restrictions` on a model with such a cell on any lane, beside
    its state. The shipped defaults are listed in the model's detail pane, as
    `Withheld by default`, and in `routectl doctor`'s capability matrix.
  - `transit`: `checked` (responses the wire check compared), `changed`
    (those with at least one changed field) and `top_paths` (`path` and
    `count`: the 16 most changed paths, most first, then one `other` entry
    summing the rest). Each lane tracks at most 64 paths; a path that took
    a slot from a rarer one counts only the changes since, which `other`
    carries the rest of. `checked` 0 means unmeasured.

#### Problems and known limits on `/status/problems`

The running daemon's `/status/problems` panel (schema 1) lists what routectl
itself got wrong since it started, and what the provider formats have no place
for. It is not part of the `/status` aggregate. It is read from memory only:
a config reload keeps it, a restart starts over.

The dashboard's Doctor tab shows this list and can fill in a bug report from a
row; see [Report a problem routectl listed itself](TROUBLESHOOTING.md#report-a-problem-routectl-listed-itself).

- `version`, `os`, `arch` and `started_ms`: the routectl version, the system it
  runs on and when the daemon started.
- `problems`, newest first. `kind` is one of:
  - `internal_error`: the request ended in an error of routectl's own;
  - `reply_unreadable`: routectl could not read a provider's reply, whole or
    streamed. Every such reply counts, also when another target then answered
    the request. A connection that broke off does not count, unless the stream
    closed right after a part routectl could not read;
  - `reply_not_rendered`: the reply was good and routectl could not write it in
    the client's format;
  - `unexplained_change/<request or response>/<class>`: the wire check found a
    difference no edit accounts for. `paths` holds up to eight of its places
    (see below). The wire check compares a sample of the requests, so this one
    is a sample too.
- `known_limits`, newest first. `kind` is `<format>/<class>`, the same words as
  the usage row's `extra.translation_kinds.dropped`.
- `kinds_dropped`: rows given up since the start because 64 were kept already.
  The known limit seen longest ago goes first, a problem only when no known
  limit is left.
- `outline_failures`: requests since the start whose body could not be
  outlined, because it was nested too deep, held too many values or did not
  parse.

A provider's outages, refusals, rate limits and cut streams are not listed, and
neither are refused requests, token counts or probes. A cut stream is listed
after all when it closed right after a part routectl could not read. A client
that leaves is not listed for leaving, but a reply routectl could not read
before that still is. An attempt that failed before another target answered is
listed only when routectl could not read its reply; what it lost or changed is
listed too.

Each row counts one kind for one `provider_format`, `client_format` and
`streamed`. `id` names the row for as long as it exists. The rest describes the
last request of the row:

- `count`: the replies for `reply_unreadable`, so one request can add more than
  one, and the requests for every other kind;
- `first_seen_ms`, `last_seen_ms`: when the first and the last of those requests
  ended;
- `model`: its upstream id when the price table shipped with routectl lists
  exactly that id, else `custom model`; null when the request was handed to
  targets of more than one model (`fell_back` is then true) or to none. A target
  that was only skipped does not count, for example one that is paused, has no
  login or lacks a capability;
- `harness`, and for Claude Code and Codex `harness_version`, from the client's
  own header: two to four groups of digits with dots between them, such as
  `2.1.341`. Any other form, a pre-release included, is null;
- `outline`: `text`, a description of a request by its form alone, and `seen_ms`,
  when that request ended. It names no content: only fixed words, counts, size
  ranges and the names of top-level settings;
- `no_outline`: null when the last request has an outline. `body_too_large` (over
  2 MiB) or `not_outlined` otherwise; `outline` is then that of an earlier
  request, or null.

`paths` names places, never values. A key shows as `*` when it is no plain name
(letters, digits, `_` and `-`, at most 32 characters, not starting with a digit
or `-`), and always below `metadata`, tags and labels, a tool call's arguments,
a tool's output, header maps, prompt variables and other members whose keys a
client, its user or a tool chooses; in a tool's or an answer's schema only the
words of JSON Schema show. Everywhere else a plain name shows as it was sent, a
member routectl does not know included, whether it came from the client or from
the provider: that name is often what explains the change. Outlines show the
plain names of top-level settings in the same way. So read the paths and the
outline before you post them anywhere.

A new kind or field does not bump `schema_version`.

### Credential pools (multiple accounts per provider)

A single OAuth provider can hold more than one credential ("seat") in
the routectl store. The default seat is the bare provider; additional
seats are named with a `#<label>` suffix. `[pools.<name>]` is how an
operator pools a few same-provider subscriptions and spreads load across
them.

**The resolution hierarchy** (stated once, referenced everywhere else in
this document):

```
alias -> model -> provider entry OR pool -> credential
```

An `[aliases]` entry resolves to a `[models.X]` nickname; the model's
`provider` value names EITHER one `[providers.X]` entry OR one
`[pools.X]` block; a provider entry names exactly ONE credential through
its `credential`; a pool names one credential per member. A pool is
therefore the only multi-account dispatch target -- a provider entry has
one credential and nothing to select between.

**Seat refs.** A config `credential` names exactly one seat:

- `oauth://anthropic` -- the DEFAULT (unlabeled) seat, and only that
  seat. It is not a set and carries no strategy.
- `oauth://anthropic#seat-b` -- one specific labeled seat.

Under config schema version 3 a bare ref quietly stood for every stored
seat of its provider. Version 4 retired that reading: reaching several
accounts is what `[pools.<name>]` is for, and each account gets its own
`[providers.X]` entry naming its own seat. See
[Version 4 makes pools explicit](#version-4-makes-pools-explicit).

**The pool block.** A pool lists the provider entries (accounts) it
groups. The members must be interchangeable seats of one upstream:

```toml
[providers.anthropic-default]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic"
auth       = "bearer"

[providers.anthropic-seat-b]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic#seat-b"
auth       = "bearer"

[pools.anthropic]
members            = ["anthropic-default", "anthropic-seat-b"]
seat_selection     = "sticky-least-loaded"   # the default; or "fill-first"
accepts_new_logins = false           # the ONLY thing that grows a pool

[models.anthropic-sonnet]
provider = "anthropic"               # the POOL, so dispatch spreads across both accounts
upstream = "claude-sonnet-5-6"
```

| Key | Meaning |
|---|---|
| `members` | `[providers]` table keys, required and non-empty, at most 32. Every member must exist, all must share format, destination, auth, OAuth vendor and cloak settings (see "What pool members share" below), a provider entry belongs to at most one pool, and a pool lists each member once (a repeated member is refused, naming the pool and the member). This release's members are OAuth accounts. |
| `seat_selection` | How dispatch picks among the members for one request. Documented per strategy below. Set on the POOL, because the strategy is a property of the SET, not of one transport. |
| `accepts_new_logins` | Whether a future `routectl login` for this family may propose joining the new account to this pool. `false` (the default) pins the membership list, so only an explicit config edit grows it. There is no wildcard member token. |
| `circuit_failures`, `circuit_cooldown_ms`, `rpm_limit`, `request_timeout_ms`, `stream_first_byte_timeout_ms` | Tuning every member inherits. See "Pool tuning keys" below. |

**What pool members share.** Every member must agree with the pool's
first member on:

- `format`;
- the destination: the `base_url`, compared after parsing (scheme and host
  case do not matter) and without trailing `/`, or
  for a `cloud` entry the cloud and its region;
- `auth`;
- the OAuth vendor of `credential` (`oauth://anthropic` and
  `oauth://anthropic#seat-b` share the vendor `anthropic`; the label is
  per seat);
- `cloak_mode` and `cloak_strict_mode`, where an unset key equals its
  default (`auto` and `false`).

A member that differs gets one error per differing setting, naming the
pool, the two members and the setting, never its value. Per-seat
tuning (`rpm_limit`, `circuit_failures`, `circuit_cooldown_ms`,
`request_timeout_ms`, `stream_first_byte_timeout_ms`) may differ. For
ordered fallback across different upstreams, use an alias chain.

**Pool tuning keys.** A pool accepts the five runtime-gate keys of
[Per-provider runtime gates](#per-provider-runtime-gates), with the same
names and meanings. Each applies to every member of the pool and to a
pooled model's own runtime slot. A member's own value wins over the
pool's, key by key, and the two timeouts fall back to `[retry]` when
neither sets them:

```
circuit_failures, circuit_cooldown_ms, rpm_limit:
    member provider > pool > default
request_timeout_ms:
    member provider > pool > [retry] > default
stream_first_byte_timeout_ms:
    [models.X] > member provider > pool > [retry] > default
```

A provider entry that is not a member of the pool never reads it. A
pool `circuit_failures = 0` turns the breaker off for every member that
sets no value of its own; a member's own `0` turns it off for that seat
alone.

```toml
[pools.anthropic]
members          = ["anthropic-default", "anthropic-seat-b"]
circuit_failures = 3        # every seat trips after 3 failures...

[providers.anthropic-seat-b]
format           = "anthropic-messages"
base_url         = "https://api.anthropic.com"
credential       = "oauth://anthropic#seat-b"
auth             = "bearer"
circuit_failures = 5        # ...except seat-b, whose own value wins
```

A pool name must not collide with a `[providers]` key or a `[models]`
nickname -- `config check`, the `serve` gate, and the hot-reload gate all
reject that, along with members that do not share the settings below, an unknown member, a member
claimed by two pools, and an empty member list. They also reject a pool
member with no credential reference or one that does not parse (every
member must authenticate with an `oauth://` reference), and a member
carrying a managed credential outside the lane that credential is
accepted on. A member whose credential reads but whose provider cannot
be built from its entry (for example a Codex login with no stored
account id) refuses the config too: `serve` refuses to start, a hot
reload is rejected, and `config check` reports it, because check runs
the same member build offline (it reads the stored credentials as they
are and never refreshes or writes one, adopts an existing installation
id without creating a missing one, and reads the ChatGPT cookie jar
without writing it back). Each refusal names the
pool, the member and the rule, never a credential value or path. A rejected
hot reload leaves the running router serving the previous config. A
member that is only logged out or whose credential cannot be read is
not refused; see "Pool seats are kept" below.

**Naming convention.** `routectl login` derives names the same way every
time, so a name it generated is recognized on the next login: the POOL
takes the plain family name (`anthropic`), and each account entry takes a
suffixed one -- `<family>-default` for the default seat,
`<family>-<label>` for a labelled seat. A generated name that collides
with an unrelated existing entry is refused rather than resolved by
guesswork.

**Registering seats.** `routectl login`, `routectl refresh` and
`routectl logout` take an optional `--label`. Without it, each targets the
default account, which the config calls the default seat. `routectl whoami`
takes no label and lists every stored account:

```bash
# Default seat.
routectl login anthropic

# Add a second, independent seat. Does NOT overwrite the default.
routectl login anthropic --label seat-b

# Refresh / log out one named seat only.
routectl refresh anthropic --label seat-b
routectl logout  anthropic --label seat-b   # leaves the default intact

# A bare logout removes ONLY the default seat, leaving labeled seats.
routectl logout anthropic
```

`routectl login` names the provider entry it offers after the label
(`<family>-<label>`), so for that offer a label is made of ASCII letters,
digits, `-` and `_`, and is not `default` (that names the unlabeled
seat). A seat an existing entry's `oauth://` reference already names
needs no new entry, so its label is not checked. When `routectl login`
would offer to edit a config file, it checks the label against that file
before the login starts, and refuses a label that breaks this rule with
nothing stored. With no config file, or one it would not edit
(unreadable, not UTF-8, a missing or unsupported `version` or a removed
key, a parse error, or a validation error), the check does not run and
the login proceeds as before.

Each seat carries its own credential and its own stable per-credential
identity (the openai-responses `session-id` is minted per seat), so
seats refresh and rotate independently. `routectl whoami` lists every
stored seat grouped under its provider -- the default renders as
`<provider> (default)`, labeled seats as `<provider>#<label>` -- each
with its own expiry.

Seats are NOT declared in this file. They live in the credential store
(`credentials.json`), and the only way to add one is to log in:
`routectl login <provider> --label <name>`. The config's `credential`
selects among the seats already stored; it never creates one. What the
login DOES do to this file is offer the provider entry (and, on a first
login for the family, the pool) that consumes the new seat -- printed
before anything is written, applied on confirmation or with `--yes`,
skipped entirely when there is no config file to edit or the file fails
the validation `config check` runs (the errors are printed instead). A
pool without `accepts_new_logins = true` is never grown that way. A login
that joins a pool copies the `cloak_mode` and `cloak_strict_mode` keys its
first listed member sets onto the new entry, and the printed entry shows
them; a key that member leaves unset stays unset, so no default is
written as an override. `routectl
config check` and `routectl doctor` both report each pool -- its members
and the seat each names, its strategy, whether it accepts new logins, and
any member the credential store holds no seat for -- plus one line per
provider entry no pool claims.

**Pool seats are kept.** A member whose credential cannot be read when
the router is built (a seat that is not logged in, or a credential that
cannot be read or refreshed) stays in the pool as an unusable seat
instead of being dropped. Its account is marked unusable with a cause
(`not_logged_in` for a missing login, `unreadable` otherwise), dispatch
walks past it without dialing it, and a config reload that still cannot
read it keeps the mark and the time it was first set. A daemon whose
every seat is unusable starts normally and answers each request, on all
three ingresses and on `count_tokens`, with HTTP 503 and `error.type`
`credential_unusable`, with no `Retry-After` (no recovery time is
known). When an unusable seat shares the chain with a parked one, the
refusal stays `credential_unusable` and carries the park's wait.

**A login outside a pool.** A model whose `provider` is a single entry on an
`oauth://` login follows the same rule when that login is not stored
(`not_logged_in`) or when `credentials.json` cannot be read (`unreadable`):
from the start, after a config reload and after a credentials reload, for
every provider, its account is unusable and a request goes on to the next
target. Finding this out sends nothing to the provider. A login that is
stored but expired is not reported; its next request renews it.

**Live recovery after re-login.** `routectl login <provider> --label
<name>` readmits an unusable seat with no restart, whether it was
unusable at startup or became unusable later. The daemon watches the
credential store, and a reload that sees the seat's stored record added
or changed acts on it at once. A seat that was built and later found
unusable (for example a refused refresh token) is readmitted in place:
its mark is cleared and the router is not rebuilt. A seat kept as an
unusable placeholder at build (never logged in, or a stored credential
that could not be read or refreshed) has nothing to dial, so the reload
rebuilds the router for it even when the set of stored seats is
unchanged; every other seat keeps its breaker, rate and park state
across that rebuild, and a seat still not logged in keeps its mark.
routectl's own token refresh writes the rotated record and then updates
its in-memory copy to match, so the reload that write triggers sees no
changed seat and does not rebuild for a seat that was built. The watch
starts late in the startup, after a possible upgrade of the usage database;
routectl reads the credential store once more at that moment, so a login
or logout made while it was starting takes effect too. A credential store
that is missing at that moment changes nothing.

A login whose token is due for a refresh that fails at startup is built as
usual while that token has at least 10 seconds left. An Anthropic or Codex
seat kept as a placeholder because its token had expired and could not be
refreshed at startup, for instance on a machine that starts before its
network is up, comes back on its own: once the
[background refresh](#background-refresh-of-managed-logins) has renewed the
token, the reload that write triggers rebuilds the router for it. When the
renewed login could not be saved, routectl rebuilds the router for it at once,
without that reload. While the
token stays usable this is tried once, not at every reload; if that rebuild
fails, the log says why, and a config reload (`SIGHUP` runs one) or a new
login tries again. It leaves every other pool login as it is, but reads
`env://` and `file://` keys again, so a model whose key cannot be read at
that moment is dropped until the next config reload. A new token that is already
due for a refresh does not trigger it. The reload needs the file watch:
when the watch could not be set up (a WARN at startup says so), send
`SIGHUP` or restart. Do not restart while "Needs attention" lists a renewed
login that is not saved: a restart can lose it.

The background refresh covers no other provider, so an xAI or Antigravity
seat kept as a placeholder for this reason does not come back on its own,
unless a request that was already running renews its token.
Once the login server can be reached again, send `SIGHUP`
(`kill -HUP <routectl-pid>`) or restart routectl; either tries the refresh
again. `SIGHUP` leaves running requests alone, while a restart may cut them
off. A new login works too.

**Seat selection.** `seat_selection` takes effect only when a pool
resolves to more than one usable member; with one member there is nothing
to choose between and every strategy behaves identically:

- `fill-first` -- drain one seat before advancing to the
  next. The drain IS this strategy's contract, not a
  rough edge on it: holding one seat keeps that seat's prompt cache warm,
  and running it down until the upstream refuses is the price of the
  locality. Pace placement deliberately does NOT apply here --
  choosing `fill-first` is choosing that trade, and overriding it would
  override a stated preference. An operator who wants usage-aware
  spreading leaves the key out.
- `sticky-least-loaded` (default) -- the ONLY strategy pace placement and
  the session-affinity layer apply to. Pin each conversation to one seat
  so its warm prompt cache is preserved, while balancing NEW conversations
  across seats. A conversation's first request picks a healthy seat
  (preferring seats with a closed breaker, then the best standing by
  account usage, then the most RPM headroom, with a deterministic
  tiebreak so a burst of new conversations does not herd onto one seat;
  see [pace placement](#pace-placement-on-seat-pools)); every
  later request for that conversation routes back to the same seat. If
  that seat is later out for 5 minutes or more (unusable credential, or a
  park or open breaker with that much left), the conversation is re-placed
  on the best eligible sibling, every time this happens (see
  [pace placement](#pace-placement-on-seat-pools)); a shorter refusal
  keeps it where it is, and a recovered seat does not pull it back. Requires an inbound per-conversation key
  (the `x-claude-code-session-id` header Claude Code sends, or body
  `metadata.session_id`), or the key routectl derives from the
  conversation's opening when the harness sends none (see
  [conversation id sent upstream](#conversation-id-sent-upstream)). A request without one mints no pin, since there
  is nothing to pin under; it is still placed by account usage, because
  only a warm prompt cache outranks it and a keyless request has none.
  With no eligible seat freshly read, or on a pool with no OAuth
  accounts, it keeps the `fill-first` walk. The per-request seat decision is not
  persisted, and only partially logged: a DEBUG line marks a birth pick
  and a repin (with its `trigger` reason), while a sticky stay, a pick deferred for lack of
  a healthy seat, and the keyless fall-through emit no selection line of
  their own. The usage ledger's
  `selection_decision` column is write-stopped (retained in the schema,
  NULL for every row written by this version onward).

These strategies are applied at dispatch time -- `fill-first` always
starts from seat 0 (fixed priority order), and
`sticky-least-loaded` leads with the conversation's home seat (the rest
of the pool follows in fill-first order as fallback). Seat selection is
a best-effort ordering hint: the per-seat rate-limit gate and the
fallback chain remain authoritative. An empty or whitespace-only
`--label` is rejected with a clear error, matching the
`oauth://<provider>#<label>` ref parser's rule.

### Version 4 makes pools explicit

Config schema version 4 makes `[pools.<name>]` blocks the ONLY multi-seat
shape. Under version 3 a bare `oauth://<provider>` ref quietly stood for
EVERY stored seat of that provider; under version 4 and later it means
the DEFAULT SEAT alone, and `#<label>` remains the single-seat pin. A
version 3 file is refused like any older file (see
[Config schema version](#config-schema-version-version)).

When writing the new file, give each stored seat you dispatched through
its own `[providers.X]` entry (`<family>-<label>`, carrying
`oauth://<family>#<label>`), list those entries in a `[pools.<name>]`
block that carries the `seat_selection` the provider entry used to, and
point each `[models.X] provider` that should spread across the seats at
the POOL (see the pool block above). `routectl login <provider> --label
<name>` offers the entry and, on a first login for the family, the pool,
so logging in again per seat after `routectl init` writes the same
shape. A model left on a single entry's bare ref reaches the default seat
alone.

### Header pack ("look like claude-code")

You do not need to configure this for the managed Anthropic login. An entry
whose credential is `oauth://anthropic` on `https://api.anthropic.com`
already sends routectl's built-in Claude Code identity headers on every
request. The values come from `crates/routectl-core/src/identity/anthropic.rs`:

| Header | Value |
|---|---|
| `User-Agent` | `claude-cli/2.1.341 (external, cli)` |
| `x-app` | `cli` |
| `x-stainless-lang` | `js` |
| `x-stainless-runtime` | `node` |
| `x-stainless-runtime-version` | `v26.12.1` |
| `x-stainless-package-version` | `0.128.0` |
| `x-stainless-timeout` | `600` |
| `x-stainless-retry-count` | `0` |
| `x-stainless-arch` | from the machine routectl runs on (`x64`, `arm64`) |
| `x-stainless-os` | from the machine routectl runs on (`Linux`, `MacOS`, `Windows`) |
| `x-claude-code-session-id` | a stable session id routectl keeps for the login, not the client's |
| `x-client-request-id` | a new id for each request |

routectl does not send `anthropic-dangerous-direct-browser-access` with a
managed login.

Set `header_extras` on the entry only to replace one of these values on
purpose. A key you set there replaces the built-in value of the same name,
so a copied block of fixed values would, for example, report `x64` and
`Linux` from an arm64 Mac. To replace one value, write a sub-table in
`config.toml` (a multi-line inline table, `{ ... }` spanning lines, is not
legal TOML):

```toml
[providers.anthropic-default.header_extras]
"x-stainless-timeout" = "900"
```

`anthropic-beta` is the exception: it is a list, so a value you set is
added to the others, not swapped for them. routectl combines the values
from the client's request, the provider entry and the model entry; see
[Worked example: three-source `anthropic-beta` compose](#worked-example-three-source-anthropic-beta-compose).

### What works, what doesn't

| Capability | Status | Note |
|---|---|---|
| `/v1/messages` (sync + streaming) | works | full forward + headers union |
| `/v1/messages/count_tokens` | works | sent to the first target in the chain that can count tokens (Anthropic-family targets only). It moves to the next such target when one cannot count, answers 501, times out, sends a reply routectl refuses, or has a managed login that cannot be used right now. A 429, a 5xx or a network failure, a reply cut off before its end included, is returned and does not move on |
| `/v1/models` (`CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1`) | works | glob alias keys and `default` skipped |
| OAuth refresh on 401 | works | an upstream 401 is retried with the current token when the rejected one was replaced meanwhile, or with a newer login from the credentials file, and only otherwise after one refresh per login and request; a login with no refresh token that the upstream names invalid is set aside instead; the background seat driver also refreshes a due login; when the refresh fails for a passing reason (no connection, a timeout, a 5xx) the next login or model answers and the login stays in service; a refused refresh token names the seat in its error and needs a fresh login of that seat (`routectl login anthropic --label <label>`, or `routectl login anthropic` for the default seat) |
| `WebSearch` tool on Bedrock | learned per provider | not checked against Bedrock for this release. When a Bedrock provider rejects claude-code's `web_search_<v>` tool, the router learns the rejection after the first miss for that provider and model and tries it last for later requests that only search. A search offered beside other tools is left out there instead. Optionally declare `unsupported = ["web_search"]` under `[capability.overrides.<bedrock-provider>]` to skip even that first miss (see "Per-provider capability filter" above) |
| Tool use + streaming | works | end-to-end SSE, multi-turn |
| Subagent / agent-team dispatch | works | a subagent request that arrives on `/v1/messages` is routed like any other. Whether every subagent call uses that route is the client's behavior and was not checked for this release |
| `claude.ai` Routines / `RemoteTrigger` / `PushNotification` / `ShareOnboardingGuide` | not seen by routectl | observed to go to `claude.ai` directly; client behavior, not checked for this release |
| `WebFetch` / `WebSearch` model-side calls | not seen by routectl | observed to go from claude-code directly to the URL or its search provider; client behavior, not checked for this release |

### Recommended env vars (claude-code side)

| Env var | Value | Why |
|---|---|---|
| `ANTHROPIC_BASE_URL` | `http://127.0.0.1:8787` | route to routectl. `127.0.0.1:8787` is the default address; use your own if the config sets `[server] host` or `port` |
| `ANTHROPIC_API_KEY` | `placeholder` | claude-code sends it as `x-api-key`. routectl does not send it upstream; the provider entry's own `credential` is used. Any value works unless `[server.auth] tokens` is set, in which case use one of those tokens |
| `CLAUDE_CODE_ATTRIBUTION_HEADER` | `0` (optional) | omits the attribution block, which carries the client version and a prompt fingerprint, from the start of the system prompt |
| `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS` | unset | set to `1` only when an upstream rejects a request over a pre-release `anthropic-beta` value; it strips those headers and the body fields that pair with them |
| `ENABLE_TOOL_SEARCH` | unset (optional) | controls claude-code's MCP tool search |

What the last three variables do is claude-code's behavior, taken from its
[environment variables reference](https://code.claude.com/docs/en/env-vars)
(read 2026-12-05). They were not checked against a client for this release.

## ChatGPT / Codex provider

routectl can route to OpenAI's Responses API on the ChatGPT subscription
backend (`https://chatgpt.com/backend-api/codex`) using a ChatGPT OAuth
bearer JWT. The entry is `format = "openai-responses"` with a `base_url`
on `chatgpt.com` and `auth = "bearer"`; the destination selects the
ChatGPT request dialect. Two ways to supply the bearer: routectl-managed
OAuth (recommended) or a static bearer you manage yourself.

### routectl-managed OAuth for Codex (recommended)

Run `routectl login codex` once. routectl starts a local callback server
on port 1455, or on port 1457 when 1455 is in use (the codex public PKCE
client registers fixed redirect URIs against those ports), opens the browser to OpenAI's auth flow, exchanges
the authorization code for an access + refresh token pair, and persists
them to `~/.config/routectl/credentials.json` (atomic write, mode 0600
on Unix; same hygiene as the `file://` secret-ref path). Windows has no
mode check: the file relies on the user-profile directory ACL to stay
owner-only.

The login flow is browser-only -- `routectl login codex --print-url`
is rejected, because the OpenAI auth flow has no headless paste-back
landing page. Over SSH, forward both 1455 and 1457 to the machine running
routectl, or make sure 1455 is free there before you start, and use the
default browser flow.

The login then OFFERS the config change that consumes the new seat and
writes it on confirmation (`--yes` skips the prompt, never the printed
delta), so the block below usually lands without hand-editing:

```toml
[providers.codex-default]
format     = "openai-responses"
base_url   = "https://chatgpt.com/backend-api/codex"
credential = "oauth://codex"
auth       = "bearer"
# account_id_ref omitted: routectl reads `chatgpt_account_id` off the
# OAuth-session JWT and injects it as the `ChatGPT-Account-Id` header.

[pools.codex]
members = ["codex-default"]
accepts_new_logins = true
```

The entry takes the `-default` suffix because the plain family name
`codex` is the POOL's; `accepts_new_logins = true` on a pool this login
created is what lets `routectl login codex --label <name>` offer to join
a second ChatGPT account later. Declining writes nothing and exits 0 --
paste the block by hand instead.

The `oauth://codex` ref resolves at request time against the credentials
store; rotation is picked up live without restarting routectl. When the
upstream marks the refresh token expired, reused, or invalidated,
routectl surfaces a "refresh token for `codex` expired or revoked" error
naming the seat (`codex#<label>` for a labeled one) -- run
`routectl login codex`, with `--label <label>` for a labeled seat, and
traffic resumes.

### Static bearer

For operators who already manage the JWT externally, point routectl
at the file or env var and supply the account UUID explicitly:

```toml
[providers.codex-static]
format         = "openai-responses"
base_url       = "https://chatgpt.com/backend-api/codex"
credential     = "env://OPENAI_JWT"
auth           = "bearer"
account_id_ref = "env://OPENAI_ACCOUNT_ID"
```

`account_id_ref` is REQUIRED on this path -- there is no OAuth session
for routectl to derive the UUID from. `env://` and `file://` refs work
for both fields. routectl never refreshes a
static bearer; rotation is the operator's job.

`config check`, `serve` startup, and hot reload all enforce the
`account_id_ref` rule without reading either secret: an entry on the
Codex host with a static bearer and no `account_id_ref` is refused, and
so is an `account_id_ref` on any other `openai-responses` entry (another
host, or the AWS `cloud`) and on any other format. That rule itself reads no secret. Once the
config has no errors, `config check` then resolves `env://` and
`file://` refs locally and reports an env var that is unset or a file
that is missing as a warning.

### `codex_version` (client-identity override)

The ChatGPT backend rejects a session whose HTTP client identity drifts
from what a real codex CLI install emits, so routectl mimics a specific
codex CLI version on the wire. That version is baked into the binary (the
codex CLI version this build was cut against); `codex_version` overrides it
without rebuilding, so an operator can track a newer upstream codex release
the moment it lands rather than waiting for a routectl release. The
[support policy](SUPPORT.md#client-versions) says what a version that has
fallen behind looks like.

```toml
[providers.codex-default]
format        = "openai-responses"
base_url      = "https://chatgpt.com/backend-api/codex"
credential    = "oauth://codex"
auth          = "bearer"
# codex_version = "0.180.0"   # default: the version pinned into this build
```

- **Default is the pinned version.** Omit the knob and routectl uses its
  baked-in default (the codex CLI version this build was cut against). The
  knob is only for tracking a version newer than the pin.
- **Only the managed codex login presents it.** The codex identity (the
  `User-Agent` default, `originator`, residency, `version`, session,
  installation, thread, request and window ids) is sent only by a provider
  whose `credential` is `oauth://codex[#label]` with a `base_url` on
  `chatgpt.com` (see [Client identity](#rules-an-entry-must-meet)). An
  entry on another host, an AWS `cloud` entry, or a `chatgpt.com` entry
  with an `env://` / `file://` token sends none of it; set `user_agent` or
  `header_extras` there if the upstream needs them.
- **One derivation point.** The value flows into every codex fingerprint
  surface together -- the outbound `User-Agent`, the `version` identity
  header, and the OAuth token-refresh `User-Agent` -- so they can never
  drift from each other.
- **The region comes from the login.** `x-openai-internal-codex-residency`
  carries the region the login's access token names: its data region, or its
  compute region when it names no data region. A login that names none sends
  no such header, and neither does one whose region is not 1 to 64 ASCII
  letters, digits, `-` or `_`. This holds for requests, usage readings and
  token renewals; a new sign-in has no token yet and sends none. On requests
  a `header_extras` entry for the header replaces the value.
- **Restart-required.** `codex_version` is classified restart-required:
  a hot config reload does NOT change the running process's identity. The
  reload logs a "requires a daemon restart to take effect" warning and
  keeps serving the boot value until the daemon restarts.
- **Divergent values are an error.** If two `openai-responses` providers
  set DIFFERENT `codex_version` values, config load fails fast -- the
  process claims one codex identity, so a silent winner is forbidden.
  Providers that omit the knob inherit the resolved value.
- **Used verbatim, never sanitized** -- a transformed value is a different
  fingerprint than the operator asked for. The value must be bounded,
  header-legal ASCII with no whitespace or control bytes. An illegal value
  fails config validation and the serve / `routectl test` load aborts with a
  precise error (it is never silently sanitized). Only the unvalidated
  diagnostic path (`provider probe` / `doctor`, which skips config
  validation) degrades a stray illegal value to the pinned default with a
  warning rather than crashing the diagnostic.
- Overriding `version` or `user-agent` through `header_extras` still wins
  the merge, but doing so on a `chatgpt.com` provider with a value that
  diverges from the derived identity logs a warning -- prefer
  `codex_version` to keep the fingerprint coherent.

## xAI (Grok) provider

**Under development, not ready to use.** The managed xAI login parses, is
host-contained and routes, but it has not been validated against the live
upstream for this release.

routectl can route to xAI's OpenAI-compatible API (`https://api.x.ai/v1`) using
an xAI OAuth bearer. The credential is managed the same way as the Codex flow --
PKCE, local callback server, credentials persisted to
`~/.config/routectl/credentials.json`.

### routectl-managed OAuth for xAI

Run `routectl login xai` once. routectl spawns a local callback server on port
**56121** -- the only redirect URI xAI registers for the public PKCE client
(`http://127.0.0.1:56121/callback`, literal `127.0.0.1`, not `localhost`). The
browser opens to xAI's consent flow; on return the authorization code is
exchanged for an access + refresh token pair.

**Port note.** 56121 is the sole registered port. Unlike the codex flow, there is
no secondary fallback port. If 56121 is busy on your machine, the login will fail
with a clear bind-error rather than silently binding an unregistered port and
confusing xAI's redirect validation.

The login then OFFERS this config change and writes it on confirmation
(`--yes` skips the prompt, never the printed delta):

```toml
[providers.xai-default]
format     = "openai-chat"
base_url   = "https://api.x.ai/v1"
credential = "oauth://xai"
auth       = "bearer"

[pools.xai]
members = ["xai-default"]
accepts_new_logins = true
```

The `oauth://xai` credential is sent as a bearer, so the entry writes
`auth = "bearer"`; `base_url` must be spelled out because every entry
names its destination. Declining the offer writes nothing and exits 0 --
`routectl login xai` prints exactly this block either way, so it can be
pasted by hand.

The `oauth://xai` ref resolves at request time against the credentials store;
rotation is picked up live without restarting routectl. An upstream 401 is
retried with the current token when the rejected one was replaced meanwhile, or
with a newer login from the credentials file, and only otherwise after one
refresh per login and request. When the upstream marks
the refresh token dead (`invalid_grant` on 400/401), routectl surfaces a
"refresh token for `xai` expired or revoked" error naming the seat
(`xai#<label>` for a labeled one) -- run `routectl login xai`, with
`--label <label>` for a labeled seat, and traffic resumes.

**Lazy refresh rotation.** xAI's token endpoint commonly omits `refresh_token`
on a successful refresh (it re-validates the prior token rather than issuing a
new one). routectl preserves the prior refresh token when the response body
omits it -- no operator action is needed.

The model ids below are examples. They were not checked against xAI for
this release; use the ids your account can call.

```toml
[models.grok-3]
provider = "xai"
upstream = "grok-3"

[models.grok-3-mini]
provider = "xai"
upstream = "grok-3-mini"
```
