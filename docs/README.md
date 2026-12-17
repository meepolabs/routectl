# routectl docs

Documentation for [routectl](../README.md), a local LLM gateway. The README says
what routectl does and how to install it. The pages here are listed by what you
want to do.

## Which page do I need

| You have | Start with | First routectl command |
|---|---|---|
| An Anthropic API key | [GETTING-STARTED.md](GETTING-STARTED.md) | `routectl init` |
| An API key for another service, such as DeepSeek, OpenRouter or any OpenAI-compatible API | [SETUP-API-KEY.md](SETUP-API-KEY.md) | `routectl provider add` |
| A Claude or ChatGPT plan | [SETUP-SUBSCRIPTION.md](SETUP-SUBSCRIPTION.md) | `routectl login anthropic` for Claude, `routectl login codex` for ChatGPT |
| Several subscription accounts of one provider | [SETUP-POOL.md](SETUP-POOL.md), once the first account works | `routectl login anthropic --label <label>` |
| Models on AWS Bedrock | [SETUP-BEDROCK.md](SETUP-BEDROCK.md) | `routectl provider add` |

Each page gives the command with its arguments.

## Using routectl

| Read this... | ...when you want to |
|---|---|
| [GETTING-STARTED.md](GETTING-STARTED.md) | Go from an installed routectl to a first answered request, and then to Claude Code answering through it. |
| [CONNECT-A-HARNESS.md](CONNECT-A-HARNESS.md) | Point Claude Code, Codex, opencode or an SDK at routectl. |
| [SETUP-API-KEY.md](SETUP-API-KEY.md) | Add a provider you pay for with an API key. |
| [SETUP-SUBSCRIPTION.md](SETUP-SUBSCRIPTION.md) | Sign in to one Claude or ChatGPT subscription account. |
| [SETUP-POOL.md](SETUP-POOL.md) | Use several accounts of the same provider as one pool. |
| [SETUP-BEDROCK.md](SETUP-BEDROCK.md) | Add models on AWS Bedrock. |
| [USE-ANOTHER-MODEL.md](USE-ANOTHER-MODEL.md) | Use your harness with a different model: send the model names it asks for to the models you set up. |
| [SETUP-FALLBACK.md](SETUP-FALLBACK.md) | Set up fallback: the models routectl tries next when one fails. |
| [RUN-IN-BACKGROUND.md](RUN-IN-BACKGROUND.md) | Run routectl as a service that starts at login. |
| [USAGE-AND-COST.md](USAGE-AND-COST.md) | See usage and cost on the dashboard and with `routectl usage`. |
| [UPDATE-AND-UNINSTALL.md](UPDATE-AND-UNINSTALL.md) | Update or uninstall routectl. |
| [TROUBLESHOOTING.md](TROUBLESHOOTING.md) | Find out why a request failed, or report a problem. |
| [SUPPORT.md](SUPPORT.md) | See what is tested, what can change between releases, and what is under development. |
| [CONFIGURATION.md](CONFIGURATION.md) | Configure anything: providers, models, aliases, retry policy, prompt-cache knobs, managed OAuth login, CLI config commands. The authoritative TOML reference. |
| [PROVIDER-QUIRKS.md](PROVIDER-QUIRKS.md) | Tune a specific upstream (Anthropic, DeepSeek, Bedrock, vLLM, ...) or debug a 4xx with the troubleshooting matrix. |
| [LOGGING.md](LOGGING.md) | Triage a failing request: log levels, body tracing, redaction guarantees, the event catalog. |
| [REMOTE-CONTROL.md](REMOTE-CONTROL.md) | Read about Remote Control for Claude Code through routectl. Under development, not ready to use. |
| [TESTED_MODELS.md](TESTED_MODELS.md) | See what the release run tested: each harness on each provider, with versions and models. |

## Contributing to routectl

| Read this... | ...when you want to |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | Understand the workspace: crates, the hub-and-spoke contract, config layering. |
| [CODEMAP.md](CODEMAP.md) | Find which file owns what, per file. |
| [DEVELOPMENT.md](DEVELOPMENT.md) | Build, test, and debug: the verification gate, runbooks, add-a-model and add-a-provider recipes. |
| [WIRE-GOTCHAS.md](WIRE-GOTCHAS.md) | Understand upstream wire-shape weirdness routectl handles (and debug new breakage). |
| [LIVE-MATRIX.md](LIVE-MATRIX.md) | See the opt-in live matrix tests and the models they last ran against (not the release run). |
| [REPLAY-FIXTURES.md](REPLAY-FIXTURES.md) | Work with the replay-fixture corpus format (niche; only for replay-test debugging). |

Project-level docs live at the repo root:
[README](../README.md), [ROADMAP](../ROADMAP.md),
[CHANGELOG](../CHANGELOG.md), [SECURITY](../SECURITY.md),
[CLAUDE.md](../CLAUDE.md) (the contributor quick-router, also used by
coding agents).
