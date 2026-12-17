# Tested models

This page says what routectl's release run covered for the current release: which harnesses ran, at which
version, against which providers and models, and with what result. [Support policy](SUPPORT.md) says what
the TESTED label means and what it covers.

## The run

| | |
|---|---|
| Release | 0.10.0 |
| Run | the release run of 2026-12-17, 820 planned cells |
| Commit tested | `4de15e52b28d4d75de1414711bdbc55916de120f`, built on Linux x86_64 with the pinned toolchain and lockfile |
| Release commit | `fd76115fd` (see [What differs from the tested commit](#what-differs-from-the-tested-commit)) |
| Harness versions | Claude Code 2.1.341, Codex 0.177.1, Hermes Agent v1.0.2 (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`), pi 1.9.1 |
| Client versions routectl presents | Claude Code 2.1.341 on a Claude subscription account, Codex 0.177.1 on a ChatGPT subscription account |
| Result | PASS 646, FINDING 74, FAILED 8, NOT_RUN 92 |

A cell is one harness, one provider route, one model and one scripted session (a plain turn, tool calls over
several turns, thinking, prompt caching, a large context, and others), run through routectl against the real
provider. Each harness connects to routectl the way [Connect a harness](CONNECT-A-HARNESS.md) shows, in each
API format it speaks.

## What the verdicts mean

Each row below is one harness on one provider route, over every cell the run planned for it.

- **clean**: every planned cell ran to the end, and none showed a problem that was not already known. A
  known problem is one an earlier run found and the project accepted as described; clean does not mean no
  findings.
- **partial**: some planned cells did not run to the end, so the row is not fully covered.
- **new-findings**: every planned cell ran, and at least one showed a new problem.
- **not-tested**: no cell ran.

"Covered" counts the cells that ran to the end out of those planned. A harness is TESTED when it ran in the
release run at a named version, as the [support policy](SUPPORT.md) defines it; the verdicts say how much of
each provider route the run covered for it, and why a row fell short is listed below the table.

## Harness by provider

The table is copied from the run's report. The Lane column is the identifier the report uses for each provider
route.

| Harness | Version | Presented client | Provider | Lane | Verdict | Covered | Commit | Date |
|---|---|---|---|---|---|---|---|---|
| Claude Code | `2.1.341` | `2.1.341` | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | clean | 22 of 22 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | clean | 10 of 10 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | opencode Go (provider) | `openai-compat.opencode` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | Claude subscription account | `anthropic-api` | clean | 18 of 18 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | Claude subscription account, front proxy | `anthropic-api.front-proxy` | clean | 18 of 18 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | ChatGPT subscription account | `openai-responses` | clean | 18 of 18 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | AWS Bedrock, Invoke | `bedrock-invoke` | partial | 33 of 36 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | AWS Bedrock, Converse | `bedrock-converse` | partial | 29 of 35 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 22 of 22 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 18 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | Ollama | `openai-compat.ollama` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | OpenRouter, free models | `openai-compat.openrouter` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Claude Code | `2.1.341` | `2.1.341` | NVIDIA NIM | `openai-compat.nim` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | clean | 10 of 10 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | clean | 10 of 10 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | opencode Go (provider) | `openai-compat.opencode` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | Claude subscription account | `anthropic-api` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | ChatGPT subscription account | `openai-responses` | partial | 8 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | AWS Bedrock, Invoke | `bedrock-invoke` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | AWS Bedrock, Converse | `bedrock-converse` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 13 of 13 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | Ollama | `openai-compat.ollama` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | OpenRouter, free models | `openai-compat.openrouter` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Codex | `0.177.1` | `0.177.1` | NVIDIA NIM | `openai-compat.nim` | partial | 8 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | partial | 4 of 12 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | opencode Go (provider) | `openai-compat.opencode` | new-findings | 14 of 14 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | Claude subscription account | `anthropic-api` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | ChatGPT subscription account | `openai-responses` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | AWS Bedrock, Invoke | `bedrock-invoke` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | AWS Bedrock, Converse | `bedrock-converse` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 30 of 30 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | Ollama | `openai-compat.ollama` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | OpenRouter, free models | `openai-compat.openrouter` | clean | 9 of 9 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | NVIDIA NIM | `openai-compat.nim` | new-findings | 15 of 15 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | clean | 30 of 30 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | Claude subscription account | `anthropic-api` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | ChatGPT subscription account | `openai-responses` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | AWS Bedrock, Invoke | `bedrock-invoke` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | AWS Bedrock, Converse | `bedrock-converse` | clean | 27 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 30 of 30 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |
| pi | `1.9.1` | - | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 27 | `4de15e52b28d4d75de1414711bdbc55916de120f` | `2026-12-17` |

## Why a row is not clean

- **Gemini subscription account, every harness: not-tested.** The Gemini subscription login is under
  development, not ready to use, and was held out of the run.
- **Claude Code on AWS Bedrock Invoke: partial.** The three cells for `claude-fable-5-2` did not run: the
  test account had no access to that model.
- **Claude Code on AWS Bedrock Converse: partial.** Six cells, for `kimi-k3.1` and `ergo-1.0`, failed in the
  harness. The same cells failed in the previous run, where the provider refused the requests with its rate
  limit (status 429, "Too many tokens").
- **Codex on the ChatGPT subscription account: partial.** One cell failed on network errors between the test
  machine and the provider.
- **Codex on NVIDIA NIM: partial.** One cell failed on the provider's rate limit (status 429).
- **Hermes Agent on DeepSeek, Anthropic Messages format: partial.** Eight cells did not run because the run
  reached its spending budget for that provider. They ran later on the same commit and passed (see
  [Runs after the release run](#runs-after-the-release-run)).
- **Hermes Agent on opencode Go and on NVIDIA NIM: new-findings.** On the opencode Go provider, routectl removed
  a duplicate reasoning field from earlier turns without recording that it did. On NVIDIA NIM, routectl sent
  the reasoning of earlier turns under two field names, and the provider refused the request. Both are fixed in
  the release commit and were run again (see [Runs after the release run](#runs-after-the-release-run)).

The rows above stay as the release run reported them. A later run of a few cells does not change a row.

## Runs after the release run

| Date | Commit | Cells | Result |
|---|---|---|---|
| 2026-12-17 | `4de15e52b` (the tested commit) | the 8 Hermes Agent cells on DeepSeek, Anthropic Messages format, that the budget stopped | PASS 8 |
| 2026-12-17 | `d2b528b84` | a sample of 38 cells across 13 providers, every harness | PASS 35, FINDING 3 (all three already known) |
| 2026-12-17 | `d2b528b84` | the 12 Hermes Agent cells on opencode Go and NVIDIA NIM, including the cells with the two findings above | PASS 12 |

## What differs from the tested commit

The release run tested commit `4de15e52b`. The release is built from commit `fd76115fd`, and its binary
differs from the tested one in three ways:

- **The reasoning fix (commit `d2b528b84`).** When a Chat Completions client replays the reasoning of earlier
  turns, routectl sends it under one field name per turn on OpenAI-compatible providers, and records every
  reasoning field it removes. This is the fix for the two findings above. It was run in the sample and the
  re-check listed above; the full set of 820 cells was not run on it.
- **Three more config keys are refused by name.** A config that carries `retry.retry_allowlist`,
  `retry.retry_denylist` or `providers.<name>.seat_selection` is refused at load, with a message naming the
  key and what replaces it. The two retry keys were ignored before, and `seat_selection` on a provider entry was
  refused without its name. This changes which configs load, not what routectl sends to a provider. No
  configuration the release run used carries these keys.
- **The version number.** The release commit sets the version to 0.10.0. The version is printed by
  `routectl --version`, shown by `/health`, `routectl doctor` and the dashboard, and used in the links that
  messages print. It changes nothing routectl sends to a provider.

The documentation commit the release is tagged on changes documents only (`*.md` files); none of them is
compiled into the binary.

## Models in the run

Each provider route ran its primary model in every case, and its other models in a smaller set of cases.

| Lane | Model name in the run | Upstream model id | Role |
|---|---|---|---|
| `openai-compat.deepseek` | `ds-flash-chat` | `deepseek-flash` | primary |
| `openai-compat.deepseek` | `ds-v4-pro-anthropic` | `deepseek-v4-pro` | extra |
| `anthropic-api.deepseek` | `ds-flash-anthropic` | `deepseek-flash` | primary |
| `anthropic-api.deepseek` | `ds-v4-pro-chat` | `deepseek-v4-pro` | extra |
| `openai-compat.opencode` | `oc-deepseek-v4-1-flash` | `deepseek-v4.1-flash` | primary |
| `openai-compat.opencode` | `oc-glm-5-3-flash` | `glm-5.3-flash` | extra |
| `openai-compat.opencode` | `oc-qwen3-8-flash` | `qwen3.8-flash` | extra |
| `openai-compat.openrouter-paid` | `orp-deepseek-v4-1-flash` | `deepseek/deepseek-v4.1-flash` | primary |
| `anthropic-api` | `fixture-sonnet` | `claude-opus-5-5` | primary |
| `anthropic-api.front-proxy` | `fixture-sonnet` | `claude-opus-5-5` | primary |
| `openai-responses` | `fixture-codex` | `gpt-6.2-sol` | primary |
| `gemini-cloud-code` | `gemini-3-1-flash-lite` | `gemini-3.1-flash-lite` | primary |
| `openai-compat.ollama` | `ollama-gemma4-31b` | `gemma4:31b` | primary |
| `openai-compat.openrouter` | `or-nemotron-3-5-lightning-free` | `nvidia/nemotron-3.5-lightning:free` | primary |
| `openai-compat.nim` | `nim-nemotron-3-5-lightning` | `nvidia/nemotron-3.5-lightning-30b-a3b` | primary |
| `openai-compat.nim` | `nim-glm-5-3-flash` | `z-ai/glm-5.3-flash` | extra |
| `openai-compat.nim` | `nim-minimax-m3-1-flash` | `minimaxai/minimax-m3.1-flash` | extra |
| `bedrock-invoke` | `invoke-claude-haiku-5-5` | `us.anthropic.claude-haiku-5-5` | extra |
| `bedrock-invoke` | `invoke-claude-sonnet-5-5` | `us.anthropic.claude-sonnet-5-5` | primary |
| `bedrock-invoke` | `invoke-claude-opus-5-5` | `us.anthropic.claude-opus-5-5` | extra |
| `bedrock-invoke` | `invoke-claude-fable-5-2` | `us.anthropic.claude-fable-5-2` | extra |
| `bedrock-invoke` | `invoke-claude-opus-5-5-global` | `global.anthropic.claude-opus-5-5` | extra |
| `bedrock-invoke` | `invoke-claude-haiku-5-5-global` | `global.anthropic.claude-haiku-5-5` | extra |
| `bedrock-invoke` | `invoke-claude-sonnet-5-5-global` | `global.anthropic.claude-sonnet-5-5` | extra |
| `bedrock-converse` | `converse-claude-haiku-5-5` | `us.anthropic.claude-haiku-5-5` | extra |
| `bedrock-converse` | `converse-claude-sonnet-5-5` | `us.anthropic.claude-sonnet-5-5` | primary |
| `bedrock-converse` | `converse-gpt-6-2-astra` | `us.openai.gpt-6.2-astra` | extra |
| `bedrock-converse` | `converse-ministral-3-14b` | `mistral.ministral-3-14b-instruct` | extra |
| `bedrock-converse` | `converse-kimi-k3-1` | `us.moonshotai.kimi-k3.1` | extra |
| `bedrock-converse` | `converse-nova-2-lite` | `us.amazon.nova-2-lite-v1:0` | extra |
| `bedrock-converse` | `converse-ergo-1-0` | `us.amazon.ergo-1.0` | extra |
| `bedrock-mantle` | `mantle-claude-opus-5-5` | `anthropic.claude-opus-5-5` | extra |
| `bedrock-mantle` | `mantle-gpt-6-sol` | `openai.gpt-6-sol` | primary |
| `bedrock-mantle` | `mantle-gpt-6-2-astra` | `openai.gpt-6.2-astra` | extra |
| `bedrock-mantle` | `mantle-gemma-4-26b-a4b` | `google.gemma-4-26b-a4b` | extra |

Provider model lists change often. A model listed here may be renamed or retired by its provider after the
run.
