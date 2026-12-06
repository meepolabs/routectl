# routectl

**Pool your subscription accounts, API keys and cloud models behind one local address.**

routectl is a single binary that runs on your machine. You point Claude Code, Codex or any client that
speaks the Anthropic or OpenAI API at `127.0.0.1`, and routectl sends each request to a provider you
configured. Several Claude or ChatGPT subscription accounts can work as one pool, beside API keys and
models on AWS Bedrock, in one config.

A subscription login is for your own use on your own machine, and whether a provider permits using a
subscription through a tool like routectl is set by that provider's terms. Read
[Responsible use](#responsible-use) before you sign in to an account.

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust 1.95](https://img.shields.io/badge/Rust-1.95-orange.svg)](https://www.rust-lang.org)

What it does:

- **Several accounts as one pool.** routectl keeps each conversation on one account and sends the request
  to another account in the pool when that one is unavailable.
- **Fallback between models.** A model name can map to a chain of models. When the first one fails, the
  request goes to the next.
- **Any accepted API format in, any provider out.** A harness that speaks the Anthropic Messages format
  can use an OpenAI-compatible provider, and the other way round. routectl translates the request and the
  answer.
- **Local by default.** It listens on loopback only unless you say otherwise, so other machines cannot reach
  it directly. Its config holds references to keys and logins, never the secrets themselves. See
  [SECURITY.md](SECURITY.md).
- **You can see what happened.** A dashboard at `http://127.0.0.1:8787/` shows recent requests and the state
  of each account, and `routectl usage` sums up usage and cost.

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
  Windows, and Windows is not part of the release run (see the [support policy](docs/SUPPORT.md#platforms)).
- **From source.** With Rust 1.95: `git clone https://github.com/meepolabs/routectl`, then
  `cargo build --release` inside it. The binary is `target/release/routectl`.

The Linux binaries need glibc 2.35 or later. There is no binary for systems built on musl, such as Alpine.

Check the install:

```bash
routectl --version
```

## Get started

[Getting started](docs/GETTING-STARTED.md) goes from an installed routectl to a first answered request,
with one Anthropic API key. Each step shows what routectl prints. The commands are:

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

TESTED means the harness runs in routectl's release run at a named version; the versions are in
[Tested models](docs/TESTED_MODELS.md). SHOULD WORK means the client speaks the Anthropic Messages, OpenAI
Chat Completions or OpenAI Responses API, so it is expected to work, but it is not part of the release run.
The [support policy](docs/SUPPORT.md) says what each label covers and what routectl promises.

## Set up providers

One page per setup:

- [Set up a provider with an API key](docs/SETUP-API-KEY.md): Anthropic, DeepSeek, OpenRouter or any
  OpenAI-compatible service.
- [Set up a subscription account](docs/SETUP-SUBSCRIPTION.md): a Claude or ChatGPT plan, signed in with
  `routectl login`.
- [Pool several accounts](docs/SETUP-POOL.md): two or more accounts of the same provider as one pool.
- [Set up a Bedrock provider](docs/SETUP-BEDROCK.md): models on AWS Bedrock with your AWS credentials.

And for running it day to day:

- [Run routectl in the background](docs/RUN-IN-BACKGROUND.md): as a service that starts at login.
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

Gemini subscription accounts and Remote Control for Claude Code are under development, not ready to use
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

If you need those, use [LiteLLM](https://github.com/BerriAI/litellm) or a dedicated gateway.

## Contributing

Issues and pull requests are welcome. To report a bug, use the
[bug report form](https://github.com/meepolabs/routectl/issues/new?template=bug_report.yml). A security
problem does not go in a public issue; see [SECURITY.md](SECURITY.md).

To work on the code, start with [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) (workflow, the verification
gate, how to run the tests, and the coding conventions under "Style notes") and
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) (where things live).

## License

MIT. See [LICENSE](LICENSE).
