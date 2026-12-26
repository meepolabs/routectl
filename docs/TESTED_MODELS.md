# Tested models

This page says what routectl's release run covered for the current release: which harnesses ran, at which
version, against which providers and models, and with what result. [Support policy](SUPPORT.md) says what
the TESTED label means and what it covers.

## The run

| | |
|---|---|
| Release | 0.10.0 |
| Run | the release run of 2026-12-18, 820 planned cells |
| Commit tested | `644b0aff0edd26e13482408a8ca84c740f03dd3b`, built on Linux x86_64 with the pinned toolchain and lockfile |
| Release commit | the tested commit; the release is tagged on a documents-only commit on top of it (see [What differs from the tested commit](#what-differs-from-the-tested-commit)) |
| Harness versions | Claude Code 2.1.341, Codex 0.177.1, Hermes Agent v1.0.2 (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`), pi 1.9.1 |
| Client versions routectl presents | Claude Code 2.1.341 on a Claude subscription account, Codex 0.177.1 on a ChatGPT subscription account |
| Result | PASS 597, FINDING 71, FAILED 14, TIMEOUT 1, NOT_RUN 137 |

A cell is one harness, one provider route, one model and one scripted session (a plain turn, tool calls over
several turns, thinking, prompt caching, a large context, and others), run through routectl against the real
provider. Each harness connects to routectl the way [Connect a harness](CONNECT-A-HARNESS.md) shows, in each
API format it speaks.

## What the verdicts mean

Each row below is one harness on one provider route, over every cell the run planned for it.

- **clean**: every planned cell is covered, and none showed a problem of any kind.
- **no-new-findings**: every planned cell is covered, and some showed a problem, none of them new. This does not
  mean that the project accepted those problems.
- **new-findings**: every planned cell is covered, and at least one showed a new problem.
- **partial**: some planned cells are covered and some are not.
- **not-tested**: no planned cell is covered.

"Covered" counts, out of the cells planned, those whose result is PASS or FINDING, whose harness exited
successfully at the end of the session, in which at least one request was answered, in which no request ended in a
network error (its reply was cut off or never arrived), and in which every wire check that started also finished. A
wire check compares what one side sent with what the other received; it does not finish when there was no whole
reply to compare or when a request or reply was too large to compare. A session that fails one of these is not
covered, even when it showed a problem. A request that failed in another way, such as a timeout or a rate limit, is
a problem that the result shows, and by itself does not make the cell uncovered. A provider's refusal of the login,
the permission or the model does: that cell reads FAILED or NOT_RUN. A successful exit does not prove that every
reply was complete.

On a provider route whose API format differs from the harness's, routectl translates. The wire check compares only
part of the request there and never the reply, so neither PASS nor clean proves that the content is right on such a
route.

The table below was published under earlier rules, and its rows are unchanged:

- **clean** meant that every planned cell was covered and none showed a new problem. A clean row can hold problems
  that an earlier run had already found, or that the report lists apart and never counts as new. There was no
  no-new-findings.
- "Covered" looked only at the result. A FINDING cell whose harness did not exit successfully, or whose wire check
  did not finish, could count as covered.
- A session on a translated route whose reply was cut off, or in which no request was answered, could read PASS
  when the harness exited successfully.

A harness is TESTED when it ran in the release run at a named version, as the [support policy](SUPPORT.md)
defines it; the verdicts say how much of each provider route the run covered for it, and why a row fell short is
listed below the table.

## Harness by provider

The table is copied from the run's report. The Lane column is the identifier the report uses for each provider
route.

| Harness | Version | Presented client | Provider | Lane | Verdict | Covered | Commit | Date |
|---|---|---|---|---|---|---|---|---|
| Claude Code | `2.1.341` | `2.1.341` | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | clean | 22 of 22 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | new-findings | 10 of 10 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | opencode Go (provider) | `openai-compat.opencode` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | Claude subscription account | `anthropic-api` | clean | 18 of 18 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | Claude subscription account, front proxy | `anthropic-api.front-proxy` | clean | 18 of 18 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | ChatGPT subscription account | `openai-responses` | clean | 18 of 18 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | AWS Bedrock, Invoke | `bedrock-invoke` | partial | 33 of 36 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | AWS Bedrock, Converse | `bedrock-converse` | partial | 29 of 35 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 22 of 22 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 18 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | Ollama | `openai-compat.ollama` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | OpenRouter, free models | `openai-compat.openrouter` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Claude Code | `2.1.341` | `2.1.341` | NVIDIA NIM | `openai-compat.nim` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | clean | 10 of 10 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | clean | 10 of 10 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | opencode Go (provider) | `openai-compat.opencode` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | Claude subscription account | `anthropic-api` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | ChatGPT subscription account | `openai-responses` | partial | 8 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | AWS Bedrock, Invoke | `bedrock-invoke` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | AWS Bedrock, Converse | `bedrock-converse` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 13 of 13 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | Ollama | `openai-compat.ollama` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | OpenRouter, free models | `openai-compat.openrouter` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Codex | `0.177.1` | `0.177.1` | NVIDIA NIM | `openai-compat.nim` | partial | 2 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | partial | 3 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | clean | 12 of 12 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | opencode Go (provider) | `openai-compat.opencode` | clean | 14 of 14 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | Claude subscription account | `anthropic-api` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | ChatGPT subscription account | `openai-responses` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | AWS Bedrock, Invoke | `bedrock-invoke` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | AWS Bedrock, Converse | `bedrock-converse` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 30 of 30 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | Ollama | `openai-compat.ollama` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | OpenRouter, free models | `openai-compat.openrouter` | clean | 9 of 9 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| Hermes Agent | `v1.0.2` (commit `750c82d8c6ea29fe0d431cd71d4baef86692eb64`) | - | NVIDIA NIM | `openai-compat.nim` | clean | 15 of 15 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | not-tested | 0 of 30 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | Claude subscription account | `anthropic-api` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | ChatGPT subscription account | `openai-responses` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | AWS Bedrock, Invoke | `bedrock-invoke` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | AWS Bedrock, Converse | `bedrock-converse` | clean | 27 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | AWS Bedrock, Mantle | `bedrock-mantle` | clean | 30 of 30 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |
| pi | `1.9.1` | - | Gemini subscription account | `gemini-cloud-code` | not-tested | 0 of 27 | `644b0aff0edd26e13482408a8ca84c740f03dd3b` | `2026-12-18` |

## Why a row is not clean

- **Gemini subscription account, every harness: not-tested.** The Gemini subscription login is under
  development, not ready to use, and was held out of the run.
- **Hermes Agent and pi on DeepSeek, OpenAI Chat format: partial and not-tested.** One Hermes Agent cell (tool
  calls through an MCP server) timed out and left no record of what it spent. With that provider's spending no
  longer known, the run started no further cells on it: 53 cells did not run, 23 for Hermes Agent and all 30
  for pi. The re-run listed under [Runs after the release run](#runs-after-the-release-run) ran these 53 cells
  and the one that timed out on the same commit and binary, and all 54 passed.
- **Claude Code on DeepSeek, Anthropic Messages format: new-findings.** In one cell (thinking with tool calls),
  the request routectl sent upstream differed from the client's request in a way routectl did not record. The
  re-run ran this cell on the same commit and binary, and it passed with no finding.
- **Claude Code on AWS Bedrock Invoke: partial.** The three cells for `claude-fable-5-2` did not run: the
  test account had no access to that model.
- **Claude Code on AWS Bedrock Converse: partial.** Six cells, for `kimi-k3.1` and `ergo-1.0`, failed in the
  harness. The same cells failed in earlier runs, where the provider refused the requests with its rate limit
  (status 429, "Too many tokens").
- **Codex on the ChatGPT subscription account: partial.** One cell (prompt caching) failed in the harness. The
  same cell failed in the previous run, on network errors between the test machine and the provider.
- **Codex on NVIDIA NIM: partial.** Seven cells for `nemotron-3.5-lightning` failed on the provider's rate
  limit (status 429), which routectl passed through to the client. The re-run ran these seven cells on the same
  commit and binary: six passed, and one failed on the provider's rate limit again.

The rows above stay as the release run reported them. A later run of a few cells does not change a row.

## Runs after the release run

| Date | Commit | Cells | Result |
|---|---|---|---|
| 2026-12-18 | `644b0aff0` (the tested commit, the same binary) | 62 cells: the 54 cells on DeepSeek, OpenAI Chat format, that did not run or timed out (24 Hermes Agent, 30 pi); the Claude Code cell on DeepSeek, Anthropic Messages format, with the new finding; the 7 Codex cells on NVIDIA NIM that failed | PASS 61, FAILED 1 (a Codex cell on NVIDIA NIM, provider rate limit) |

Per harness and provider, the re-run covered: Hermes Agent on DeepSeek, OpenAI Chat format, 24 cells, all
passed; pi on DeepSeek, OpenAI Chat format, 30 of 30, all passed; Claude Code on DeepSeek, Anthropic Messages
format, 1 cell, passed with no finding; Codex on NVIDIA NIM, 7 cells, 6 passed.

## What differs from the tested commit

The release run tested commit `644b0aff0`, and the release is built from the same code. The release is tagged
on a documentation commit on top of it, which changes documents only (`*.md` files); none of them is compiled
into the binary.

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
