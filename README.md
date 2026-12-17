# routectl

**Any AI tool. Any model you pay for. One local gateway that keeps them working.**

routectl is a local LLM gateway. It runs on your machine and translates, routes, retries and falls back
across the providers and accounts you set up, and it shows you what is working. Point your harness (Claude
Code, Codex, an SDK or any app that speaks the Anthropic or OpenAI API) at `127.0.0.1:8787`, and use it with
any model you configured: a Claude or ChatGPT subscription account, an API key, or a model on AWS Bedrock.
routectl holds the real credentials, so the harness needs only routectl's address and no real key.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust 1.95](https://img.shields.io/badge/Rust-1.95-orange.svg)](https://www.rust-lang.org)

## Why routectl

**Connect: any tool, any model you pay for.**

- Your harness keeps the API format it already speaks: Anthropic Messages, OpenAI Chat Completions or OpenAI
  Responses. routectl translates the request and the answer, so Claude Code can run on a ChatGPT
  subscription account, a Bedrock model or an OpenAI-compatible service.
- Streaming, tool calls and reasoning are translated between formats, and prompt caching keeps working the
  way each provider supports it. Most models need no settings. The ones that do are listed in the
  [provider notes](docs/PROVIDER-QUIRKS.md).
- A model name goes to the model you mapped it to, then to the fallbacks you listed, in order. A name you
  did not map goes to the `default` you set. routectl never chooses a model by cost or speed.

**Keep working: when a provider fails, an account runs out, or a provider changes what it accepts.**

- When a request fails, routectl retries it or sends it to the next model in a fallback chain you define.
- Several accounts of one provider work as one pool. A conversation stays on one account, so its prompt
  cache stays usable, and moves to another account when that one is unavailable. For subscription accounts,
  routectl reads how much of each usage limit is left and starts new conversations where there is room.
- routectl learns from live traffic what each model and provider accepts and adjusts later requests, so a
  change at a provider is less often a failed request or a setting you have to find.

**See and manage: one place for every provider.**

- A dashboard at `http://127.0.0.1:8787/` shows traffic for the range you pick, each subscription account's
  usage and limits, estimated cost, and which providers and models are failing and why. `routectl usage`
  sums up usage and cost, and `routectl doctor` says what needs fixing.
- `routectl login` signs in to a subscription account, and routectl stores and renews that login. API keys
  stay where you keep them: the config holds a reference to each one, never the secret.
- Local by default. routectl is one binary that listens on loopback only unless you say otherwise, and
  requests go from your machine straight to your providers. See [SECURITY.md](SECURITY.md).

Whether a provider permits using a subscription account through a tool like routectl is set by that
provider's terms. Read [Responsible use](#responsible-use) before you sign in to one.

## Install

On Linux (x86_64 or aarch64) and macOS (Apple silicon):

```bash
curl -q --proto '=https' --tlsv1.2 -fsSL https://github.com/meepolabs/routectl/releases/latest/download/install.sh | sh
```

The script downloads the binary for your platform, checks it against the release checksums, and installs it
into `~/.local/bin` without sudo. It prints which checks ran:

```
checksum: verified
signature: not checked (cosign not installed)
```

When `cosign` v3.1.3 or later is installed (v2.6.5 or later on the 2.x line), the script also checks the
release signature and prints `signature: verified with cosign`. It does not use an older cosign, because
older versions have a known flaw in that check; it says so and installs on the checksum alone. Without the
signature check, the checksum shows only that the download is intact; the signature is what ties the binary to
this project.

Set `ROUTECTL_INSTALL_DIR` to an absolute path to install somewhere else. When the folder is not on your
`PATH`, the script prints the line to add; it never edits your shell startup files. Running the script again
updates routectl; a routectl that is already running keeps its version until you restart it.

With Homebrew, on macOS or Linux:

```bash
brew install meepolabs/tap/routectl
```

Other ways to get it:

- **cargo binstall.** `cargo binstall --git https://github.com/meepolabs/routectl routectl-cli` installs
  the release binary through cargo. This path checks neither a checksum nor a signature.
- **Windows (x86_64).** Download `routectl-<version>-windows-x86_64.exe` from the
  [releases page](https://github.com/meepolabs/routectl/releases/latest). There is no installer for
  Windows.
- **From source.** With Rust 1.95: `git clone https://github.com/meepolabs/routectl`, then
  `cargo build --release` inside it. The binary is `target/release/routectl`.

The Linux binaries need glibc 2.35 or later. There is no binary for systems built on musl, such as Alpine.

The release run covers Linux x86_64 only. The Linux aarch64, macOS and Windows binaries are built and
started once to check their version; they are not part of the release run (see the
[support policy](docs/SUPPORT.md#platforms)).

Check the install:

```bash
routectl --version
```

## Get started

[Getting started](docs/GETTING-STARTED.md) goes from an installed routectl to a first answered request,
with one Anthropic API key, and ends with Claude Code answering through routectl. Each step shows what
routectl prints. The commands are:

```bash
export ANTHROPIC_API_KEY=<your-api-key>
routectl init --yes --default-model claude-sonnet-4-6
routectl doctor
routectl serve
```

## Connect a harness

[Connect a harness](docs/CONNECT-A-HARNESS.md) has the settings for each client.

| Harness | Status |
|---|---|
| Claude Code | TESTED |
| Codex | TESTED |
| opencode | SHOULD WORK |
| An SDK or another client | SHOULD WORK |

TESTED means the harness ran in routectl's release run at a named version: Claude Code 2.1.341 and Codex
0.177.1 for this release. [Tested models](docs/TESTED_MODELS.md) has the result for each provider and model,
and the two other harnesses the run uses (Hermes Agent and pi). SHOULD WORK means the client speaks the
Anthropic Messages, OpenAI Chat Completions or OpenAI Responses API, so it is expected to work, but it is not
part of the release run.
The [support policy](docs/SUPPORT.md) says what each label covers and what routectl promises.

## Set up providers

One page per setup:

- [Set up a provider with an API key](docs/SETUP-API-KEY.md): Anthropic, DeepSeek, OpenRouter or any
  OpenAI-compatible service.
- [Set up a subscription account](docs/SETUP-SUBSCRIPTION.md): a Claude or ChatGPT plan, signed in with
  `routectl login`.
- [Pool several accounts](docs/SETUP-POOL.md): two or more accounts of the same provider as one pool.
- [Set up a Bedrock provider](docs/SETUP-BEDROCK.md): models on AWS Bedrock with your AWS credentials.

Once a provider works:

- [Use your harness with a different model](docs/USE-ANOTHER-MODEL.md): send the model names your harness
  asks for to the models you set up.
- [Set up fallback](docs/SETUP-FALLBACK.md): the models routectl tries next when one fails.

And for running it day to day:

- [Run routectl in the background](docs/RUN-IN-BACKGROUND.md): as a service that starts at login.
- [See usage and cost](docs/USAGE-AND-COST.md): the dashboard and `routectl usage`.
- [Update or uninstall routectl](docs/UPDATE-AND-UNINSTALL.md): for each way of installing it.
- [Troubleshooting](docs/TROUBLESHOOTING.md): what to do when a request fails, and how to report a problem.

## How it works

![Your harness sends a request to one of three routes, each in its own API format. routectl translates
between API formats, picks a model through its fallback chain, and sends the request to one of five
providers: the Anthropic API, Claude accounts, ChatGPT accounts, OpenAI-compatible APIs or AWS
Bedrock.](docs/assets/architecture.svg)

1. Your harness sends a request to routectl in the API format it already speaks: Anthropic Messages, OpenAI
   Chat Completions or OpenAI Responses.
2. routectl looks up the model name the harness asked for. The name gives one model or a fallback chain of
   models, and each model belongs to a provider or a pool. For a pool, routectl picks an account.
3. routectl translates the request into the API format of that provider and sends it. The answer comes back
   translated into the format your harness speaks.

The design, for contributors, is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Documentation

The pages above cover first use. The reference pages:

| Page | Read it for |
|---|---|
| [Configuration reference](docs/CONFIGURATION.md) | Every config key and command: providers, models, aliases, pools, retry, logins |
| [Provider notes](docs/PROVIDER-QUIRKS.md) | Settings that a specific provider or model needs |
| [Logging](docs/LOGGING.md) | Log levels, how to follow one request, and what is never logged |
| [Tested models](docs/TESTED_MODELS.md) | The models and harnesses the release run covered |
| [Support policy](docs/SUPPORT.md) | What is tested, what can change between releases, and where to report a problem |
| [ROADMAP.md](ROADMAP.md) and [CHANGELOG.md](CHANGELOG.md) | Where the project is going, and what changed |

[docs/README.md](docs/README.md) lists every page, including the ones for contributors.

Gemini and xAI (Grok) subscription accounts and Remote Control for Claude Code are under development, not ready to use
(see the [support policy](docs/SUPPORT.md#under-development)).

## Responsible use

routectl forwards the credentials you give it. It does not vouch for whether a particular credential may be
used in a particular way. **routectl does not support or condone usage beyond what the provider permits.**
Read the provider's terms before you send real work through routectl.

- A subscription login is for your own use on your own machine. Do not run a routectl that answers other
  people's requests with your login.
- Anthropic's documentation for the Agent SDK says: "Unless previously approved, Anthropic does not allow
  third party developers to offer claude.ai login or rate limits for their products, including agents built
  on the Claude Agent SDK." ([Agent SDK overview](https://code.claude.com/docs/en/agent-sdk/overview), read
  2026-12-05.)
- Anthropic's documentation for gateways says: "Anthropic doesn't endorse, maintain, or audit third-party
  gateway products, and doesn't support routing Claude Code to non-Claude models through any gateway."
  ([Other LLM gateways](https://code.claude.com/docs/en/llm-gateway), read 2026-12-05.)
- For Claude accounts and Anthropic API keys, read Anthropic's
  [Usage Policy](https://www.anthropic.com/legal/aup).
- For ChatGPT accounts and OpenAI API keys, read OpenAI's
  [Terms of Use](https://openai.com/policies/terms-of-use) and
  [Service Terms](https://openai.com/policies/service-terms).
- For Bedrock, the [AWS Service Terms](https://aws.amazon.com/service-terms/) and the terms of the model's
  own vendor both apply.

## Out of scope

Deliberate non-goals (see [ROADMAP.md](ROADMAP.md) for the reasons):

- Multi-user auth, SSO, TLS termination, multi-tenancy
- A web page that edits the config (the dashboard is read-only by design)
- A caching layer
- Routing decisions by cost or latency inside routectl: it exposes the numbers, and the harness decides

If you need those, use [LiteLLM](https://github.com/BerriAI/litellm) or a gateway built for a team.

## Contributing

Issues and pull requests are welcome. To report a bug, use the
[bug report form](https://github.com/meepolabs/routectl/issues/new?template=bug_report.yml). A security
problem does not go in a public issue; see [SECURITY.md](SECURITY.md).

To work on the code, start with [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) (workflow, the verification
gate, how to run the tests, and the coding conventions under "Style notes") and
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (where things live).

## License

MIT. See [LICENSE](LICENSE).
