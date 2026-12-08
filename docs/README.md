# routectl docs

Documentation for [routectl](../README.md), a local LLM gateway. The README says
what routectl does and how to install it. The pages here are listed by what you
want to do.

## Using routectl

| Read this... | ...when you want to |
|---|---|
| [GETTING-STARTED.md](GETTING-STARTED.md) | Go from an installed routectl to a first answered request. |
| [CONNECT-A-HARNESS.md](CONNECT-A-HARNESS.md) | Point Claude Code, Codex, opencode or an SDK at routectl. |
| [SETUP-API-KEY.md](SETUP-API-KEY.md) | Add a provider you pay for with an API key. |
| [SETUP-SUBSCRIPTION.md](SETUP-SUBSCRIPTION.md) | Sign in to one Claude or ChatGPT subscription account. |
| [SETUP-POOL.md](SETUP-POOL.md) | Use several accounts of the same provider as one pool. |
| [SETUP-BEDROCK.md](SETUP-BEDROCK.md) | Add models on AWS Bedrock. |
| [RUN-IN-BACKGROUND.md](RUN-IN-BACKGROUND.md) | Run routectl as a service that starts at login. |
| [TROUBLESHOOTING.md](TROUBLESHOOTING.md) | Find out why a request failed, or report a problem. |
| [SUPPORT.md](SUPPORT.md) | See what is tested, what can change between releases, and what is under development. |
| [CONFIGURATION.md](CONFIGURATION.md) | Configure anything: providers, models, aliases, retry policy, prompt-cache knobs, managed OAuth login, CLI config commands. The authoritative TOML reference. |
| [PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) | Tune a specific upstream (Anthropic, DeepSeek, Bedrock, vLLM, ...) or debug a 4xx with the troubleshooting matrix. |
| [LOGGING.md](LOGGING.md) | Triage a failing request: log levels, body tracing, redaction guarantees, the event catalog. |
| [REMOTE-CONTROL.md](REMOTE-CONTROL.md) | Read about Remote Control for Claude Code through routectl. Under development, not ready to use. |
| [TESTED_MODELS.md](TESTED_MODELS.md) | See which models are verified against the live integration matrix. |

## Contributing to routectl

| Read this... | ...when you want to |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | Understand the workspace: crates, the hub-and-spoke contract, config layering. |
| [CODEMAP.md](CODEMAP.md) | Find which file owns what, per file. |
| [DEVELOPMENT.md](DEVELOPMENT.md) | Build, test, and debug: the verification gate, runbooks, add-a-model and add-a-provider recipes. |
| [WIRE-GOTCHAS.md](WIRE-GOTCHAS.md) | Understand upstream wire-shape weirdness routectl handles (and debug new breakage). |
| [REPLAY-FIXTURES.md](REPLAY-FIXTURES.md) | Work with the replay-fixture corpus format (niche; only for replay-test debugging). |

Project-level docs live at the repo root:
[README](../README.md), [ROADMAP](../ROADMAP.md),
[CHANGELOG](../CHANGELOG.md), [SECURITY](../SECURITY.md),
[CLAUDE.md](../CLAUDE.md) (the contributor quick-router, also used by
coding agents).
