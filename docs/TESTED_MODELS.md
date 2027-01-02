# Tested models

What ran through routectl against the real providers for release 0.10.1, on Linux x86_64. Each harness ran scripted
sessions: plain turns, tool calls, thinking, prompt caching, a large context and an MCP server.
[Support policy](SUPPORT.md) says what the TESTED label means.

## Harnesses

| Harness | Version |
|---|---|
| Claude Code | 2.1.358 |
| Codex | 0.180.0 |
| Hermes Agent | v1.1.3 |
| pi | 1.12.0 |

## Providers and models

| Provider | Models |
|---|---|
| Claude subscription login | `claude-opus-5-5` |
| ChatGPT subscription login | `gpt-6.2-sol` |
| AWS Bedrock, Invoke | `us.anthropic.claude-haiku-5-5`, `us.anthropic.claude-sonnet-5-5`, `us.anthropic.claude-sonnet-5-6`, `global.anthropic.claude-sonnet-5-6`, `global.anthropic.claude-haiku-5-5` |
| AWS Bedrock, Converse | `us.anthropic.claude-sonnet-5-5`, `openai.gpt-oss-120b-1:0`, `us.amazon.nova-2-lite-v1:0` |
| AWS Bedrock, Mantle | `anthropic.claude-opus-5-5`, `openai.gpt-6-sol`, `google.gemma-4-26b-a4b` |
| DeepSeek, OpenAI Chat format | `deepseek-flash`, `deepseek-v4-pro` |
| DeepSeek, Anthropic Messages format | `deepseek-flash`, `deepseek-v4-pro` |
| opencode Go | `deepseek-v4.1-flash`, `glm-5.3-flash`, `qwen3.8-flash` |
| OpenRouter | `deepseek/deepseek-v4.1-flash`, `nvidia/nemotron-3.5-lightning:free` |
| Ollama | `gemma4:31b` |
| NVIDIA NIM | `nvidia/nemotron-3.5-lightning-30b-a3b`, `z-ai/glm-5.3-flash` |

Not every harness ran with every model. Provider model lists change often, so a model listed here may be renamed or
retired after the run.
