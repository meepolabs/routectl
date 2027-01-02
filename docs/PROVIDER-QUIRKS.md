# Provider Quirks and Config Recipes

Per-model config tips for routectl operators. Most upstream LLMs work out of
the box with default routectl config -- the entries below cover the cases
where you need to flip a knob.

If your model isn't listed and works fine, you don't need anything from this
doc. If it 4xxs or behaves weirdly, start with the
[Quick reference](#quick-reference) and the
[Troubleshooting matrix](#troubleshooting-matrix), then find the
matching per-model section.

## Quick reference

| If you're using... | Set on... |
|---|---|
| **Claude adaptive-thinking models (Opus 4.7+, Sonnet 4.6+)** | nothing: the client's `thinking` object is forwarded as sent, and routectl repairs and learns the `thinking.type.enabled` 400 per lane |
| **Any thinking model + high-effort latency** | `[providers.X] stream_first_byte_timeout_ms = 300000` (every alias hitting this provider inherits) |
| **DeepSeek v4 / v4.1 (any host)** | `[models.X] history_reasoning = "preserve"` |
| **DeepSeek v3 / older vLLM** | (default `history_reasoning = "auto"` strips for you) |
| **NVIDIA NIM hosting DeepSeek** | callers must send `reasoning_effort = "high"` per request (the operator-side `payload_extras` knob is deferred -- callers can still set effort via wire `reasoning.effort`) |
| **NIM cold-start streaming** | `[providers.X] stream_first_byte_timeout_ms = 180000` (3 min) |
| **OAuth bearer to Anthropic** | `[providers.X] auth = "bearer"` on `base_url = "https://api.anthropic.com"`; routectl adds the `oauth-2025-04-20` beta itself |
| **DeepSeek /anthropic endpoint + claude-code context-management** | `[providers.X] context_management = true` |
| **Google Gemini (native; under development, not ready to use)** | `[providers.X] format = "gemini"` + `credential = "env://GEMINI_API_KEY"` + `auth = "x-goog-api-key"`; `safetySettings` flows through `payload_extras` (`generationConfig` does not: it is routectl-managed and dropped with a WARN) |

## Per-model config

### Anthropic Opus 4.7+ (and any future adaptive-thinking models)

The 4.7+ generation rejects the legacy `thinking: {type: "enabled", budget_tokens: N}` shape with a `400 thinking.type.enabled is not supported`. Anthropic moved budget control out of the `thinking` block; the model picks budget from `output_config.effort`. Some models also refuse `thinking: {type: "disabled"}` and name their own off switch instead.

routectl forwards a client's `thinking` object as sent, so these rejections reach it from the upstream, and it repairs both per lane with no config:

- **`thinking.type.enabled` refused:** the request is retried once with `adaptive` thinking (`display` kept, `budget_tokens` removed, effort `"low"` supplied only when the request carries no positive effort), and the lane learns the shape, so later requests go out adaptive with no rejection (`an_enabled_rejection_retries_once_with_adaptive_thinking_and_commits`, `the_captured_bedrock_rejection_repairs_a_bedrock_lane`, `the_committed_rewrite_preflights_the_next_request_with_no_rejection`).
- **`thinking.type.adaptive` refused (Claude models without adaptive thinking, and Bedrock Converse models behind an inference profile):** Haiku 4.5 and Opus 4.5 refuse adaptive with exactly `adaptive thinking is not supported on this model` on anthropic-api, Bedrock Mantle, Invoke and Converse (behind the Converse model-errors wrapper), and only that exact text is read (`each_bare_adaptive_refusal_names_enabled_on_the_adaptive_row`, `bare_adaptive_near_misses_localize_nothing`, `a_bare_adaptive_refusal_retries_once_with_enabled_thinking_and_learns_it`). A model whose id proves it is not Claude gets no thinking at all on Converse (see [which client betas reach AWS](CONFIGURATION.md#bedrock-which-client-betas-reach-aws)), but one behind an inference-profile ARN gets the bag whole, and a model behind one whose thinking type takes only `disabled` or `enabled` refuses adaptive with a serde `unknown variant` message listing both. In both cases the retry uses the legacy `enabled` shape (`display` kept, `budget_tokens` composed from the request's effort and `max_tokens`, no rewrite when `max_tokens` leaves no budget window), and the lane learns it. When the output limit is lowered on the same request, after another refusal or from a learned limit, that budget is composed again for the lower limit, so it stays below it; a limit that leaves no budget window is not applied and its refusal stands. A budget the client sent is never changed by a lowered limit (`a_written_budget_stays_below_the_limit_in_either_order`, `a_lowered_limit_composes_the_budget_anew_or_is_not_applied`, `a_clients_own_budget_is_left_as_sent_beside_a_lowered_limit`, `a_refused_adaptive_turn_on_a_profile_converse_model_is_repaired_and_preflights`, `an_enabled_rewrite_carries_the_composed_budget_or_does_not_take`). A Claude model that takes adaptive keeps it as sent (`an_accepted_adaptive_turn_on_a_claude_converse_model_is_forwarded_as_sent`).
- **`thinking.type.disabled` refused:** the retry uses the shape the rejection names. Opus 5.5 names `adaptive`, which ships with effort `"low"` when the request carries no positive effort (`a_disabled_rejection_on_anthropic_api_retries_adaptive_and_commits_the_shape`); Sonnet 5.5 on Bedrock names `between_tools`, which ships bare with the client's effort as sent (`a_disabled_rejection_on_bedrock_retries_bare_between_tools_with_the_effort_as_sent`). The repair also applies to a request from another dialect that turned reasoning off, since routectl translates that to `disabled` thinking (the "translated effort none" row of `the_thinking_disabled_surface_is_present_only_when_the_egress_emits_disabled`): on a lane that names `adaptive`, reasoning-off becomes low-effort reasoning. A lane that accepts `disabled` is never repaired (`a_lane_that_accepts_disabled_thinking_is_never_repaired_and_learns_nothing`), and a retry the upstream refuses again commits nothing (`a_refused_between_tools_retry_commits_nothing_and_repairs_once`).

Each repair serves a shape the client did not send, so it is recorded as a lossy repair (the `RepairedLossy` assertions in both `disabled` tests above), and it applies only to the lane that refused: a fallback target receives the client's original `thinking` (`first_attempt_repair_does_not_reach_the_fallback_attempt`).

No `[models.X]` key changes this: a client that sends `adaptive` thinking itself skips the refused attempt, and an Anthropic client's effort with no `thinking` object ships no thinking.

A Chat Completions or Responses client's reasoning reaches every Claude lane (anthropic-api, Bedrock Mantle's Anthropic route, Invoke, and Converse with a Claude id) through one translation (`canonical_reasoning_ships_the_same_thinking_on_every_claude_lane`): reasoning off is `{type: "disabled"}`; an explicit budget (`reasoning.max_tokens`) is `{type: "enabled", budget_tokens}` with no `output_config.effort`, and wins over an effort sent beside it; an effort is `{type: "adaptive"}` with `output_config.effort` (`minimal` sent as `low`) at any `max_tokens`; `reasoning.enabled = true` with no effort or budget is `{type: "adaptive"}` with no `output_config.effort`, at any `max_tokens`; a Responses summary rides as `display: "summarized"`. A model that refuses adaptive (Haiku 4.5, Opus 4.5) is retried once with `enabled`, the budget its effort derives (half the ceiling for a bare switch), and no effort, and the lane learns that shape (see the `thinking.type.adaptive` bullet above). With `max_tokens` at 1024 or less no `enabled` budget fits, so that refusal reaches the client.

**Recommended when using `reasoning.effort = "high"` / `"xhigh"` / `"max"`:** High-effort thinking delays the first SSE byte. If the first-byte timeout fires, raise the timeouts on the parent provider so every model routing through it inherits:

```toml
[providers.bedrock]
# ...the fields above, plus:
stream_first_byte_timeout_ms = 300000   # 5 min, applies to every model
request_timeout_ms           = 600000   # 10 min, applies to every model
```

Need different timeouts for different models on the same upstream? For `stream_first_byte_timeout_ms` you can set a per-model override directly: `[models.X] stream_first_byte_timeout_ms = 300000` (resolution is `[models.X]` > `[providers.X]` > `[pools.X]` > `[retry]` > the 5 min default). For `request_timeout_ms` there is no per-model tier; split into separate `[providers.X]` entries (e.g. `bedrock-fast`, `bedrock-heavy`) with their own runtime knobs and route each `[models.X]` at the right one.

Resolution priority:
- `stream_first_byte_timeout_ms`: `[models.X]` > `[providers.X]` > `[pools.X]` > `[retry]` > 300000 (5 min)
- `request_timeout_ms`: `[providers.X]` > `[pools.X]` > `[retry]` > 1800000 (30 min; no per-model tier). It bounds complete and count-tokens attempts; a stream that has committed content is not cut by it.

**No model setting for adaptive thinking:** routectl forwards the client's thinking shape and learns per lane which shape a model takes, so no `[models.X]` key is needed.

### DeepSeek v4 / v4.1 (api.deepseek.com, example-deepseek-host, NIM, vLLM-hosted, anywhere)

routectl's DeepSeek handling is built on this upstream behavior (not re-verified for this release): v3 answers 400 if you echo `reasoning_content` in assistant history, and v4 answers `400 reasoning_content in the thinking mode must be passed back to the API` if you don't.

**Required:**

```toml
[providers.example-deepseek-host]
format = "openai-chat"
base_url = "https://opencode.ai/inference/go/openai/v1"
credential = "env://OPENCODE_GO_API_KEY"
auth = "bearer"

[models.ds-v4]
provider          = "example-deepseek-host"
upstream          = "deepseek-v4.1-flash"
reasoning_dialect = "deepseek"          # so response reasoning lifts correctly
history_reasoning = "preserve"          # echoes reasoning_content back to upstream
```

Under `preserve`, prior reasoning goes out as `reasoning_content`
whatever key the Chat client wrote it under; a client that sent
`reasoning` (or both keys) sees that key renamed. Under the default strip
(and under `history_reasoning = "strip"` on any dialect) the reasoning is
removed, and each request that loses some counts once as
`history_reasoning_stripped` on the `openai-compat` lane.

Under `preserve`, an assistant turn that carries `tool_calls` always
leaves with a `reasoning_content` key -- an empty string when the turn
had no reasoning -- because DeepSeek's thinking mode rejects a tool-call
turn with the key absent. This empty key is DeepSeek-only: the vLLM
dialect shares the rename to `reasoning_content` but never adds the key to
a turn that had no reasoning.

**Default behavior (without the knob):** routectl strips reasoning fields from outgoing assistant history (correct for DeepSeek v3). When you upgrade to v4, the strip is wrong and the upstream 400s. Routectl warns at the strip site so you see the loss in logs:

```
WARN openai-compat egress: assistant reasoning_content stripped from outgoing history.
     Set `history_reasoning = "preserve"` on the model (`[models.<name>]`) if your
     upstream requires echo-back (DeepSeek v4+, recent vLLM).
```

### vLLM (recent versions)

A vLLM version that requires reasoning to be echoed back takes the same fix as DeepSeek v4:

```toml
[providers.my-vllm]
format = "openai-chat"
base_url = "http://localhost:8000/v1"
credential = "env://VLLM_API_KEY"
auth = "bearer"

[models.my-vllm-model]
provider          = "my-vllm"
upstream          = "Qwen3-32B"
reasoning_dialect = "vllm"
history_reasoning = "preserve"          # for vLLM 0.7+
```

For a vLLM version that rejects echoed reasoning, leave `history_reasoning` unset (defaults to strip).

### NVIDIA NIM (integrate.api.nvidia.com)

NIM's DeepSeek v4 Flash / Pro defaults to **non-thinking mode**, and thinking is enabled per request via top-level `reasoning_effort: "none" | "high" | "max"` (NIM behavior, not re-verified for this release). routectl's OpenAI dialect already maps canonical `reasoning.effort` -> `reasoning_effort`; clients that send `reasoning.effort` land thinking on the request, and a client that turns thinking off sends `"none"`.

**To enable thinking on every NIM request:** routectl does not yet
inject `reasoning_effort` into the body unconditionally; callers must
send `reasoning.effort = "high"` (or set the equivalent on the client
side) and the OpenAI-dialect translator forwards it as
`reasoning_effort` to NIM.

```toml
[providers.nim]
format            = "openai-chat"
base_url          = "https://integrate.api.nvidia.com/v1"
credential        = "env://NIM_API_KEY"
auth              = "bearer"

[models.ds-nim-flash]
provider          = "nim"
upstream          = "deepseek-ai/deepseek-v4-flash"
reasoning_dialect = "openai"
```

**Heads-up: NIM cold-start latency on streaming.** NIM can be slow to send the first byte after a cold start. If the first-byte timeout fires, raise it on the provider so every model routed to it inherits:

```toml
[providers.nim]
# ...the fields above, plus:
stream_first_byte_timeout_ms = 180000   # 3 min, all NIM-routed models benefit
```

Need different timeouts on different routes? Split into separate `[providers.X]` entries.

**Reasoning is shown, and not sent back.** On `reasoning_dialect = "openai"` (the default), the reasoning a NIM model returns is shown to Messages and Responses clients, and the plain, unsigned reasoning such a client sends back stays out of the next request. For a model that wants it back, set `history_reasoning = "preserve"`: it goes out as `reasoning_details`. See [CONFIGURATION.md](CONFIGURATION.md#reasoning-on-the-default-dialect).

**One reasoning key per replayed turn.** NIM reads `reasoning` as an alias of `reasoning_content` and rejects a message carrying both as a duplicate field, so routectl sends each prior assistant turn's reasoning under one key: a turn the Chat client wrote under both keys goes out under `reasoning_content` alone.

### Anthropic (api.anthropic.com)

The default config is expected to work for Claude 4.5/4.6 / Haiku 4.5 (not re-verified for this release). Two settings people ask about:

**1M context window:** Claude Opus 4.6, Sonnet 4.6 and the later Claude models have it without a beta flag.
Anthropic retired the flag `context-1m-2025-08-07` for Sonnet 4.5 and Sonnet 4 on 2026-04-30; it has no effect
there, and a request above 200,000 tokens is refused
([release notes](https://platform.claude.com/docs/en/release-notes/overview)). routectl does not know a model's
window by itself, so set it where a fallback chain or a client relies on it:

```toml
[models.sonnet]
provider = "anthropic-api-key"
upstream = "claude-sonnet-5-6"
context_window = 1000000
```

**OAuth bearer auth** (Claude Code subscription tokens, `sk-ant-oat01-...`):

```toml
[providers.anthropic-default]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "file:///path/to/oauth-token"
auth = "bearer"
```

For `auth = "x-api-key"`, routectl does not auto-inject beta gates -- declare the ones you need in `header_extras`. For `auth = "bearer"` on `api.anthropic.com` with the provider's own credential (any scheme, not `forwarded`), routectl adds the OAuth gate `oauth-2025-04-20` on every request. Only a provider presenting the Claude Code identity -- a managed `oauth://anthropic` login, not a token in `file://` or `env://` as above -- additionally gets, on requests routectl classifies as non-Claude-Code (all of them under `cloak_mode = "always"`, none under `"never"`), the 9-flag model-agnostic base from `default_claude_code_anthropic_betas()` -- `claude-code-20250219`, `oauth-2025-04-20`, `interleaved-thinking-2025-05-14`, `context-management-2025-06-27`, `prompt-caching-scope-2026-01-05`, `structured-outputs-2025-12-15`, `fast-mode-2026-02-01`, `redact-thinking-2026-02-12`, `token-efficient-tools-2026-03-28` -- so no manual `header_extras` beta list is needed for those.

The base is deliberately NOT the full set genuine Claude Code emits. Model-gated flags (`context-1m-2025-08-07`, `effort-2025-11-24`, `thinking-token-count-2026-05-13`, `mid-conversation-system-2026-04-07`, `advisor-tool-2026-03-01`) are excluded because forcing them 400s models that do not support them. They reach upstream only when the caller sends them, as client pass-through. If you need a model-gated flag on every request to a model that DOES support it, declare it in that `[models.X] header_extras`.

Two of the gated flags are additionally unioned ON DEMAND, keyed on what the assembled body actually carries, so a request that uses the feature always ships its flag:

| Body field on the wire | Beta unioned | Lane |
| --- | --- | --- |
| `output_config.format` | `structured-outputs-2025-12-15` | every `auth` value (suppressed on the forwarded leg) |
| `output_config.effort` | `effort-2025-11-24` | a provider presenting the Claude Code identity only |

Both unions run after the floor and after every other beta step: they are capability signals implied by the shipped body, not client-opted betas. `output_config.format` was measured 2026-08-11 (one lane, one seat, one model) to be accepted both with and without its beta, so its union is retained as belt-and-braces rather than a proven hard requirement; the `output_config.effort` case is unmeasured on `api.anthropic.com`. Bedrock Invoke and Converse add neither flag: both accepted both fields without either flag when measured 2026-10-21 (one model), and a 2026-11-10 capture returned exactly the schema-shaped reply without the structured-outputs flag on Invoke (Claude Sonnet 5.5 and Haiku 4.5) and Converse (Claude Sonnet 5.5); other Bedrock models, and Converse beyond Sonnet 5.5, are unmeasured. A client-sent structured-outputs flag still reaches Bedrock like any other client flag. Both are one-way -- the body's field adds the flag; a caller-supplied flag with no matching field is left untouched.

### Sampling params stripped on the own-OAuth lane

| Surface | Behavior |
| --- | --- |
| `temperature`, `top_p` | REMOVED from the final body on the own-OAuth `api.anthropic.com` lane |
| `stop_sequences` | preserved (the OAuth seat accepts it) |
| `top_k` | not touched when an Anthropic client sends it; a Chat client's `top_k` never reaches this egress (see [WIRE-GOTCHAS.md](./WIRE-GOTCHAS.md)) |

Anthropic's OAuth seat 400s a `/v1/messages` body carrying either `temperature` or `top_p` (both confirmed). routectl drops them as the last mutation before the request goes out, on both the streaming and non-streaming paths, and emits one structured `DEBUG` event per affected request naming only the dropped keys (never their values).

The gate is the credential LANE (`auth = "bearer"` + exact `api.anthropic.com` host + not the forwarded leg), NOT the Claude Code identity or the cloak setting. An env-held OAuth bearer, or `cloak_mode = "never"` on an OAuth provider, therefore STILL drops these params -- the 400 is a property of the credential, not of the disguise. Point the request at an `auth = "x-api-key"` provider (or any non-Anthropic host) if you need `temperature` honoured. The `count_tokens` path is unaffected: its body allowlist already excludes sampling.

### `inference_geo` refused for a subscription login

A Claude subscription login refuses the field whatever its value: HTTP 400 `inference_geo is not supported for this organization type.` (captured for `global` and `us`).

| Value sent, from a Messages client or `payload_extras` | What routectl does after that refusal |
| --- | --- |
| `"global"` | retries once on the same target without the field, remembers the refusal for that provider entry and model, and leaves `"global"` out of later requests there |
| anything else, such as `"us"` | never removes it: the field goes out as sent, also while the refusal is remembered. The next target of the chain is then tried; with none left, the client gets the provider's error |

`global` is the default Anthropic documents, so leaving it out asks for the same. Any other value asks for a place, at another price for `us`. The table holds for every refusal of the field itself, `inference_geo: Extra inputs are not permitted` included. A refusal in other words, for example of a value a workspace does not allow, is returned unchanged: without the field the workspace's own default would apply. The remembered refusal expires and is tried again like that of any other unknown field ([CONFIGURATION.md](CONFIGURATION.md#learned-capability-tempo-capability)), and a target that accepts the field still receives it.

**Which targets are sent a Messages client's region.** `anthropic-messages`, `bedrock-invoke`, and `bedrock-converse` with a Claude model carry the field. A target of another format has no such field and gets the request without it: after a refusal, after any other failure that moves the chain on, and when it is the first target. To keep a region, use a chain whose targets all carry the field.

- On `openai-chat` and `openai-responses` the loss is counted once per request as `foreign_dialect_extra` on that target's lane and stored with the usage row; the key is named at DEBUG. `bedrock-converse` with a non-Claude model does the same as `anthropic_format_unrepresentable`. `gemini` counts it as the policy action `ingress_extra_withheld`, which is not stored with the usage row.
- A value in `payload_extras` replaces the client's own on the targets it is set for, `"global"` included.
- A token count on `anthropic-messages` never carries the field. One on `bedrock-invoke` or `bedrock-converse` carries it as the request itself would.

### claude-code attribution headers (`X-Claude-Code-*`)

Anthropic's gateway compatibility guide
(<https://code.claude.com/docs/en/llm-gateway-protocol#request-headers>,
read 2026-12-05) lists `x-claude-code-session-id`,
`x-claude-code-agent-id` and `x-claude-code-parent-agent-id` among the
headers Claude Code sends. It says of them: "The rest the gateway may
consume for routing, attribution, and tracing, and need not forward."
Forward them when you want Anthropic to receive them. On an Anthropic
Messages request routectl captures every `x-claude-code-*` header. It
sends a captured header on to an Anthropic API provider only when the
name is on that provider's `forward_client_headers` allowlist:

```toml
[providers.anthropic-default]
format      = "anthropic-messages"
base_url    = "https://api.anthropic.com"
credential  = "oauth://anthropic"
auth        = "bearer"
forward_client_headers = [
    "x-claude-code-session-id",
    "x-claude-code-agent-id",
    "x-claude-code-parent-agent-id",
]
```

Default is empty (drop everything captured) -- safe-by-default for
new providers. Future Anthropic-namespace additions are NOT
auto-forwarded; the operator opts each name in. Synthesizing
client-supplied identifiers in routectl is intentionally out of
scope: synthesizing identifiers on a personal-use claude.ai proxy is
TOS-adjacent, and the operator can already inject any static
identifier via `header_extras` if they want a static value.

### Bedrock (any region)

Both `format = "bedrock-invoke"` (Anthropic Messages body) and
`format = "bedrock-converse"` (AWS Converse) are wired for Anthropic
models on Sonnet/Haiku/Opus. Both shapes forward the client's thinking
object and repair and learn a refused thinking type per lane (see
[Anthropic Opus 4.7+](#anthropic-opus-47-and-any-future-adaptive-thinking-models)).

**Betas and body fields pass through.** routectl keeps no Bedrock
allowlist: every client `anthropic_beta` flag and every body field an
Anthropic client sends reaches AWS, so a flag or field Anthropic adds
needs no routectl release. A body field a Chat or Responses client sent
is spelled for another vendor and is dropped (counted as
`foreign_dialect_extra`).
The router withholds, per lane, a small shipped seed of betas Bedrock
rejects (`advanced-tool-use-2025-11-20`, `advisor-tool-2026-03-01`,
`prompt-caching-scope-2026-01-05`; applied even with `[capability]
enabled = false`) plus every beta flag it learned that lane rejects. On
`bedrock-converse` it withholds every client beta from a model
whose id is provably not Anthropic (GPT, Nova, Llama, ...), since those
models refuse the `anthropic_beta` field itself; the operator floor still
ships. Those models refuse every Anthropic bag key, so the Converse egress
sends them only what the operator set (its `payload_extras` keys with the
operator's value, and its beta pins) and withholds the rest (thinking,
`output_config`, `cache_control`, any other client field), counting the
loss once per request as `anthropic_format_unrepresentable`. An
inference-profile ARN proves no vendor and gets neither treatment. A rejection that names its client
betas is repaired by the router's learning engine, which re-sends once
without those flags within the request's shared repair budget, and once
an attempt without them succeeds the flags become learned `beta:<flag>`
negatives: persisted
across restarts, decaying after 48 hours into one re-probe, visible in
`routectl doctor`, and removable with `routectl capability purge
<provider#upstream> beta:<flag>`. The same purge lifts a seeded flag on a
routed lane until the upstream rejects that flag again there, or the
lane's provider entry is removed or moves to a `format` with another
family token. To pin a
decision, put the flag under `[capability.overrides.<provider>]`:
`unsupported = ["beta:<flag>"]` never sends it, `force_supported`
always does. The operator floor (betas pinned in provider or model
`header_extras["anthropic-beta"]`) is always sent, once each. Code that calls
the Bedrock provider directly, without the router, gets no seed and no
beta repair.
Two body fields never ship: `mcp_servers`, and a `tool_choice` left
with no non-empty `tools`. Use
`ROUTECTL_LOG=routectl_providers::bedrock=trace` to see what is sent.
See
[CONFIGURATION.md](CONFIGURATION.md#bedrock-which-client-betas-reach-aws)
for the detail.

**Invoke: mid-conversation system turns ride in place.** With a top-level
`system` in the request, `bedrock-invoke` sends each `role: "system"` turn
from an Anthropic Messages client at its own position in `messages`, text and any `tool_addition` /
`tool_removal` blocks verbatim, the way anthropic-api and Bedrock Mantle
Anthropic do. A 2026-11-10 capture saw InvokeModel accept such a turn on
every Claude model it tried. With no top-level `system`, only the leading
run of system turns (those before the first other turn) is lifted into
`system`, and each later turn is placed as on anthropic-api: in place where
the Messages API accepts a system turn (before an assistant turn or at the
end), and, for a request that did not come through the Anthropic ingress,
as content of the adjacent user message where it would stand directly
before a user turn, or, when
that user message cannot hold the whole turn, lifted into `system` after
the leading run. Beside a top-level `system`, the same placement applies,
for such a request, to a leading turn that stays in `messages` (one with a
non-text part, or a Codex item carrying its `id`): it never ships as a
`role: "system"` message directly before the first user turn. The client's
`mid-conversation-system-2026-04-07` and
`mid-conversation-tool-changes-2026-07-01` betas pass through like every
other client flag, and routectl never adds them. A model that does not take
tool changes answers `tool_addition/tool_removal is not supported on this
model`: the router strips the blocks, keeps the turn's text, and re-sends
once within the request's repair budget. When that retry succeeds, the lane
learns `tool_changes` (persisted, decaying into a re-probe after 48 hours,
removable with `routectl capability purge <provider#upstream>
tool_changes`), and later requests on the lane have the blocks stripped
before they are sent. A 4xx other than 429 on a body carrying a system turn logs
`bedrock-invoke 4xx on a body carrying mid-conversation system turns` with
the status, the turn count and whether the mid-conversation-system beta was
sent.

**RPM bucket semantics for shared Bedrock providers.** Runtime state
(circuit breaker + RPM token bucket) is keyed by `[models.X]`
nickname, not by `[providers.X]` name. This is the right semantic for
breakers (a flaky model on one Bedrock provider should not trip the
breaker for siblings), but it means `rpm_limit` is per-model:
`rpm_limit = 60` on a provider serving 3 `[models.X]` rows admits up
to 180 RPM in aggregate to the underlying Bedrock account. Operators
with tight Bedrock service quotas should size `rpm_limit` per the
per-model budget, or split sensitive models across multiple
`[providers.X]` blocks (e.g. distinct `[providers.bedrock-sonnet]` /
`[providers.bedrock-haiku]` entries) to keep buckets isolated.

**Converse: unsupported request features.** The Converse egress models
the common request surface; a handful of features have no routectl
request knob:

- **Guardrails.** No `guardrailConfig` request surface, so Converse is
  unsuitable for guardrail-dependent workloads. The passive
  `guardrail_intervened` stopReason still passes through on responses --
  only the request-side attachment is missing.
- **URL-shape images and non-base64 / `file_id` documents.** Dropped
  with a diagnostic; the JSON Converse wire carries only inline base64
  bytes. Send images and documents as base64 data URIs. A `text`-source
  document with citations enabled is the one exception: it ships its body
  verbatim as `source.text`, because Converse rejects `source.bytes` on a
  cited text document. Without citations it still ships as base64 bytes.
- **`video`.** Not modeled as a typed block, but not dropped either: an
  unmodeled block preserved from a prior response turn passes through
  verbatim as a single-key union and AWS validates it (the caller owns the
  outcome). This is the escape hatch, not a drop.
- **Search results a client sends.** A Messages client's `search_result`
  block goes out as Converse's own `searchResult`, with its `source`, `title`,
  texts and, when it asks for them, `citations`. The block needs a `source` and
  a `title` that are not empty and a `content` list of texts only; any other
  goes out as it is. In a message the block always goes out this way. In a
  tool result it does only where Converse takes it: the tool result holds
  search results alone, it is not an error, and its search results have the
  same citations setting as the first ones sent in the request. Otherwise that
  tool result goes out as JSON data, and the model reads the search results but
  cannot cite them. Converse refuses mixed tool results, failed ones and mixed
  settings. A model that does not take the block answers `This model doesn't
  support the searchResult field for user messages. Remove searchResult and try
  again.` routectl then sends the request once more with the search results of
  its tool results as JSON data, and once that is
  [proven](CONFIGURATION.md#learned-capability-tempo-capability) sends that
  target JSON data from the start. A refusal in other words is answered the
  same way but not remembered. A request that also holds a search result in a
  message is not sent again, since that one has no other form.
- **Citations in a reply.** The text of a `citationsContent` block reaches
  every client as ordinary answer text, in its place, whole and streamed. A
  Messages client also gets the citations of documents and search results on
  that text: `documentChar` as `char_location`, `documentPage` as
  `page_location`, `documentChunk` as `content_block_location` and
  `searchResultLocation` as `search_result_location`. Positions are passed on
  as Bedrock sends them, and a document's index counts the documents Bedrock
  was sent. When routectl left a document out of the request, it is not the
  index in the client's own request. A search result's index counts the
  `searchResult` blocks Bedrock was sent, in messages and tool results alike:
  one that went out as JSON data is not counted, so the index of a later one is
  lower than its place in the client's own request. Every other citation is left out: one of
  a web page, one without a member the Messages format requires, one with a
  position that is not an integer of 0 or more, one on a block with no text, and
  one that waits for its block's text past 256 KiB a block or 4 MiB a reply. Chat and Responses clients get no
  citations. A reply that lost some counts once as
  `citation_unrepresentable`. When a client sends the reply back, Converse
  gets its text without the citations. So does a Chat Completions, Responses or
  Gemini target; a Messages target gets the citations too.
- **`promptVariables` / `requestMetadata` / `performanceConfig`.** Not
  exposed; no request surface.

`thinking.display` is supported: the caller's value forwards verbatim in
the `additionalModelRequestFields` bag on both the `enabled` and the
`adaptive` thinking shape, and an absent `display` stays absent (the
upstream default is model-dependent). Converse accepts and honors
`"summarized"` and `"omitted"` on both shapes. `"updates"` is gated
upstream behind the `thinking-display-updates-2026-08-18` beta, so routectl
adds that flag to the bag's `anthropic_beta` whenever the shipped bag
carries `display: "updates"` -- even when the router withholds it from
the lane -- and never when a forcing `tool_choice` has stripped thinking. Any
other value forwards unchanged with no beta, and upstream rules on it.

**Converse: a refused `temperature` is dropped and learned.** Some models
on Converse answer a request carrying `temperature` with a 400: `This
model doesn't support the temperature field. Remove temperature and try
again.` routectl retries once on the same target without `temperature`.
Once the drop is
[proven](CONFIGURATION.md#learned-capability-tempo-capability), the lane
learns it, and later requests to it go out without the field and draw
no 400. A retry that fails in any other way learns nothing. Only that exact
message is read, also with `field for user messages` in place of `field`; a
different wording repairs nothing.

**A `max_tokens` above the model's limit is clamped and learned.** Some
models on Converse refuse a client `max_tokens` above their output limit:
`The maximum tokens you requested exceeds the model limit of N. Try again
with a maximum tokens value that is lower than N.` routectl reads N from
both positions, uses it only when the two agree and N is nonzero and below
the value sent, and retries once on the same target with `max_tokens`
lowered to N. The repair is recorded as `repaired_lossy`, because the
client asked for more. When N is 4096 or more and is
[proven](CONFIGURATION.md#learned-capability-tempo-capability), the lane
learns N as its output
ceiling (`ceiling:N`), and a later request whose limit is above N
is lowered to N before it is sent. A stored ceiling never raises a limit:
a request at or below N ships unchanged. The ceiling recovers by decay
only: it acts for
[`decay_hours`](CONFIGURATION.md#learned-capability-tempo-capability) (48
hours by default) and is never canaried, and the first refusal after it
lapses learns the limit again. A refusal of the learned limit that names a
lower one replaces it on the same terms. A retry that fails in any other way
learns nothing, a fallback target still receives the client's original limit,
and a refusal that arrives after a stream has delivered content is not
repaired. Converse sends no `maxTokens` the client did not send, so on
Converse only a client value is ever clamped. The same ceiling applies on
`anthropic-api` and on Invoke to the Anthropic refusal `max_tokens: SENT >
N, which is the maximum allowed number of output tokens for <model>`.
There it can also lower the `max_tokens` routectl fills in for a client
that sent none (see
[the output ceiling](CONFIGURATION.md#context-window-and-output-ceiling));
lowering that fill is lossless, since the client asked for no particular
limit. On a Bedrock Mantle sub-lane field repair acts only on the rows
a refusal captured on that sub-lane grounds: this ceiling and the
thinking type (`enabled`, `disabled`, `adaptive`) on the Anthropic lane; the `top_p`, `presence_penalty` and `frequency_penalty` drops on
the Chat Completions lane (`temperature` is not admitted: its refusal
there carries the `unsupported_value` code, which on `openai-compat` field
repair acts on for an effort of `none` alone); the `minimal` and `max` effort levels on the
Responses lane; and an effort of `none` on both. A refused level of Chat
Completions `reasoning_effort` other than `none` reaches the client.

**An output limit below the model's minimum is raised, and not learned.** Some
models refuse a very small limit: `Invalid 'max_output_tokens': integer below
minimum value. Expected a value >= 16, but got 1 instead.` The text comes from
public user reports for the direct OpenAI Chat and Responses APIs and for
Converse, not from our own captures; the field may also read `max_tokens` or
`max_completion_tokens`, and need not be the name that was sent. routectl
retries on the same target at the minimum named, only when that is the whole
message (Converse's own prefix aside), the body that was sent carries an output
limit, the number after `got` is that limit, and the minimum is not above the
model's `max_output_tokens`, or 64000 when none is set. The repair is recorded as `repaired_lossy`. Nothing is
learned, so a client that always sends such a limit pays one extra call for
each repair, on every request, and a learned upper limit stays as it was. Bedrock Mantle, Invoke and
the Anthropic API are not covered: no report shows the text there.

**A thinking budget below the model's minimum is raised, and not learned.**
Claude models refuse a small budget: `thinking.enabled.budget_tokens: Input
should be greater than or equal to 1024`. The text comes from public user
reports for the Anthropic API and for Bedrock, not from our own captures.
routectl sends a Messages client's budget as it is and, on the Anthropic API,
Invoke and Converse, retries on the same target at the minimum named. It does
so only when that is the whole message (Converse's own prefix aside), the body
that was sent carries a whole-number budget below the minimum, and the minimum
is below the output limit sent, for a token count the limit the completion
would carry. A missing, negative or fractional budget, or one sent as a
string, is not raised, and neither is one refused in a message with anything
after the number, such as an id a relay adds: such a refusal is handled like
any other, by a fallback target or else as the provider's error. The repair
of a completion is recorded as `repaired_lossy`; a token count records no
such finding. Nothing is learned, so such a client pays one extra call for
each repair, on every request. Bedrock Mantle and Vertex are not covered.

**Example provider + model:**

```toml
[providers.bedrock]
format     = "bedrock-invoke"
cloud      = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth       = "aws-sigv4"

[models.sonnet]
provider = "bedrock"
upstream = "us.anthropic.claude-sonnet-5-6"
```

### OpenRouter

Default works. Two niceties to set:

```toml
[providers.openrouter]
format = "openai-chat"
base_url = "https://openrouter.ai/api/v1"
credential = "env://OPENROUTER_API_KEY"
auth = "bearer"
header_extras = {
  "HTTP-Referer" = "https://github.com/your/project",
  "X-Title" = "your-project-name"
}

[models.ds-or]
provider          = "openrouter"
upstream          = "deepseek/deepseek-v4-flash"
reasoning_dialect = "openrouter"
```

OpenRouter uses `HTTP-Referer` to identify your app in its rankings and `X-Title` as the app's display name (<https://openrouter.ai/docs/app-attribution>, read 2026-12-05).

**Prior-turn reasoning**: with the `openrouter` dialect, `history_reasoning = "auto"` (the default) sends each assistant turn's prior reasoning as `reasoning_details`, with no legacy `reasoning` key. A `reasoning_details` array the client sent back goes out as it came; plain-text reasoning (`reasoning` or `reasoning_content`, for example from Hermes) goes out as one `{"type": "reasoning.text", ...}` entry, so it is never dropped. This holds for library callers too, which before got the canonical `reasoning` string. Plain text on a turn whose `reasoning_details` array does not already hold it is the one case dropped; it is counted as `history_reasoning_stripped`.

**Conversation id**: on an `openai-chat` entry whose `base_url` is on `openrouter.ai`, a request that has a conversation key carries a body field `session_id` set to the lowercase hex SHA-256 of that key; a request without one gets nothing added. A key routectl derives from the conversation's opening, when the harness sends no conversation id, counts as a key. routectl adds no `session_id` when the body already carries `session_id` or `prompt_cache_key` (from the client or from `payload_extras`), or when the entry's `header_extras` names `x-session-id`. See [CONFIGURATION.md](CONFIGURATION.md#conversation-id-sent-upstream).

### opencode (opencode.ai)

An `openai-chat` entry whose `base_url` is on `opencode.ai` (the DeepSeek example above uses `https://opencode.ai/inference/go/openai/v1`) sends an `x-opencode-session` header on every chat-completion request (the `routectl provider probe` model list gets none). Its value is the lowercase hex SHA-256 of the request's conversation key. When the harness sends no conversation id, that key is usually the one routectl derives from the conversation's opening, so every turn of a conversation sends the same value. A request that stays keyless (an availability probe, a request with no user message, or any request when routectl has no salt) gets a random id of the same shape, new on every upstream call. A value for `x-opencode-session` in the entry's `header_extras` replaces it. See [CONFIGURATION.md](CONFIGURATION.md#conversation-id-sent-upstream).

### OpenAI / o-series / GPT-5

Default works. The OpenAI dialect maps canonical `reasoning.effort` -> wire `reasoning_effort`, and sends `"none"` for a client that turns thinking off in any form ([CONFIGURATION.md](CONFIGURATION.md#thinking-turned-off-on-an-openai-format-provider)).

One rule picks the ids that get the modern chat-completions shape: the id, lowercased with at most one leading `openai.` removed, starts with `gpt-`, `o1`, `o3` or `o4`, or the lowercased id contains `reasoner`. Those ids leave with `temperature`, `top_p`, `presence_penalty`, `frequency_penalty`, `logprobs` and `top_logprobs` dropped, and on the OpenAI dialect `max_tokens` is sent as `max_completion_tokens`. The rule covers every `gpt-` id, so older chat models (`gpt-4o`, `gpt-5-chat-latest`, `gpt-5.4`, `gpt-5.5`) and the open-weight `gpt-oss-*` lose sampling params on chat lanes too. Bedrock Mantle's `openai.gpt-5.6-terra` matches as `gpt-5.6-terra`; `openai/gpt-5` (an OpenRouter-style slug) and `openai.openai.gpt-5` do not.

The rule reaches only the `openai` and `deepseek` reasoning dialects; the DeepSeek dialect drops the sampling params and does not rename `max_tokens`. `vllm`, `raw-think-tag`, `openrouter` and `passthrough` send the sampling params and `max_tokens` as the client sent them. `openai` is the default `reasoning_dialect`, so a self-hosted `gpt-oss-*` that should keep its sampling params needs `reasoning_dialect = "vllm"` set on its model. For gpt-5.6 and later, prefer a Responses lane (`format = "openai-responses"`): sampling and output-limit handling there do not depend on this rule.

For an id outside the rule, routectl learns the drop. An `openai-compat` upstream that answers `Unsupported parameter: '<name>' is not supported with this model.` or `Unknown parameter: '<name>'.` (or names it in `error.param`) for `temperature`, `top_p`, `presence_penalty` or `frequency_penalty` gets one retry on the same target without that parameter. When the retry succeeds, or is refused for another parameter it still carries, the lane learns the drop and later requests to it go out without the parameter; a request carrying several refused parameters is repaired one parameter per retry, within the request's allowance of five repairs. `logprobs` and `top_logprobs` are not learned. A server on this machine gets the same retries but the refusal is not learned, so its later requests carry the parameter again ([CONFIGURATION.md](CONFIGURATION.md#learned-capability-tempo-capability)).

**A temperature out of range is moved to the nearest allowed value, and not learned.** Two refusals are known, one captured from DeepSeek and one from OpenRouter: `Invalid temperature value, the valid range of temperature is [0, 2] (request_id: ...)` and `Expected temperature to be at most 2, received 5`. On an `openai-chat` provider other than Bedrock Mantle, routectl retries on the same target at the bound the value passed, under the conditions in [CONFIGURATION.md](CONFIGURATION.md#context-window-and-output-ceiling), which also says what happens while a learned drop is tested again. It does so only when one of these is the whole message, `error.param` is missing, null or `temperature`, and the body that was sent carries a temperature the message excludes. The first form needs its request id; the second must repeat the value that was sent, compared as a number. Each bound must be a plain decimal from 0 to 2 with at most three decimals. One of these forms whose range allows the value sent, or that repeats another value, changes nothing, even with `error.param` `temperature`; a message that is not exactly one of them goes through the ordinary classifier like any other refusal. A repair that is proven is recorded as `repaired_lossy`. Nothing is learned, so a client that always sends such a value pays at least one extra call each time. An operator's `payload_extras` cannot set `temperature`, so the value moved is always the client's. Ranges for `top_p` and the penalties are not read, and neither is a refusal that names one accepted value instead of a range.

```toml
[providers.openai]
format = "openai-chat"
base_url = "https://api.openai.com/v1"
credential = "env://OPENAI_API_KEY"
auth = "bearer"

[models.o3]
provider          = "openai"
upstream          = "o3"
reasoning_dialect = "openai"
```

**Conversation id**: on `api.openai.com`, both an `openai-chat` and an `openai-responses` entry send the body field `prompt_cache_key`, set to the lowercase hex SHA-256 of the request's conversation key, only when the request has one (a key routectl derives from the conversation's opening counts) and neither the client nor `payload_extras` already set `prompt_cache_key`. An `openai-responses` API-key entry on any other host gets no such field added. See [CONFIGURATION.md](CONFIGURATION.md#conversation-id-sent-upstream).

### Images given by file id

A Responses client can name an uploaded image by `file_id` instead of `image_url`. Only the upstream that holds the file can resolve the id.

- **`openai-responses`** (API key, ChatGPT login, Bedrock Mantle): the `input_image` goes out with the `file_id` and `detail` the client sent, in messages and in tool outputs. routectl does not check that the upstream knows the id: an id uploaded to another account or vendor is that upstream's error to report. An image by file id in an assistant message is refused: send it in a user message.
- **`anthropic-messages`, `bedrock-invoke`, `bedrock-converse`, `openai-chat` and `gemini`** (the last under development, not ready to use): routectl refuses the request with a 400 that says where the image is, and does not call the provider. Send the image as a URL or a data URI. The refusal is per target, so a fallback chain goes on to its next entry, and it counts under `unrepresentable` in `rc_request_refused_local_total`.

A Chat Completions client's own `image_url` object is forwarded unchanged to an `openai-chat` provider, whatever it holds. The Bedrock Mantle surface is the exception: it refuses an `image_url` object with no https or data URL.

### Web search from a Codex client (`anthropic-messages`)

A Responses client's hosted search is sent as Claude's `web_search_20250305`; see [CONFIGURATION.md](CONFIGURATION.md#a-codex-web-search-on-a-claude-target) for what carries over. What is particular to Claude:

- Later versions of the tool run through code execution by default. The one sent searches directly.
- Claude always searches the live web. A search limited to cached pages, Codex's default outside full access, becomes a live one, and so does one limited to indexed pages.
- On a Claude login routectl prefixes a client's function names with `mcp__` and sorts the tools by name. The search tool keeps its name, and beside it the tools are not sorted: they go out in the order Codex sent them. The prompt cache still matches when a client keeps that order between turns, and does not when it changes it.
- Claude can end a turn that searches with `pause_turn` and expects to be called again to go on. A Responses client sees the reply as `incomplete`; routectl does not call again. By its source code, Codex then shows the text so far and stops the turn with an error; this has not been seen with a provider.
- The tool is part of the cached prompt. After an upgrade the first request of a Codex conversation writes its cache again, and so does the first one after Claude refused the tool and routectl left it out.

Checked once with a Claude login, one model and streamed replies: the search ran, its source link arrived, and the next turn was accepted. A whole reply, an API key and domain filters were tested against synthetic replies only.

### Web search from a Claude client (`openai-responses`)

A Messages client's search tool is sent as OpenAI's `web_search`; see [CONFIGURATION.md](CONFIGURATION.md#a-claude-web-search-on-an-openai-target) for what carries over. What is particular to OpenAI:

- A `web_search_call` item names the pages it found only when `include` holds `web_search_call.action.sources`. routectl adds it when it converts a search. If you set `include` in `payload_extras`, add the entry yourself.
- A page's title is only in the `url_citation` of the text that cites it, which a stream sends after the search. A streamed search therefore shows the address as the title.
- `max_tool_calls` limits all built-in tools together, so it stands for `max_uses` only when search is the one built-in tool. It is not sent on the ChatGPT login: whether that login takes it is not known, and a refusal would fail every search.
- One item can also mean that a page was opened (`open_page`) or searched within (`find_in_page`). Those are not searches: they are neither shown nor counted.

Checked with the ChatGPT login, one model and streamed replies: an offered and a forced search ran and their pages arrived. Whether a blocked domain is left out was not looked at. A whole reply and an API key were tested against synthetic replies only.

### chatgpt-oauth (`openai-responses` provider, `chatgpt.com/backend-api/codex` surface)

The chatgpt-oauth lane is an `openai-responses` entry whose `base_url` is on `chatgpt.com`; that destination selects the ChatGPT request shape. The provider **mimics the codex CLI client header contract** only when its credential is routectl's own codex login (`oauth://codex`) on that host. Any other Responses provider (an api-key entry on another host, Bedrock Mantle, or a `chatgpt.com` entry carrying an `env://` / `file://` token) sends no codex identity headers and no codex User-Agent; a `chatgpt.com` entry with such a token still speaks the ChatGPT request shape. routectl matches that contract on requests to the Codex / ChatGPT-Pro responses API: the User-Agent literal, the `originator` value, the per-process identity headers, and the OAuth refresh client's own header set are the ones the codex CLI sends. If any of these values drift, the upstream may reject requests or require re-authentication (vendor behavior, not re-verified for this release).

**Client version**: the codex CLI version routectl claims on the wire has a pinned default baked into the build, overridable WITHOUT a rebuild via the `codex_version` knob (see [CONFIGURATION.md](CONFIGURATION.md#codex_version-client-identity-override)). The knob only sets the version segment; the User-Agent and `version` identity header derive from it single-sourced, so egress and the OAuth refresh client can never diverge from each other. Use it to track a newer upstream codex release the moment it lands rather than waiting for a routectl release. What a stale version looks like, and what is promised about it, is in the [support policy](SUPPORT.md#client-versions).

**Cloudflare cookie jar**: the `chatgpt.com` surface sits behind Cloudflare and pins `__cf_bm`, `_cfuvid`, `cf_clearance`, etc. on first contact. The provider attaches a persistent jar (default path `$XDG_CONFIG_HOME/routectl/cookies/chatgpt.json`, else `~/.config/routectl/cookies/chatgpt.json`, mode `0600`; override via `ROUTECTL_COOKIE_FILE`) so a cold-start does not pay the challenge cycle on every request. The jar is allowlist-filtered to Cloudflare service-cookie names on both load and save, so a stale on-disk file or a hostile Set-Cookie cannot smuggle account / session cookies into the persistence slot.

**Refresh tracing**: the OAuth refresh path emits `tracing::debug!` lines tagged with `refresh_token_sha8` (8 hex chars from `sha256(token)[..4]`) so operators can correlate a 401 across logs without ever surfacing a token VALUE. The success line carries `status`, `new_refresh_token_present`, `new_refresh_token_sha8` (`-` when the response held no new refresh token) and `expires_in`; on failure, `tracing::error!` carries `status`, `error_kind` (`refresh_expired` / `token_endpoint` / `network` / `other`), and `prior_refresh_token_sha8`, which holds the same value the pre-POST line logged as `refresh_token_sha8`. The failure path deliberately does NOT echo any portion of the upstream response body: token-endpoint error envelopes can echo the submitted refresh_token, and logging the body verbatim would defeat the bearer-redaction contract. Non-refresh error paths still carry the truncated body in the human-readable error returned to the caller.

**Conversation id**: an `openai-responses` entry on `chatgpt.com` sends the body field `prompt_cache_key`, set to the lowercase hex SHA-256 of the request's conversation key, only when the request has one (a key routectl derives from the conversation's opening counts) and neither the client nor `payload_extras` already set `prompt_cache_key`. This is unchanged Codex behavior for a request that carries a client conversation id. See [CONFIGURATION.md](CONFIGURATION.md#conversation-id-sent-upstream).

**Models an account may not use**: the backend refuses some models per ChatGPT account, with a 400 `invalid_request_error`, code `model_not_found` and the same sentence in `error.message` and a top-level `detail`. routectl then tries the next target, including another account on the same endpoint, and tries the refused account last for that model until the restriction ends. Other 400s keep their usual reach. See [CONFIGURATION.md](CONFIGURATION.md#a-model-one-codex-account-may-not-use-model_access).

**System turns in `input[]`**: the ChatGPT backend refuses a `role: "system"` message in `input[]` (HTTP 400 `System messages are not allowed`). Only the leading run of system turns joins `instructions`; every other system turn (a later one, or a leading one with an image or unmodeled members) rides `input[]` at its position as `role: "developer"`, the role Codex sends, so `instructions` stays the same from turn to turn. For a Responses client a leading turn that was kept for its member stays at its position also when the provider refuses that member and routectl leaves it out. The `api-key` and `bedrock-mantle` surfaces send such a turn as `system`, or as `developer` when the client sent a developer item.

**Empty optional arguments**: the chatgpt-oauth model sometimes fills an optional tool argument it has no value for with `""` (a file reader's page range, say), which a client validating against its own schema rejects. On complete and streamed responses routectl removes such an argument from the returned call when it is top-level, its value is exactly `""`, the tool's schema lists it in `properties`, and not in `required`; everything else, including a tool with no `properties` object, passes through unchanged. Counted once per request as `codex_empty_optional_dropped`, whichever path dropped it (see [LOGGING.md](LOGGING.md)). On a stream, a call to a tool whose schema has at least one property not listed in `required` no longer streams its arguments incrementally: they are held until the call ends and then sent in one chunk, filtered (byte for byte when nothing was removed). Calls to other tools still stream as they arrive. The `api-key` and `bedrock-mantle` surfaces are not filtered and stream as before.

For the full header-by-header contract, the upstream source-of-truth
pin, and the maintenance protocol for tracking codex releases, see
[WIRE-GOTCHAS.md](WIRE-GOTCHAS.md) "chatgpt-oauth client-identity
surface" -- that is contributor material; the two knobs above
(`codex_version`, `ROUTECTL_COOKIE_FILE`) are the operator surface.

### Reasoning replay is per-LANE, not per-model (`openai-responses`)

Every `openai-responses` lane speaks the same wire shape, but the lanes
do NOT validate replayed reasoning the same way, and their validators
reject each other's artifacts. The lane follows the entry's destination:
`chatgpt-oauth` is a `base_url` on `chatgpt.com`, `api-key` is any other
`base_url`, and `bedrock-mantle` is `cloud = { name = "aws", ... }`.

| Lane | What its validator checks | What it ignores |
|---|---|---|
| `chatgpt-oauth`, `api-key` (one id-validating family) | the reasoning item id | the encrypted content |
| `bedrock-mantle` (content-validating family) | the encrypted-content prefix | the item id |

The asymmetry is the trap: **both families mint identically shaped item
ids**, so inspecting an id can never tell you which lane produced an
artifact, and an artifact that looks perfectly well-formed to one lane
earns a hard 400 from the other. The only usable signal is the format
tag stamped on the artifact when it was produced.

Consequences an operator can observe:

- Replaying reasoning captured on one family toward the other lane is
  proven-incompatible. The egress STRIPS those artifacts before dispatch
  rather than shipping a request the upstream will reject. Reasoning
  quietly not being replayed across a cross-family fallback hop is
  expected behavior, not a bug.
- Within a family, replay is portable: an artifact captured on
  `chatgpt-oauth` replays onto an `api-key` lane and vice versa.
- On `bedrock-mantle`, reasoning also belongs to the AWS account that
  made it: another account refuses it with a 400 whose message starts
  with `encrypted reasoning was created for a different account or
  provider`. routectl then asks the same target once more without the
  reasoning items of earlier turns, their summaries and the account's own
  items included, whichever client sent them, and changes nothing else.
  It learns nothing from this refusal, because the account does accept
  its own reasoning. **As long as a conversation still holds the other
  account's reasoning, each turn costs one refused call before it is
  served.**
- Artifacts that name no lane (older histories carrying the
  compatibility tag `openai-responses-v1`, which is also how reasoning
  from a Responses client arrives, or a tag this build does not
  recognize) are not established either way. They are carried
  optimistically ONCE -- that is how an unproven pair gets settled from
  a real upstream verdict. If the upstream rejects the carry, recovery
  is the router's job, not the provider's. A refusal of another account's
  reasoning settles nothing, so they are carried again on the next turn.
  Each lane stamps its own tag on the reasoning it produces, streamed or
  not, so new reasoning joins that population only when a Responses
  client sends it back.

If you route the same conversation across lanes from different
families, expect prior-turn reasoning to be dropped on the crossing hop.
Keeping a conversation's fallback chain inside one family preserves
replay, except between two Bedrock Mantle accounts.

**What each lane stamps on the reasoning it produces:**

| Lane | Emitted format tag |
|---|---|
| `chatgpt-oauth` | `codex-oauth` |
| `api-key` | `openai-apikey` |
| `bedrock-mantle` | `bedrock-mantle` |

The tag is an observation of which lane minted the artifact, so it is
never wrong and never needs a vocabulary migration. Both egress paths --
non-streaming translation and the SSE state machine -- derive it from
the same lane mapping, so the two paths agree tag-for-tag.

`openai-responses-v1` is RECOGNIZED BUT NEVER EMITTED: readers keep
accepting it because in-flight client histories carry it, but no egress
mints it any more. Reintroducing it as an emitted value would put three
mutually incompatible lanes back under one tag and make an artifact's
origin unrecoverable.

### Gemini (native, `format = "gemini"`)

The native Gemini egress (`generateContent` / `streamGenerateContent`)
replaces the older openai-compat shim. It talks the Gemini REST wire
shape directly, so it does not coerce requests through the OpenAI
schema first.

**Under development, not ready to use.** The format parses and routes,
but it has not been validated against the live upstream for this
release.

**Auth model (decision):** API key only (`auth = "x-goog-api-key"`), sent
as the `x-goog-api-key` HTTP header (NOT `Authorization: Bearer`). The
key is resolved per request from `credential`, so a `file://` source can
rotate it without a daemon restart. Vertex AI / Google OAuth (ADC,
service accounts) is explicitly NOT implemented; a Vertex `cloud` value
is documented as a planned shape only (see
[CONFIGURATION.md](CONFIGURATION.md#base_url-and-cloud)).

**Model path shape:** the provider appends the model id and method to
`base_url`:

- non-stream: `{base_url}/models/{model}:generateContent`
- stream:     `{base_url}/models/{model}:streamGenerateContent?alt=sse`

`base_url` has no default; the public API is
`https://generativelanguage.googleapis.com/v1beta`.

**thinkingConfig mapping:** the canonical `reasoning` controls map to
`generationConfig.thinkingConfig`. The model id decides which field
carries the setting. routectl reads the number after `gemini-` in the
id: 3 or higher sends `thinkingLevel` (a word), and a lower number, or an
id with no such number, sends `thinkingBudget` (a token count). A request
never carries both.

| Canonical input | `thinkingBudget` (ids below `gemini-3`, or with no version number) | `thinkingLevel` (`gemini-3` ids and later) |
|---|---|---|
| `reasoning.enabled = false` | no `thinkingConfig` is sent (thinking off) | no `thinkingConfig` is sent (thinking off) |
| explicit `reasoning.max_tokens = N` | `N` verbatim | the level whose band holds `N`: up to 512 `minimal`, up to 1024 `low`, up to 8192 `medium`, above that `high` |
| `reasoning.effort = "<level>"` | the budget from the effort table (`none=0`, `minimal=512`, `low=1024`, `medium=8192`, `high=24576`, `xhigh=32768`, `max=128000`) | `none` and `minimal` send `minimal`; `low` sends `low`; `medium` sends `medium`; `high`, `xhigh` and `max` send `high` |
| an effort word outside that table | no `thinkingBudget` | no `thinkingLevel` |
| reasoning present, neither set | `-1` (dynamic: the model picks) | no `thinkingLevel` (the model applies its default) |

`includeThoughts` is set to `true` whenever thinking is on and
`reasoning.exclude` is not `true`, so thought summaries stream back and
lift into canonical `reasoning` / `reasoning_details[]`.

**thoughtSignature reasoning replay:** Gemini returns an opaque
`thoughtSignature` on thinking parts. routectl carries it on the
emitted `reasoning_details[]` entry (format tag `gemini-v1`). On a
follow-up turn the request translator replays prior-turn reasoning as
`thought` parts carrying that signature ahead of the assistant text, so
multi-turn thinking continuity is preserved.

**Structured-output mapping:** the canonical OpenAI-shape
`response_format` maps to `generationConfig`:

- `{type: "json_schema", json_schema: {schema}}` ->
  `responseMimeType: "application/json"` + `responseSchema: <schema>`,
  the schema first normalized by the same `clean_schema` pass tool
  `parameters` gets (`responseSchema` and
  `functionDeclarations[].parameters` are the same `Schema` proto, so a
  raw pydantic/zod schema would 400)
- `{type: "json_object"}` -> `responseMimeType: "application/json"`
  (no schema)
- anything else / absent -> neither field emitted, with a WARN
  breadcrumb so the dropped directive is observable

**payload_extras / safetySettings:** knobs the canonical schema does
not carry natively flow through `[providers.X] payload_extras` (merged
into the outbound body). The merge is TOP-LEVEL and shallow, and it
skips any key routectl assembles itself. The common usable one is
`safetySettings` (the per-category harm-block thresholds).

`generationConfig` is NOT reachable this way: routectl builds that
object (temperature, top_p, seed, penalties, response schema, thinking
config), so a `payload_extras.generationConfig` entry -- including
`generationConfig.topK` -- is dropped in full with a WARN naming the
key, and never reaches the wire. There is no nested merge, so no
individual field inside `generationConfig` can be set or overridden
from `payload_extras`.

```toml
[providers.gemini]
format      = "gemini"
base_url    = "https://generativelanguage.googleapis.com/v1beta"
credential  = "env://GEMINI_API_KEY"
auth        = "x-goog-api-key"
payload_extras = { safetySettings = [
  { category = "HARM_CATEGORY_HARASSMENT", threshold = "BLOCK_NONE" },
] }
```

**usageMetadata token accounting:** the Gemini `usageMetadata` block
maps to canonical `Usage`:

- `cachedContentTokenCount` -> `cache_read_input_tokens` (a stated zero is
  surfaced as zero; a missing field stays absent)
- `thoughtsTokenCount` -> `reasoning_tokens` (surfaced when non-zero)
- `cache_creation_input_tokens` is left `None`: routectl reads no
  cache-write count from `usageMetadata`.

#### Before/after fidelity: native Gemini vs the openai-compat shim

The native provider beats the prior openai-compat shim on four named
features:

| Feature | openai-compat shim (before) | native gemini (after) |
|---|---|---|
| **systemInstruction** | system prompt folded into a synthetic `system`-role chat message; the model treats it as a conversation turn, not a system directive | system content lifted into the native top-level `systemInstruction.parts` (no role), the shape Gemini expects |
| **thinkingConfig** | no native thinking control; effort / budget either dropped or coerced through an OpenAI-shape field Gemini ignores | `generationConfig.thinkingConfig` with `thinkingBudget` or, on `gemini-3` ids and later, `thinkingLevel` (see the mapping table above), and `includeThoughts` |
| **functionDeclarations** | tools coerced into OpenAI `{type:"function",function:{...}}` shape, then best-effort re-mapped; schema-drift risk | tools emitted as native `tools[].functionDeclarations[]`, the Gemini-native tool schema |
| **usageMetadata cache** | `cachedContentTokenCount` lost -- the shim's OpenAI-shape usage parse has no slot for it, so cache-read savings were invisible to usage accounting | `cachedContentTokenCount` surfaced as `cache_read_input_tokens`; `thoughtsTokenCount` surfaced as `reasoning_tokens` |

Net: the shim loses the system-prompt role distinction, all native
thinking control, the exact tool schema, and the cache-read token
count. Native gains all four, end to end.

#### Cloud Code (antigravity) egress mode (`format = "gemini-cloud-code"`)

`format = "gemini-cloud-code"` (in place of `"gemini"`) switches the
egress from the API-key `generativelanguage` surface to the Cloud Code
("antigravity") surface. The inner Gemini request/response/SSE
translation is REUSED UNCHANGED from the api-key path; only the
transport wrapper, auth, base, and project resolution differ.

**Under development, not ready to use.** routectl knows of no published
contract or compatibility promise for this Google surface. It is
exercised against wiremock in CI and has not been validated against the
live upstream for this release, so an upstream change can break it
between routectl releases.

**Auth model:** OAuth bearer, sent as `Authorization: Bearer <token>`
(NOT `x-goog-api-key`), with `auth = "bearer"`. The bearer is resolved
per request from an `oauth://antigravity` `credential`, so a refreshed
token rotates in without a daemon restart. A one-time `routectl login
antigravity` (live Google consent in a browser) mints the credential;
validation rejects any credential other than an `oauth://antigravity`
login on this format.

**Base + path shape:** `base_url` is required; write the DAILY Cloud Code
host, `https://daily-cloudcode-pa.googleapis.com` (what `routectl login
antigravity` writes). Consumer (non-GCP-ToS) accounts are expected to be
served there, and a permission or quota rejection from the production
host is a sign the entry may be on the wrong host (Google behavior, not
re-verified for this release).
Write `https://cloudcode-pa.googleapis.com` instead for a production seat (the managed
`oauth://antigravity` credential is accepted on no other host, so an
enterprise mirror is not reachable on this lane); an explicit value is
forwarded verbatim, never rewritten, and `config check` plus startup emit a WARNING when a
cloud-code entry pins the production host. There is exactly ONE base for
the lane and it carries every method -- `generateContent`,
`loadCodeAssist`, and `onboardUser` -- so a pin can never split
inference onto one host and onboarding onto another. The provider
appends the `v1internal` methods:

- non-stream: `{base_url}/v1internal:generateContent`
- stream:     `{base_url}/v1internal:streamGenerateContent`

**Request envelope + response unwrap:** the inner Gemini request body is
wrapped in a Cloud Code envelope `{project, request, model}` before
send. On the response, the Cloud Code surface wraps the payload in a
`response` field: routectl unwraps it on the non-stream body, and
unwraps it per SSE chunk on the stream path, so downstream translation
sees the same shape it would on the api-key path.

**Project-id resolution:** an operator-set `cloud_project_id` on the
provider entry wins outright -- it is read before the credential store's
cached id and before any onboarding call, so a cold request goes straight
to `generateContent`, and the value writes through to the seat's
persisted project id (two entries sharing a seat: last writer wins). With
the field unset, the `project` field is resolved on first use via
`loadCodeAssist`, falling back to `onboardUser` when loadCodeAssist does
not yield a usable project; the resolved id is cached persistently in the
OAuth credential record (`cloud_project_id`), so subsequent startups skip
the resolution round trip. If the upstream rejects the CONFIGURED id as a
project verdict (`PERMISSION_DENIED` or `NOT_FOUND`), that request fails,
routectl WARNs once per process naming the entry and the rejected id, and
latches the configured value off for the life of the process -- every
later request rediscovers through the ordinary cache / onboarding path,
and a restart re-trusts the field. There is no in-request retry, so a
wrong configured id costs at most one failed request per process. Quota
(`RESOURCE_EXHAUSTED`), `UNAUTHENTICATED`, 5xx, and transport failures
are not project verdicts and never latch. The onboarding calls carry the
same composed `User-Agent` as the inference calls plus the Cloud Code
control-plane headers.

**Client identity:** the `User-Agent` is composed, not a stored literal:
`antigravity/<ideVersion> <os>/<arch>`, where the platform pair is the
REAL host platform mapped into the reference client's vocabulary (macos
-> darwin, windows -> windows, x86_64 -> amd64, aarch64 -> arm64, x86 ->
386, anything else passed through). The same version and product name
feed the `onboardUser` metadata, so no wire value is spelled twice.

The pinned `ideVersion` is CAPABILITY-BEARING, not cosmetic: the upstream
gates the model catalog on it (Google behavior, not re-verified for this
release). Under a stale pin the newest model tier
disappears from `fetchAvailableModels` and inference against one of its
ids answers `404 NOT_FOUND` -- which reads as a bad model id, not as a
rejected client, so the loss is silent. There is no live version fetcher
behind the pin (adding upstream egress to discover it is a standing
non-goal), so it is refreshed BY HAND when the client updates. A
`user_agent` on the provider entry overrides the whole string if you need
to match a specific install without waiting for a release.

Ordered surfaces a version bump must touch:

1. Read the new value from the installed client's
   `resources/app/product.json`, key `ideVersion` -- NOT the app
   `version`, which tracks the VS Code base and moves independently.
2. `PINNED_IDE_VERSION` in
   `crates/routectl-core/src/identity/antigravity.rs`, plus every test
   literal in that module and the composed-UA assertion in
   `crates/routectl-providers/src/gemini/mod.rs`.
3. `SERVABLE_MODELS` in
   `crates/routectl-cli/tests/live_matrix/oauth_antigravity.rs` -- re-read
   the live catalog under the new pin and add whatever ids appeared.
4. The servable-set snapshot rows and date in
   [LIVE-MATRIX.md](LIVE-MATRIX.md#cloud-code-gemini-format--gemini-cloud-code-antigravity-oauth),
   with the live evidence for each new id.

**Host-rejection diagnostic:** a wrong-host lane and a legitimately
earned rejection look identical on the wire, so routectl annotates rather
than guesses. On a `PERMISSION_DENIED`, `NOT_FOUND`, or
`RESOURCE_EXHAUSTED` verdict, the returned error body gains a fixed
sentence naming the host the request actually egressed to and saying the
rejection can ALSO come from serving on a host this seat is not entitled
to, with `base_url` named as the recovery path. The sentence goes INSIDE
the upstream JSON error envelope under a routectl-owned `routectl_hint`
key (falling back to a prose suffix only when the body is not valid JSON),
so the envelope still parses and the client keeps the upstream's own
`error.message` and `error.param`. The annotation is hedged
deliberately -- it never asserts a host mismatch as fact -- and preserves
the error's status, retry-after, classifier, and upstream request id, so
retry and breaker behavior are unchanged. Every other class passes
through byte-identical. routectl NEVER auto-crosses to the other Cloud
Code host: no request is reissued against a different base, so switching
hosts is always an explicit `base_url` edit.

**Claude model ids:** the same cloud-code lane serves `claude-*` upstream
ids on a `gemini-cloud-code` entry -- the model name rides in the request
envelope, so no separate provider kind is involved. Which ids the
upstream serves is not re-verified for this release.

**Deprecated model aliases:** the `gemini-2.5-*` ids routectl's own docs
once recommended for this lane -- `gemini-2.5-flash` and `gemini-2.5-pro` --
still route here, but only as server-side aliases the upstream keeps
answering; the catalog's own labels show a different model behind them, and
`gemini-2.5-pro` has been returning a no-capacity verdict for consumer
seats. They are no longer documented as cloud-code ids. An entry that still
configures one on this lane earns a config-load WARNING naming a verified
replacement (`gemini-3.1-flash-lite`); routing is unchanged and config load
still succeeds. The upstream behavior described here is not re-verified
for this release. The same ids on a `format = "gemini"` entry are LIVE and
never warn -- the WARNING is scoped to the cloud-code lane. Verified
replacements, and the fact that the id set churns weekly, are in
[LIVE-MATRIX.md](LIVE-MATRIX.md#cloud-code-gemini-format--gemini-cloud-code-antigravity-oauth).

**Reused unchanged from the api-key path:** `thinkingConfig` mapping, `thoughtSignature` reasoning replay, `functionDeclarations`
tool schema, structured-output (`responseMimeType` / `responseSchema`)
mapping, and the `usageMetadata` cached-content + thoughts token
accounting all behave identically -- the cloud-code mode only changes
the outer transport.

## Limiting a turn to some tools

OpenAI's formats let a client limit a turn to some of the tools it declares: a `tool_choice` of type `allowed_tools`, with a mode (`auto` or `required`) and a list. routectl never shortens the `tools` array to imitate such a list, so cached tools stay valid. By Anthropic's documentation any change of `tool_choice` between requests, this one included, still costs a Claude target its cached messages. What a target gets:

| Target format | A `required` list | An `auto` list |
|---|---|---|
| `openai-responses` | the list | the list |
| `gemini`, `gemini-cloud-code` | mode `ANY` with the names of the allowed tools | mode `AUTO`; the limit is lost |
| `openai-chat`, `anthropic-messages`, `bedrock-invoke`, `bedrock-converse`, and `openai-responses` on Bedrock Mantle | the one allowed tool, forced, when only one is sent; otherwise a demand to call some tool, and the limit is lost | no choice; the limit is lost |

- **A lost limit is counted** as `tool_choice_shape_unrepresentable`. The model can then call a tool the client had not listed.
- **An `openai-chat` target never gets the list.** Of the Chat APIs looked at, only OpenAI's own documents it, and a host that refuses it would fail every such request. This holds for OpenAI's own Chat API too: use an `openai-responses` target when the limit matters.
- **An `openai-responses` target gets a Responses client's list as written,** and a Chat client's in the Responses form. No provider has been asked whether it takes one, the ChatGPT login included. On a host that refuses it such a request fails, or moves to the next target of its chain, on every turn; routectl does not send it again without the list.
- **A tool the target is not sent** does not count as allowed. When no allowed tool is sent, tool calls are forbidden (`none`) and the tools stay. Converse has no way to say that: there the choice is left out, and the model may call another tool.
- **A `required` list behaves like a plain `required`,** or like a choice of its one tool: it counts as `forced_tool_choice`, and on a Claude model thinking is left out. A host that refuses a forced call refuses it here too. DeepSeek documents that for its thinking mode, and Anthropic for some models. When every target of the route has `forced_tool_choice` as `unsupported`, the client gets HTTP 501 before a provider is called.
- **A list with no mode, an unknown one or no entries** goes to an `openai-responses` target as a Responses client wrote it, and is left out and counted everywhere else.
- **A Messages client's `required` list of its web search alone** goes to an `openai-responses` target as a forced search, not as a list.

A Responses client's other choices of its own format, such as `{"type": "mcp", "server_label": "docs"}` or `{"type": "web_search"}`, go to an `openai-responses` target as written, except on Bedrock Mantle, which is sent function tools alone. A forced `{"type": "web_search"}` was accepted with the ChatGPT login; the others have not been tried with a provider. A host that refuses one fails the request, or the next target of the chain gets it, on every turn. A choice whose tool routectl left out is left out with it and counted.

## One tool call at a time

A client that can handle only one tool call per reply says so in its own format: `"disable_parallel_tool_use": true` inside `tool_choice` (Messages), or `"parallel_tool_calls": false` (Chat Completions, Responses). routectl reads either form from any client:

| Provider | What it receives |
|---|---|
| `anthropic-messages` (Bedrock Mantle included), Bedrock Invoke | `tool_choice.disable_parallel_tool_use: true` on the `tool_choice` that is sent; with tools and no choice, routectl adds `auto` to carry it. Not beside `none`, which allows no call. When routectl leaves out every tool of the request, it sends neither |
| `openai-responses` on every sign-in type | the client's choice in `parallel_tool_calls`, `true` as well as `false`; `true` when the client made none |
| `openai-chat` (Bedrock Mantle included) | `parallel_tool_calls: false`, only when the request offers tools and `tool_choice` is not `none`. A Chat client's own field is forwarded as sent |
| Bedrock Converse, Gemini (under development, not ready to use) | nothing: routectl does not carry the setting there. The request still goes out, and the reply may hold several calls. Counted once per request as `one_tool_call_not_carried` |

- routectl does not hold back, reorder or drop calls itself. Whether the model keeps to one call is up to the provider.
- A request that holds both forms and disagrees with itself asks for one call.
- On `openai-chat` and `openai-responses`, `parallel_tool_calls` in the provider's or model's `payload_extras` replaces the client's choice, and a value that is not `true` or `false` is sent as written (see [payload_extras merge](CONFIGURATION.md#payload_extras-merge)).
- When an `openai-chat` provider refuses `parallel_tool_calls`, routectl retries it once without the field and remembers the refusal for that provider entry and model, also across restarts. For a server on this machine (a `base_url` such as `http://127.0.0.1:8000/v1` or `http://localhost:8000/v1`) it makes the same retry but does not remember the refusal: every request that carries the setting is sent with it first, and costs one extra call while the server refuses it. The rest of this point is about remembered refusals. Later requests go out without the field; tools and the rest of `tool_choice` are unchanged, and the order of a chain does not change. **The model may then make several calls in one reply.** Losing "one call at a time" this way is logged and counted for each target it happens on, also one that then fails over (`field_lossy_drop_repair` and `field_preflight_lossy_drop` in [LOGGING.md](LOGGING.md)). The memory is tested again like other learned fields: the first non-streaming request after a restart that asks for one call at a time, and about one in 100 after that, goes out with the field, which costs one extra upstream call if it is still refused. Streaming requests are not used for these tests. The memory also expires; the next request with the setting, streaming or not, then goes out with the field. Only a reply to a request that asks for one call at a time and offers tools clears the memory: `true`, `null`, or `false` without tools the model may call neither uses such a test nor clears it.
  - Recognized refusals: the `unsupported_parameter` code with `param` naming the field, the messages `Unsupported parameter: 'parallel_tool_calls' is not supported with this model.` and `Unknown parameter: 'parallel_tool_calls'.`, and the exact messages `feature 'parallel_tool_calls=false' is not currently supported` and `unprocessable entity: parallel_tool_calls is not supported`. Apart from the `Unknown parameter` form they come from public reports, not from requests routectl sent.
  - Any other wording is not repaired this way and nothing is remembered: the provider's error is returned, unless it points at a `payload_extras` value, which is then taken back for that request. `payload_extras = { parallel_tool_calls = true }` on the model or provider then sends `true` instead of the client's choice; it cannot leave the field out.
  - A value from `payload_extras` is removed and remembered the same way, for every client format, together with the client's own choice. It counts as a lost "one call at a time" only when the client asked for that and `payload_extras` did not already say otherwise.
  - `force_supported = ["field:parallel_tool_calls"]` in `[capability.overrides.<provider>]` makes routectl send the field despite a remembered refusal.
- On `openai-responses`, and on the Chat and Responses formats of Bedrock Mantle, a refused field is dropped and remembered when a client of the provider's own format or `payload_extras` set it; a choice carried over from a client of another format is returned as the error. Losing "one call at a time" is logged and counted there too. While the refusal is remembered it is not tested again; once the memory expires, the next request with the setting goes out with the field. On `openai-responses`, `payload_extras = { parallel_tool_calls = true }` on the model sends what a request without the setting sends.

## Cross-cutting timing notes

### `stream_first_byte_timeout_ms`

The shipped default is 300000 (5 min); `[retry]`, a pool, a provider or a model can set another. Long enough for most thinking models, but slow to give up on a dead upstream for a non-thinking model that starts responding in seconds; a max-effort thinking model may need a higher value.

The values below are starting points, not measurements.

| Model class | Suggested timeout |
|---|---|
| Non-thinking, normal endpoints | 10000 |
| Thinking-capable, low effort | 30000-60000 |
| Thinking-capable, high effort | 180000-300000 |
| Thinking-capable, max effort | 300000-600000 |
| NIM cold-start (any model) | 180000+ |

Resolution priority is model > provider > pool > global > default
(`[models.X]` > `[providers.Y]` > `[pools.Z]` > `[retry]` > 5 min). The
related `request_timeout_ms` per-attempt ceiling on complete and
count-tokens requests is provider > pool > global > 30 min (no per-model
tier); a stream that has committed content is not cut by it. For the full timeout/retry resolution rules
and how upstream `Retry-After` / `resets_at` hints are honored, see
[CONFIGURATION.md](CONFIGURATION.md) "Retry and fallback defaults" and
"Honoring upstream resets".

## Multi-host fallback chains

When you want a model with multiple hosts as fallback, declare each host as
its own `[models.X]` row and chain the nicknames in `[aliases]`:

```toml
[providers.example-deepseek-host]
format     = "openai-chat"
base_url   = "https://opencode.ai/inference/go/openai/v1"
credential = "env://OPENCODE_GO_API_KEY"
auth       = "bearer"

[providers.openrouter]
format     = "openai-chat"
base_url   = "https://openrouter.ai/api/v1"
credential = "env://OPENROUTER_API_KEY"
auth       = "bearer"

[providers.nim]
format     = "openai-chat"
base_url   = "https://integrate.api.nvidia.com/v1"
credential = "env://NIM_API_KEY"
auth       = "bearer"

[models.ds-go]
provider = "example-deepseek-host"
upstream = "deepseek-v4.1-flash"

[models.ds-or]
provider = "openrouter"
upstream = "deepseek/deepseek-v4-flash"

[models.ds-nim]
provider = "nim"
upstream = "deepseek-ai/deepseek-v4-flash"

[aliases]
deepseek-flash = ["ds-go", "ds-or", "ds-nim"]   # primary -> fallback -> fallback
```

Each model's `history_reasoning` config applies independently -- the chain just picks who answers. The usage ledger's `provider` column (`routectl usage`) and the request's finished log line tell you which one actually answered.

## DeepSeek /anthropic and similar: context_management beta emulation

claude-code 1.x sends two artefacts when the context-management beta is active:

1. An `anthropic-beta: context-management-2025-06-27` request header.
2. A `context_management` top-level body key containing an `edits` array with
   a `clear_thinking_20251015` entry that tells the server which thinking blocks
   to re-send with the response.

This client and vendor behavior is not re-verified for this release.
Real Anthropic handles both natively. Non-Anthropic anthropic-api providers
(DeepSeek `/anthropic`, vLLM, LM Studio, etc.) can reject the beta header and/or
the body key with a 400. They still require thinking echo-back for multi-turn
continuity (see the `history_reasoning = "preserve"` row above), but they need
to receive the thinking blocks directly in the message history -- not via the
Anthropic-proprietary edit mechanism.

**What routectl does when `context_management = true`:**

- Strips `context-management-2025-06-27` from the outgoing `anthropic-beta`
  header so the upstream never sees the beta it doesn't honour.
- Strips the `context_management` top-level body key so the upstream does not
  400 on an unknown field.
- Re-injects the cached thinking blocks before each qualifying ToolUse block in
  the outgoing assistant messages, emulating what the real Anthropic server would
  have done. The injection follows the `keep` policy from the
  `clear_thinking_20251015` edit:
  - `"keep": "all"` -- inject into every assistant turn that has a ToolUse.
  - `"keep": {"type": "thinking_turns", "value": N}` -- inject only the most
    recent N turns (0 means no injection).
  - Unknown shapes default to `"all"` with a debug log.
- **Soft-fail on cache miss**: if the cache has no entry for a tool_use id
  (cold-start or TTL eviction after 60 minutes), routectl strips the `thinking`
  body key and emits a structured `WARN` log so the request completes without a
  400. The operator can see the miss via `grep missed_tool_ids` in the logs.

**Required config:**

```toml
[providers.deepseek-anthropic]
format             = "anthropic-messages"
base_url           = "https://api.deepseek.com/anthropic"
credential         = "env://DEEPSEEK_API_KEY"
auth               = "x-api-key"
context_management = true

[models.ds-claude]
provider          = "deepseek-anthropic"
upstream          = "deepseek-v4-pro"
history_reasoning = "preserve"
```

Note: `history_reasoning = "preserve"` is still required on the `[models.X]`
entry (see the DeepSeek v4 section above) because thinking echo-back and
context-management emulation are complementary, not alternatives.
`history_reasoning` controls how thinking tokens in the INCOMING ChatRequest
history are forwarded; `context_management` controls how the outgoing request
is shaped for the beta-aware edit workflow.

**Troubleshooting:**

| Symptom | Cause |
|---|---|
| `400 context_management is not allowed` | Provider rejects the body key -- set `context_management = true` |
| `400 anthropic-beta header not recognised` | Provider rejects the beta header -- set `context_management = true` |
| DEBUG `context_management: cache miss for tool_use ids` in logs | Cold-start or TTL gap; thinking was stripped for that turn. The next turn refills the cache and injection resumes. |

## Troubleshooting matrix

routectl logs a `body_excerpt` truncated to 256 chars
(`sanitize_for_log`) at WARN on every 4xx/5xx. Set
`ROUTECTL_LOG=routectl=debug` to also log the error body, scrubbed and
cut at 4096 bytes. The error printed on fallback WARN lines carries its
own `body_excerpt`, cut at 512 characters. With
`ROUTECTL_LOG_REDACT_PROMPTS=1` each shows the provider's message as its length.

| Symptom | Likely cause |
|---|---|
| `400 thinking.type.enabled is not supported` | Expected once per lane: routectl retries with `adaptive` thinking and learns that shape for the lane; a client that sends `adaptive` itself skips the first rejection |
| `400 thinking.type.disabled is not supported` or `400 To turn thinking off on this model, send ... between_tools` | Expected once per lane: routectl retries with the shape the rejection names (`adaptive` or `between_tools`) and learns it for the lane; no config needed |
| `400 reasoning_content in the thinking mode must be passed back to the API` | Need `history_reasoning = "preserve"` on `[models.X]` (DeepSeek v4) |
| `stream first-content timeout after 10000ms` on a thinking model | Bump `stream_first_byte_timeout_ms` per the table above |
| Empty `content` + non-zero `reasoning_tokens` | Model used full `max_tokens` budget on reasoning. Increase `max_tokens` |
| `400 thinking enabled requires temperature 1.0` | Don't set `temperature` when reasoning is enabled. routectl rewrites a client `temperature` to 1.0 while thinking is active and sends none when the client sent none |
| `400 This model doesn't support the temperature field` (Bedrock Converse) | Expected once per lane: routectl retries without `temperature` and learns the drop for the lane; no config needed |
| `400 Invalid temperature value, the valid range of temperature is [0, 2] (request_id: ...)` or `400 Expected temperature to be at most 2, received 5` (OpenAI Chat) | Expected on every request whose temperature is outside the range. routectl answers it at the nearest allowed value and learns nothing, under the conditions described [above](#openai--o-series--gpt-5). Send a value in the range to save the extra call |
| `400 The maximum tokens you requested exceeds the model limit of N` (Bedrock Converse) | Expected when the lane first meets this limit, and again if the provider lowers it or the learned limit lapses: routectl retries with `max_tokens` lowered to N and learns N as the lane's ceiling when N is 4096 or more. Send a lower `max_tokens` to skip the first refusal |
| `400 Invalid 'max_output_tokens': integer below minimum value` (OpenAI Chat, OpenAI Responses, Bedrock Converse) | Expected on every request whose limit is below the model's minimum. When the message repeats the limit that was sent and the minimum is not above the model's `max_output_tokens` (64000 when none is set), routectl retries at the minimum and learns nothing; any other such refusal is handled like any error. Send at least that limit to save the extra call |
| `400 thinking.enabled.budget_tokens: Input should be greater than or equal to 1024` (Anthropic API, Bedrock Invoke, Bedrock Converse) | Expected on every request whose budget is below the minimum. When the minimum is below the `max_tokens` sent, routectl retries at it and learns nothing. When the minimum does not fit below `max_tokens`, send a higher `max_tokens`. Send at least that budget to save the extra call |
| `400 context_management is not allowed` or `400 anthropic-beta header not recognised` | Set `context_management = true` on the provider (DeepSeek /anthropic or similar) |

## When in doubt

`./routectl config check --config <path>` validates the schema before serve.
`./routectl config show` prints the resolved config (for inspection).

Combine with `ROUTECTL_LOG=routectl=debug` and a `grep request_id=<id>` workflow when triaging a specific failure -- see [LOGGING.md](LOGGING.md) for the full triage recipes.
