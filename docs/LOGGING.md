# Logging

This document covers routectl's logging surface: env filter, default
level, recipes, request correlation, triage modes for full body
inspection, and the prompt-redaction knob. For TOML configuration of
providers, models, and the runtime, see [CONFIGURATION.md](CONFIGURATION.md).

This page describes the log lines of the release it ships with. Log lines,
their fields and their levels can change between releases before 1.0; the
[support policy](SUPPORT.md#what-is-not-promised-before-10) says what is
promised.

The first half is for operators (filtering, triage, redaction); the
"Event catalog" second half is the per-event field reference.

- [Env filter and default level](#env-filter-and-default-level)
- [Level policy](#level-policy)
- [Recipes](#recipes)
- [Request correlation](#request-correlation)
- [Triage recipes (full bodies on demand)](#triage-recipes-full-bodies-on-demand)
- [Redaction](#redaction)
- [What's never logged](#whats-never-logged)
- [Trace-level surfaces](#trace-level-surfaces)
- Event catalog:
  [SSE forward-compat](#anthropic-sse-forward-compat-observability),
  [auth failures](#auth-failure-log-shapes),
  [usage accounting](#usage-accounting-log-shapes),
  [config-edit audit](#config-edit-audit-shape),
  [prompt-cache auto-emission](#prompt-cache-auto-emission-log-shapes),
  [startup env-knob status](#startup-env-knob-status-lines),
  [activation inventory](#auto-activation-inventory-audit-events),
  [context reduction](#context-reduction-log-shapes),
  [config-reload transitions](#config-reload-transition-fields),
  [stream first-activity](#stream-first-activity-mark),
  [dispatch walk DEBUG lines](#dispatch-walk-debug-lines),
  [circuit-breaker transitions](#circuit-breaker-transition-info-lines),
  [background usage poll](#background-usage-poll-lines),
  [capability intelligence](#capability-intelligence-events),
  [quota readings](#quota-reading-info-lines),
  [Bedrock Converse unknown model vendor](#bedrock-converse-unknown-model-vendor-info)
- [WARN and ERROR catalog](#warn-and-error-catalog)
- [Responses stream events that fit no open item](#responses-stream-events-that-fit-no-open-item)
- [Visibility moved to DEBUG](#visibility-moved-to-debug)

## Env filter and default level

routectl uses `tracing` with the env filter `ROUTECTL_LOG` (NOT the
default `RUST_LOG`, since we don't want stray `RUST_LOG=debug` exports
turning routectl into a firehose).

Every record is exactly one line. Control, format, line/paragraph
separator, and default-ignorable characters (soft hyphen, zero-width,
bidi, BOM, tag characters, ...) in any field, span field, or message are
written as visible ASCII escapes (`\n`, `\r`, `\t`, `\x1b`,
`\u{202e}`), so a value can never start a second record, restyle the
terminal, or hide text. A field whose own rendering fails keeps its
escaped partial text followed by `[field formatting failed]`.

The default directive is `info,aws_config=warn`: INFO for everything
except the AWS SDK's `aws_config` crate, which is capped at WARN. On a
Bedrock provider with `credential = "aws://profile/<name>"` that crate can
log the resolved credentials at INFO, access key id included. What it prints
is the AWS SDK's choice and can change with the SDK version, so routectl caps
the crate instead of relying on it. A `ROUTECTL_LOG` you set replaces the
default whole and is honored as written, so a plain `ROUTECTL_LOG=info`
(or `debug` / `trace`) brings that line back into the log and the
journal. Append `,aws_config=warn` to any directive you run in production.
A global `trace` filter also needs `,aws_smithy_runtime=debug,aws_sigv4=debug`:
at TRACE those two crates can log the resolved credential identity as well.

Every log line carries the module path
(`routectl_router::router`, `routectl_providers::bedrock`, etc.) and,
inside an HTTP request, the `request_id` field for correlation across
fallback hops (read-only polling requests excepted -- see
[Request correlation](#request-correlation)).

## Level policy

The default `info` log is meant to be read, so the levels follow one rule set:

1. **WARN and ERROR mean actionable.** Every WARN or ERROR line names a
   condition an operator can act on: fix a config key, re-login a seat, fix a
   client, check an upstream, check the disk, or file a bug. Each remaining
   class and its action is listed in the
   [WARN and ERROR catalog](#warn-and-error-catalog). A line with no action
   does not belong at WARN.
2. **Expected transforms are DEBUG.** A translation routectl performs by
   design on every matching request -- stripping a field the upstream
   rejects, withholding a client fingerprint, dropping a cache marker the lane
   has no slot for, omitting another lane's reasoning artifact -- is working as intended and
   logs at DEBUG. Where the volume matters, a counter carries it. The
   distinction from WARN is loss: when a drop loses client intent or content
   the model never sees (an image, a document, a tool, a structured-output
   directive), the line stays WARN, because the remedy is to fix the client
   or route the traffic elsewhere.
3. **Repeats are logged once or aggregated.** A condition that recurs is
   latched (once per process, per router incarnation, per saturation
   episode, or per observed value), sampled (first, then every Nth), or
   folded into one aggregated line per request, and a counter carries the
   suppressed volume. Read the line as the existence proof and the counter
   as the rate; a line count is not an event count.
4. **Snapshots are logged on change.** A state line produced by polling (the
   [field-verdict snapshot](#field-verdict-snapshot-info-status--doctor))
   emits when its content changes, plus an hourly heartbeat. Nothing emits it
   on a timer of its own: with no poller there is no line.
5. **Span close lines need a debug directive.** A span's close line
   (`... close time.busy=... time.idle=...`) is routine timing, so it is written
   only when the filter lets some target log at DEBUG or finer. At `info`,
   `warn` and the default there is none; `request finished` gives a recorded
   request's result and total time, and [`request refused`](#request-refused-info)
   those of a request that failed before it was recorded. The request span
   itself stays INFO, so its fields are on every line inside a request at
   `info`, except for the read-only polling routes (`/health`, `/status` and
   the declared `/status/*` routes), whose span is DEBUG.
6. **One INFO line per finished request.** Every inference and token-count
   request that gets a usage row writes one
   [`request finished`](#request-finished-info) line carrying its outcome,
   served target, attempts, timing, tokens and per-request counts. Any other
   request that reaches routectl's own HTTP routes and fails, except on the
   read-only polling routes, writes one
   [`request refused`](#request-refused-info) line, or one saying that it
   ended with no answer. What happened on the way (a capability demotion, a
   cloak decision, a content-filter finish, an opaque SSE block) logs at
   DEBUG; a failure an operator can act on stays WARN or ERROR. A request
   whose walk retried or skipped targets, or met an upstream failure the
   request itself caused, adds one
   [`walk summary`](#walk-summary-info-line) line with the counts.
7. **A rate limit is reported once, by its outcome.** An upstream 429 is not
   logged at INFO or above when it arrives, with these exceptions: a 429 on a
   client's forwarded credential logs the WARN `forwarded-token upstream auth
   failure surfaced verbatim` at once, one that arrives inside a stream after
   its content has started logs the WARN `upstream stream error -- emitting
   terminal error event` at once, and the background re-check of a learned
   capability keeps the provider's own WARN. When a later chain entry or
   account serves the request, each rate-limited target gets one INFO line
   `fallback to next` with `status=429` and `refused_attempts`. On every other
   end (the request fails, the same target serves on a retry, the client
   disconnects) each refused attempt gets one WARN line `upstream error` from
   `routectl_router::router::dispatch_loop`. Those lines are written when the
   request leaves the fallback walk, so `refused_ms_ago` says how many
   milliseconds before the line the upstream refused the attempt. Until then
   they are held in memory: a process that is killed or panics loses them.

What an operator now needs a debug filter (or a counter) to see is listed in
[Visibility moved to DEBUG](#visibility-moved-to-debug).

## Recipes

```bash
# Full debug across all routectl crates.
ROUTECTL_LOG=routectl=debug,routectl_providers=debug,routectl_router=debug \
  ./routectl serve

# Bedrock-only deep dive (SigV4 inputs + eventstream frames).
ROUTECTL_LOG=routectl=info,routectl_providers::bedrock=trace ./routectl serve

# Auth tracing only (secret resolution + credential failures + listener
# rejections + upstream 401/403).
ROUTECTL_LOG=routectl_auth=warn,routectl_providers::bedrock=warn,\
routectl_providers::upstream_log=warn,\
routectl_cli::server::auth=warn ./routectl serve

# Quiet -- only warnings and errors.
ROUTECTL_LOG=warn ./routectl serve
```

## Request correlation

Every request gets a `request_id`. Either supply your own via the
`x-request-id` header (echoed back on the response so your client logs
match) or routectl mints a `Uuid::now_v7()` (sortable by time). All
log lines emitted while processing the request inherit `request_id` as
a span field, so:

```bash
ROUTECTL_LOG=info,aws_config=warn ./routectl serve 2>&1 | grep -F probe-1
```

shows every event for one specific request (here the one sent with
`x-request-id: probe-1`): request parsing, alias resolution, fallback hops,
retry attempts, upstream calls, response shape, errors. Search for the bare
id. The `request finished` line, where the request has one, quotes its value
(`request_id="probe-1"`), so `grep request_id=probe-1` misses it; see
[`request finished` (INFO)](#request-finished-info).

**Polling paths are the exception.** The request span of the read-only
polling endpoints (`/health`, `/status`, and the declared `/status/*`
routes: `usage`, `health`, `config`, `doctor`, `accounts`, `attention`,
`models`, `query`) is a DEBUG span, so at the default `info` level it is
disabled: an event emitted while serving such a request (the field-verdict
snapshot INFO included) carries NO `request_id` field. Any other path
under `/status/` is not a poll and keeps its INFO span.
Rejections still carry `request_id` at `info`: the `listener auth
rejected` WARN and the sampled status-gate WARNs (disallowed authority
claim, overload shed) add it as an explicit field when the request span is
off, so it appears exactly once on every route. The `x-request-id`
response header is still echoed. To correlate a status request's lines by
id, enable the span:

```bash
ROUTECTL_LOG=info,aws_config=warn,routectl_cli::server::request_id=debug ./routectl serve
```

**Span close lines.** That filter also writes one line each time a span
closes, `... close time.busy=... time.idle=...`, with the time spent in it.
Close lines are one switch for the whole log: any directive that lets some
target log at DEBUG or finer (`routectl_router=debug`, or a bare target name,
which means TRACE) brings them back for every enabled span, not only for the
target it names. A directive that filters on a span field's value
(`[request{path=/v1/messages}]=info`) does the same, whatever level it names.
At `info`, `warn` and the default there are none.

## Triage recipes (full bodies on demand)

When `body_excerpt=...` in a WARN line isn't enough -- typically when an
upstream returns a generic `400 "request not valid"` and you need to
see WHICH wire field tripped it -- flip the log level. The output
includes ingress body, outgoing egress body, and the full upstream
error body, all carrying the same `request_id` so a single grep
correlates them:

```bash
# Full upstream error bodies (4 KB cap, debug):
ROUTECTL_LOG=routectl=debug ./routectl serve

# Also outgoing + ingress bodies (16 KB cap, trace):
ROUTECTL_LOG=routectl=trace ./routectl serve

# Trace one specific request end-to-end (here the one sent with
# `x-request-id: probe-1`; search for the bare id):
ROUTECTL_LOG=routectl=trace ./routectl serve 2>&1 | grep -F probe-1

# Which client beta flags a lane is withholding: an `unsupported`
# override on `beta:<flag>`, or on Bedrock (Invoke or Converse) a seeded
# or learned rejection. Both the bedrock and anthropic-api egresses log
# the same line:
ROUTECTL_LOG=routectl_providers=debug ./routectl serve 2>&1 \
  | grep "dropping beta flag"

# The anthropic_beta set a Bedrock request actually ships (one TRACE per
# request on Invoke and Converse, after every withhold and union; flag
# names sanitized, with `count=` and `api_shape=`; that log field holds the
# format, `bedrock-invoke` or `bedrock-converse`):
ROUTECTL_LOG=routectl_providers::bedrock=trace ./routectl serve 2>&1 \
  | grep "bedrock final anthropic_beta set"
```

What you get at debug:
- Existing `body_excerpt=...` WARN on every 4xx/5xx (256-char
  truncated; greppable from any tracing subscriber that records
  WARN-level events)
- New `body=...` DEBUG with the full upstream error body (4 KB cap,
  HTML-collapsed)

What you get at trace, additionally (full 4-direction visibility):
- `body=...` TRACE `"ingress request body"` -- the body the client
  sent on `/v1/chat/completions`, `/v1/messages` or `/v1/responses`
  (16 KB cap, field `ingress=openai|anthropic|openai-responses`).
- `body=...` TRACE `"outgoing request body"` -- the JSON body routectl
  sent to the upstream (16 KB cap, fields
  `provider_kind=openai-compat|anthropic|bedrock-invoke|bedrock-converse|openai-responses|gemini`,
  `provider=<id>`). Gemini is under development, not ready to use.
- `body=...` TRACE `"upstream success body"` -- the deserialized 2xx
  body the upstream returned, traced BEFORE routectl's normalization
  rewrites it (16 KB cap; same `provider_kind` / `provider` fields).
  4xx/5xx error bodies stay on the existing DEBUG path.
- `body=...` TRACE `"egress response body"` -- what the client
  actually receives, traced AFTER canonical -> wire serialization
  (16 KB cap, field `ingress=openai|anthropic|openai-responses`). One
  call site covers all three API formats.
- TRACE `"stream summary"` lines on streaming completion: one per
  direction (`direction=upstream` from the provider-side wrapper,
  `direction=egress` from the ingress-side render loop). Carries
  `chunks=<N>`, `finish_reason=<...>`, `prompt_tokens`,
  `completion_tokens`, `total_tokens`. Streams DO NOT emit per-chunk
  body traces -- the per-chunk firehose floods the log without adding
  signal beyond the summary.

The 16 KB trace body cap is the DEFAULT. Override it with
`ROUTECTL_TRACE_BODY_BYTES=<N>` in the environment that launches
routectl; the resolved value is announced at boot. The 4 KB debug excerpt cap is fixed.

Sensitivity caveat: bodies contain user prompts AND assistant outputs
at TRACE. Leave `ROUTECTL_LOG` unset (the default `info,aws_config=warn`) in
production. Only flip to debug/trace during active triage and prefer
redirecting the output to a file (`./routectl serve 2>/tmp/triage.log`)
rather than tailing live.

## Redaction

For sensitive environments where TRACE is needed but raw prompts are
not OK to disk, set `ROUTECTL_LOG_REDACT_PROMPTS=1` BEFORE launching
routectl. The redactor walks every traced body, arrays included, and
replaces known prompt-bearing fields while preserving structural fields
(model, tools, sampling params, item and block `type`, `id` (except a
reasoning item's), `call_id`, `name`, `status`, an action's `type`, `role`,
finish_reason, usage). A string leaf becomes `<redacted len=N>` (N is
its character count). A structured tool payload (an object or array
where a string was expected, such as object-shaped `arguments` or a
`tool_use` `input`) and a free-form key/value bag collapse whole to
`{"redacted": true}`, since their keys can be written by the model or
the caller too. Any other array is walked element by element, so a
string list under a covered key (`content`, `queries`, `commands`,
`lines`) has each element replaced.

The covered fields:

- text blocks and any `text` leaf, message `content` and `output` when a
  string, `system`, `instructions`, refusal blocks, audio `transcript`,
  and a Responses request's `input` when it is one bare string;
- stop sequences: `stop`, `stop_sequence` and `stop_sequences` under any
  parent, a string or each string of a list (an object collapses whole). The
  `stop_reason` and `finish_reason` of a reply stay visible;
- identity fields: the top-level `prompt_cache_key` and `user`, and a
  `user_id`, `session_id` or `safety_identifier` key at any depth;
- model reasoning: thinking text, Responses reasoning `summary[*].text`,
  Chat `reasoning` and `reasoning_content` (on `choices[].message`, on
  an assembled stream document and on assistant history turns), and the
  `summary` of a `reasoning_details` entry of type `reasoning.summary`;
- tool calls: function_call `arguments` (string or object), Chat
  `tool_calls[].custom.input` and Responses `custom_tool_call` `input`,
  the `input` of `tool_use`, `server_tool_use` and `mcp_tool_use`
  blocks, Bedrock Converse `toolUse.input` and
  `toolResult.content[*].json`, and Gemini `functionCall.args` and
  `functionResponse.response` (Gemini is under development, not ready to
  use);
- Responses hosted-tool items: `local_shell_call` and `shell_call`
  action `command` / `commands` / `working_directory` / `env`,
  `apply_patch_call` operation `diff` and `path`,
  `code_interpreter_call` `code` and `outputs[].logs`,
  `file_search_call` `queries` and, of each of its `results` (one object, or
  lists of them at any depth), the `filename`, `text` and `attributes` (the
  `file_id` and `score` stay visible) and any bare string there, the whole
  `computer_call` action
  (`action` and each of `actions`, keeping its `type`),
  `web_search_call` action `query` / `queries` / `pattern` / `url` /
  `sources`, and every string of its `results` but types and ids that
  look like a label (described below for the pages of a search),
  `image_generation_call` `revised_prompt` / `result`, `mcp_call`
  `error`, and `mcp_approval_response` `reason`;
- tool output: tool-result and function_call_output content,
  code-execution `stdout` / `stderr`, and the `lines` of a
  `text_editor_code_execution_*_result`;
- documents and sources: the `title` and `context` of a `document`,
  `web_search_result` or `search_result` block, the `name` of a `document`
  block, a plain-text document source's `data` at any length (including
  inside a `web_fetch_tool_result`), citations and annotations. A document's
  `format` and its source's `type` stay visible. A title, context, name or
  address that is a list or an object collapses whole;
- names of files, at any length: the `filename` of a Chat `file` block and of
  a Responses `input_file` block, where a document's title goes on its way to
  a Responses provider; the `document_name` of a `document_url` block; and the
  `displayName` of a Gemini `inlineData` or `fileData`. A name that is a list
  or an object collapses whole. The `file` member of a `file` block can also be
  a list, with the same fields covered in each file; a bare string in place of
  a file is hidden, since it can be a name or an id. File ids under `file_id`,
  media types, `format`, `detail` and
  the address of a file stay visible, and an address can end in a file's name.
  So does a member named `filename` anywhere else, such as in a tool's
  schema, unless another rule of this list hides what holds it;
- pages a search found or a fetch opened: the `url` of a
  `web_search_result` or `web_fetch_result` block at any length, whichever
  provider ran the search; the one `annotation` of a stream event and the
  `search_results` of a Chat reply, a list or an object with a
  `results` list, and the lists `images` and `web_search` at its top level, where positions, types and ids stay visible (a type or an id
  only when it has at most 128 characters, all ASCII letters, digits, `_`,
  `-`, `.` or `:`); and the `groundingMetadata`, `citationMetadata` and
  `urlContextMetadata` of a Gemini candidate, whole. The `source` of a
  `search_result` block, which the client supplies, stays visible;
- the place given to a search: a `user_location` under any parent (the search
  tool of an Anthropic or a Responses body, the `web_search_options` of a
  Chat body), whole but for its `type`. Of `web_search_options` only
  `search_context_size` and `type` stay visible; any other member goes
  together with its name, and `"redacted": true` stands in its place. The
  `latLng` of a Gemini request goes whole, and so does the `country` of each
  of the `sources` of a `search_parameters`;
- quoted text: `cited_text` and `encrypted_index` under any parent, and every
  string of a `citation` under any parent but the types and ids that look
  like a label, as for the pages above (its positions stay visible too). A
  `cited_text` or `encrypted_index` that is not a string collapses whole. In
  the JSON schema of a tool or of a structured answer a property with one of
  these names, or named `user_location`, `latLng`, `web_search_options`,
  `stop`, `stop_sequence`, `stop_sequences` or `safety_identifier`,
  stays readable but for its values (`default`, `examples`, `example`, `enum`,
  `const`), here and in the schemas below it. Data that only reads like a
  schema (a tool's `input_examples`, a tool result, an unknown member) gets no
  such exception;
- bags collapsed whole: `metadata`, `client_metadata`, Bedrock
  `promptVariables`, and a Responses `prompt.variables`;
- payloads: image and document source `data` of 256 bytes or more, a Bedrock
  `source.bytes` at any length (whole when it is a list or an object),
  `file_data` (whole in a `file` or `input_file` block when it is a list or an
  object), the `blob` of an MCP embedded `resource` at any length (its `uri`
  and `mimeType` stay visible), a `data:` URI over 256 bytes that is the value
  of `url` or of any member whose name ends in `_url` or `Url` (tabs and line
  breaks inside `data:` are ignored, as a URL parser does), Bedrock Converse
  `reasoningContent.redactedContent`, and the reasoning-replay carry artifacts (`encrypted_content`, a
  `thinking` block's `signature`, the `redacted_thinking` `data` blob and
  a `reasoning` item's `id`), which are redacted with the knob off too.

A block of one of these kinds is recognized by its `type` or, as in a Bedrock
Converse body, by the name of the member that holds it
(`{"document": {...}}`, `{"searchResult": {...}}`), and the same fields are
covered either way:

- `document`, `search_result`, `web_search_result`, `web_fetch_result`;
- `file`, `input_file`, `document_url`, `inline_data`, `file_data`,
  `resource`;
- `tool_use`, `server_tool_use`, `mcp_tool_use`, `custom_tool_call`;
- `local_shell_call`, `shell_call`, `apply_patch_call`,
  `code_interpreter_call`, `file_search_call`, `computer_call`, `mcp_call`,
  `mcp_approval_response`, `web_search_call`, `image_generation_call`;
- `text_editor_code_execution_*_result`, `reasoning.summary` and the stream
  event `response.output_text.annotation.added`.

The member must hold an object: a list of blocks under such a name is not
recognized by the name. A rule tied to any other `type` (`custom`, `thinking`,
`redacted_thinking`, `reasoning`) needs the `type`. The kinds in the list
above, and the names of members that hold a place, quoted text, a stop sequence
or the `safety_identifier`, are read in snake case and in camel case
(`user_location`, `userLocation`).

These stay readable on purpose, unless a rule above hides them or what holds
them:

- the plain address of a file, an image or a page (`url`, a member whose name
  ends in `_url` or `Url`, a Gemini `fileUri`, a Bedrock
  `source.s3Location.uri`), which can end in a file's name, with its
  query string, which can hold a signature that gives access;
- the `allowed_websites` and `links` of each of the `sources` of a
  `search_parameters`;
- file ids, media types, formats and sizes;
- the `filters` of a `file_search` tool, with their values;
- the `name`, `title`, `description` and `uri` of an MCP `resource_link` block.

A body, or a traced part of one, that is a single bare string is replaced
whole. A Bedrock stream frame that does not decode has no fields to walk: its
TRACE line gives the number of bytes in place of the hex dump. A streamed
reply is traced as the document its events add up to, so an event that does
not parse is in no body line.

Best-effort: unknown wire shapes (a new Anthropic content-block type, a
new OpenAI Responses output kind) can still leak. `serve` reads the env var
once at startup, before any request, and keeps that value for the life of
the process: changing it afterwards has no effect. The server
emits a one-shot `info` line at boot reporting the resolved value
(`redact_prompts=true|false`) so operators can confirm the setting
took effect.

The knob also governs two fields OUTSIDE the traced bodies, both naming
caller-supplied `format` tags of reasoning details a translator could not
carry. The foreign-format reasoning WARN's `skipped_formats` names the tag
of each detail the Anthropic translator could not echo. That line stays at
WARN: no drop counter records the skip on the anthropic-api lane, and a
skip goes to DEBUG only where a counter carries it (Bedrock Converse
counts the same skip as `reasoning_foreign_format_unsupported`). The OpenAI
Responses translator's DEBUG line `openai-responses: skipped
reasoning_details entries with a non-Responses-family format` names the
tags it skipped in its `formats` field. Both fields follow the same
split:

- Tag in routectl's recognized vocabulary (`anthropic-claude-v1` and the
  Responses-family tags `openai-responses-v1`, `codex-oauth`,
  `openai-apikey`, `bedrock-mantle`): echoes literally in BOTH knob
  states. It is protocol vocabulary routectl itself defines, carries no
  caller bytes, and naming which dialect arrived is the field's whole
  diagnostic value.
- Tag outside that vocabulary: echoes literally with the knob OFF
  (sanitized, 256-char capped, 8 distinct values sampled), and renders as
  the literal `<unrecognized>` with the knob ON. Every unknown tag in a
  request collapses to that one placeholder, so the field's size is
  bounded regardless of how many distinct unknown tags arrive.
- A detail with no `format` at all renders `<none>` in both states.

To read the literal of a tag routectl does not recognize yet (the
forward-compat discovery case), run with the knob off.

A third such field is the `v` of the DEBUG line `unknown keep policy in
clear_thinking edit; defaulting to all`, the client's malformed `keep` value:
shown as sent with the knob off, and as `<redacted len=N>` with it on, N
counting the characters of its JSON text.

Independent of the knob, every traced body has credential-named keys
redacted at any depth: a key whose lowercased name contains
`authorization`, `authentication`, `api_key`, `api-key`, `apikey`,
`private_key`, `private-key`, `privatekey`, `secret`, `password`, or
`bearer`, or ends in `token` but not `tokens` (e.g.
`mcp_servers[].authorization_token`, `accessToken`), renders as
`<redacted len=N>`. Inside a `headers` object the header-trace rule
also applies, so `Cookie` and `*-Key` headers are redacted too.
Token-count fields such as `max_tokens`, usage `input_tokens`, and
`promptTokenCount` stay visible.

Also independent of the knob, the outgoing body of a token count on a Bedrock
Invoke entry shows its request, which AWS takes as base64 text under
`input.invokeModel.body`, only as `<redacted len=N>` (N counts the base64
characters): no key inside encoded text can be judged. The same request sent
for a reply is traced field by field like any other body. A `body` there that
is not text shows as `{"redacted": true}`.

The knob does not reach the AWS signing library: with `LOG_SIGNABLE_BODY=true`
in the environment, its own TRACE line `signing request` (target `aws_sigv4`)
prints the bytes of each SigV4-signed request whatever the knob says. With or
without that variable, the same line shows the AWS access key id, and the
account id when the credentials carry one.

Upstream error bodies have credential-named keys and the reasoning-replay
artifacts redacted with the knob on or off, on three log paths: the DEBUG
`upstream error body` line, each provider's WARN `body_excerpt` field,
and the bounded `body_excerpt` of an upstream error rendered into
retry / fallback WARN lines. All three share one test for a JSON body:
after leading whitespace and an optional byte-order mark it opens with
`{` or `[`. Such a body of at most 64 KiB that parses is redacted before
any excerpt is cut, so a long body cannot leave a raw prefix. One that
is over 64 KiB or does not parse renders on all three paths as
`(json body, N bytes, not excerpted)`, N being its byte length. Any
other body is logged as sanitized text.

With the knob on, the provider's own words are hidden too, since an error
message can quote the prompt:

| Part of the error | In the log with the knob on |
|---|---|
| `type`, `__type`, `code`, `param`, `status` of the body, of its `error` object or the objects in an `error` list, and of an `errors`, `detail` or `details` object, or the objects in such a list, directly under the body or its `error` object; in a body that is a list, of the objects directly in it and of their `error` objects | shown while it has at most 128 characters, all ASCII letters, digits, `_`, `-`, `.`, `:`, `#`, `[` or `]`; else `<redacted len=N>` |
| Numbers, booleans and member names | shown |
| Any other string (`message`, a text `detail`, a string `error`), and every string further down, those five members of an echoed input included | `<redacted len=N>` |
| An object with a member name that is not made of those characters (`#`, `[` and `]` excepted; one leading `@` is allowed) | `{"redacted": true}` |
| A body that is not JSON | `<redacted len=N>`, or `<html error page, N bytes>` |
| Text routectl wrote itself (`bedrock access denied ...`, a size or redirect notice, an unreachable address) | shown |

```
body_excerpt={"error":{"code":"context_length_exceeded","message":"<redacted len=87>","param":"messages","type":"invalid_request_error"}}
```

The WARN `body_excerpt` shows the `error` object, or the whole body when it
has none. The hint routectl adds to a Gemini Cloud Code refusal
(`routectl_hint`) is the exception to the last row: it stands inside the
provider's error object, so it shows as its length too. The same rule covers
the error a provider reports inside a stream, the `detail` of `upstream stream error -- emitting terminal error
event`, the `message` of the Bedrock in-stream exception line, and the
`upstream_type`, `upstream_code` and `upstream_param` fields. The DEBUG lines
`known tag failed typed deserialize` and `dropping malformed streaming usage
object` name the member and the mismatch in place of the value. The reply the
client reads, the usage database and what routectl learns from a refusal do not
depend on the knob.

In the `upstream success body` and `egress response body` lines the rule covers
each `error` of a reply, the entries of an `errors` list at its top level, a
reply of `type` `error`, `stop_details` (its `type` and `category` stay), and a
Gemini `finishMessage` and `blockReasonMessage`. What a provider says of an
error in any other member of a 200 reply stays readable: an error object that
is the whole reply without that `type` (`{"code": ..., "message": ...}`), a
`detail` text, or an `error` below a member named `text` or `tools`, which hold
the client's own schemas in a Responses reply.

Not covered: the traced request and egress bodies get only the
key-based redaction above, so a credential inside a URL query string
(e.g. in `server_url`) or inside the value of a non-credential key
(e.g. a `"Bearer ..."` string under an arbitrary name) stays readable
there. Every upstream error body and excerpt,
JSON or not, still passes the upstream-text scrub (below) before any
cap, which also redacts a credential-named query parameter
(`?token=...`) and the token after `Bearer `. The bearer token, a
credential-named key's quoted value, an echoed `x-amz-security-token`
value and an account id after the word `account` are found after any
run of blanks: any whitespace character (line breaks included), any
character the log sink escapes (a control, format or other invisible
character, the same set this page's escaping rule covers), or a JSON
escape of one (`\t`, `\n`, `\r`, `\f`, `\b`, `\uXXXX`, or a surrogate pair
of two). With the knob off, the WARN `body_excerpt` renders the upstream
`error.message`, or the redacted body when it carries none, uncut until
the scrub has run. Where a lane carries its own client excerpt in place
of an error body it will not pass on (512 characters, or 256 for the Gemini Cloud Code onboarding error; Gemini is
under development, not ready to use), that
excerpt is scrubbed before it is cut, and the text the scrub sees is
bounded at 65,536 bytes back to the last byte no scrub rule takes, so a
token the bound splits is dropped rather than shown. A rendered error
(`%err` / `?err`) therefore never shows part of a credential the scrub
recognizes that either cut split. An excerpt whose text ran past its
cut always ends in `... [truncated]`, even when the scrub alone
shortened it; a Cloud Code onboarding excerpt the scrub lengthens past
256 characters is cut and marked too. The WARN excerpt is bounded the
same way, stepping back at 65,536 bytes. The Bedrock request-fault
envelope a 400 or 422 carries, and the message a Bedrock in-stream
exception carries, are bounded at 65,536 bytes the same way, stepping
back to the last byte no scrub rule takes, so neither shows part of a
credential that bound splits. The envelope is bounded once it reaches
65,536 bytes after credential-key redaction, which can grow a
smaller raw body past it. The scrub
matches shapes, so upstream text still keeps a secret under a query
parameter or key whose name is not credential-like (`?sig=...`), an
opaque secret with no known vendor prefix, a bearer token shorter than
6 characters (or under 20 with no digit), a URL password that holds a
`/` with no `?` or `#`, or whitespace, a control character, `"`,
`<` or `>`, a 12-digit account id not
written after the word `account`, and an IAM action field holding an
alphanumeric string that starts with an upper-case letter and matches
no known credential shape.

A known residual leak even with the knob ON: `<redacted len=N>` reveals
the char count of the original content. Short fixed-vocabulary prompts
(e.g. "yes" / "no" tool confirms) are disambiguable by length alone. Treat
redacted traces as a length-leaking side channel. A single word, or words
joined by `_`, `-`, `.` or `:`, can stay readable where a provider puts it as
the type, code, field, status, request id or member name of an error.

```bash
# Redacted triage. All four trace directions still fire; user content
# replaced with `<redacted len=N>` markers; model/tools/usage/
# finish_reason intact for diagnosis.
ROUTECTL_LOG=routectl=trace ROUTECTL_LOG_REDACT_PROMPTS=1 \
  ./routectl serve 2>/tmp/triage.log
```

Upstream-authored text. Independent of the knob, text an upstream wrote
is scrubbed before it reaches a log line: AWS ARNs (plain or
percent-encoded), account ids after the word `account`, vendor
credentials keyed on their prefix (`sk-proj-`, `AKIA`, and so on), URL
userinfo (`https://user:pass@host`), the token after `Bearer `, and the
value of a credential-named key (`'authorization_token': '...'`) render
as `[redacted]`. A password may hold a `?` or `#`, so an address with a
`:` in its host part and an `@` after a `?` or `#`, with no whitespace,
control character, `"`, `<` or `>` before it, is hidden up to its last
`@`, one with a port (`https://host:8080/path?mail=a@b`) included. This
covers every rendering of a core error (`%err` and `?err` fields,
including the router's `chain exhausted`, retry and fallback lines: the
`Upstream` body and request id and the free text of `Streaming`, `Auth` and
`NormalizeResponse`; a `?err` field shows the
[reason a reply was refused](#why-a-reply-was-refused) in place of such text), the DEBUG `upstream error body` line,
and the opt-in TRACE `upstream success body` and `upstream response
headers` lines. The complete text is scrubbed first (every string leaf
and key of a parsed JSON body), and only then control-filtered and
capped, so a cap never cuts a credential short of its rule. The error
values themselves keep the raw text for classification; only their
renderings are scrubbed.

### The address of a provider that cannot be reached

One rule covers the lines about a model request, a token count, a
forwarded model list or a request the MITM proxy passes on that could not
be sent:

| Part | In the log |
|---|---|
| Provider address (scheme, host, port) and the `[providers]` entry's name, where there is one | shown |
| Path of the request | shown, control characters filtered, at most 256 characters |
| The path written in the entry's `base_url`, ordinary ones like `/v1` included | shown as `[redacted]` |
| User info in an address, and everything after `?` | never |
| Reason | one of `connection refused`, `timed out`, `name not found`, `TLS handshake failed`, `network unreachable`, `connection closed`, `could not connect`, `request failed` |

```
could not reach https://api.anthropic.com/v1/messages (provider: anthropic): connection refused
could not reach https://openrouter.ai/[redacted]/chat/completions (provider: openrouter): name not found
```

An address routectl derives from a cloud region shows its whole path, so a
Bedrock line shows the model id (an ARN there shows as `[redacted]`).

The text is in the `error` field of the router's `fallback to next`,
`chain exhausted` and `retrying same provider` lines, of
`upstream error sanitized in HTTP response`, and of the proxy's
`upstream unreachable`. The proxy's `the vendor refused a request the
proxy passed on` and the DEBUG `POST chat/completions` show the address and
path in `url` by the same rule. The client never receives any of it.

The rule does not cover a failed token refresh or AWS credential lookup:
those errors keep their own text, which can name the address they called.
It covers no library's lines either. With `ROUTECTL_LOG` set to DEBUG or
TRACE for every target, the HTTP and TLS libraries (`reqwest`,
`hyper_util`, `hyper`, `rustls`) also log the host and port they connect
to, and `cookie_store` (DEBUG, target `cookie_store::cookie_store`) can log
whole cookies a provider sets, values included. Only a cookie marked
`Secure` shows by name alone. Do not share such a log as it is.

### Reasoning-replay degradation WARN

When a request carries reasoning-replay artifacts onto a lane that
rejects them, the router strips them and re-dispatches the same target
once (the fixed strip-repair branch). Each such request emits ONE WARN
PER REPAIR at resolution -- `"reasoning_replay_degraded"` -- in the order
the repairs fired, and none when nothing degraded. A fallback chain can
repair on more than one target, up to the per-request repair ceiling
(five, shared with the envelope-field repair), so a request emits at most
five lines. Each line describes its own target's repair and settlement;
`repair_count` on every line is the request's total, so a request that
repaired once emits exactly one line with `repair_count=1`. The line
carries a CLOSED SET of tokens and counts only, never the artifact
bytes, a reasoning item id, any hash/digest, the session key, or the
upstream body:

| Field | Meaning |
|---|---|
| `action` | What the router did (`strip_repair`) |
| `target_lane` | The lane stripped against (`codex` / `mantle` / `gray`) |
| `state_key` | Sanitized `[providers]` state key of the repaired target |
| `source_schemes` | Distinct source schemes of the stripped artifacts, comma-joined |
| `reason` | Why the strip fired (`upstream_replay_rejection`) |
| `artifact_count` | Count of artifacts stripped: `reasoning_details` entries and `redacted_thinking` parts |
| `repair_attempted` | The strip-repair branch fired |
| `repair_succeeded` | The stripped re-dispatch reached success / first chunk |
| `learned` | The confirmed negative was persisted to the learned registry; always `false` when the upstream said another account made the reasoning |
| `repair_count` | Strip-repairs this request made, the same on every line |

Correlate across the retry/fallback hops with the request span's
`request_id`. A classified replay rejection is converted to a body-free
structured error before it reaches the generic retry/fallback logs, so
the rejection envelope never renders into an `error = ?e` line.

Two verdict-lifecycle lines accompany it at INFO, both carrying
sanitized keys only: `"replay_learn_commit"` when a stripped retry
confirms the negative, and `"replay_learn_clear"` when a later carry
succeeds and lifts a resident one. `state_key` is sanitized at both
sites; `capability_key` is the closed lane-scheme token, never upstream
text.

A commit or a clear can instead be REFUSED by the generation barrier
guarding the learned-capability registry, in which case no verdict
event is produced and the line is a content-free DEBUG rather than the
INFO above: `"replay_learn_stale"` / `"replay_clear_stale"` (the carry
predates the live capability generation), `"replay_learn_reserved"` /
`"replay_clear_reserved"` (an operator purge holds the pair's lease),
and `"replay_learn_exhausted"` / `"replay_clear_exhausted"` (the
incarnation sequence is exhausted). All six carry only the same
sanitized `state_key` and `capability_key` fields as the settling lines
-- no additional detail, since a refusal is definitionally a no-op on
the registry.

Two more DEBUG lines from the same target
(`routectl_router::learned_replay`), with the same two fields, report a
settlement refused because learning is CLOSED for it:
`"replay_learn_closed"` (a commit) and `"replay_clear_closed"` (a clear).
Closed means that, after this carry was admitted, `[capability] enabled =
false` was published or a reload gave a provider entry another address. The
refusal stands even if learning is turned back on before the carry settles:
only work admitted after the close may teach. Nothing is learned or cleared,
no verdict event is produced, and the carry's in-flight slot is released.

### Envelope-field repair WARN

When an upstream rejects a request by naming a WIRE FIELD PATH the router
has a grounded repair for, the router applies that row's transform --
DROP the field, or REWRITE it to the one accepted value the rejection
names as a replacement -- and re-dispatches the same target (the
reactive L0 field repair). A rewrite row whose rejection names no single
accepted replacement, or names the value the request already carries,
repairs nothing. A repaired retry refused for a DIFFERENT field is
repaired again on the same target, so one target can repair several
fields in turn. So is one refused for the field just repaired, or for a
value a learned repair wrote before sending, when the refusal names a
value that target was not sent yet in this request; a value already
sent, a limit no lower than the one sent, or a removed field stops the
chain. Each such request
emits ONE LINE PER REPAIR at resolution -- `"envelope_field_repaired"`, at
WARN, or at DEBUG for a value the config alone set -- and none when no repair
fired. It fires on all three dispatch walks
(`complete`, `stream` pre-content, and `count_tokens`), at request
resolution rather than per attempt. A request whose walk never repairs
twice (the common case) emits exactly one line, unchanged in shape. A
request that repaired several fields, on one target or across a fallback
walk (for example a re-verification canary's repair on one
target and a reactive repair on the next), emits one line per repair in
the order they fired, each carrying its own `state_key`, `field_path`,
and outcome, so one target can contribute several lines. An earlier line
of a chain reads `repair_succeeded=true` when a later refusal of a
different field proved it, even if the request then failed. When one
field was repaired several times in a row, every line reads `repair_succeeded=true`
once the last value is accepted. A token limit reads `learned=true` on the
last line only, the one whose limit is remembered; an effort level or a
thinking type is remembered per refused value, so several lines can read
`learned=true`, each remembering the value that was accepted. The request
repair allowance bounds the count, so a request never emits more than five.

A re-verification canary's repair emits this line and moves the counters
below like any other repair. `learned=true` means the refusal was confirmed
again; a refused VALUE confirms nothing (`learned=false`). Its
`repair_succeeded` reports the repaired retry itself: when that retry fails
for any reason, a refusal of another field included, it stays `false`, even
if a later attempt on the same target succeeds.

The line is content-free by construction. `field_path` is the repair
table's OWN path literal, not text read out of the rejection, so no
upstream bytes can reach the line; the rejected field's VALUE, the
upstream body, and the session key are never carried. The one field that is
not a table literal is `member_path`, which names a member and never its
value:

| Field | Meaning |
|---|---|
| `action` | What the router did: `field_drop_repair` when the upstream refused the field itself, `field_lossy_drop_repair` when the drop served this request on a weaker contract than the client asked for: either the upstream refused only the VALUE sent in the field, and nothing is learned from it, or it refused `parallel_tool_calls` from a client that asked for one tool call at a time and offered a tool the model may call, on an `openai-chat` or `openai-responses` provider (Bedrock Mantle included), which is learned like any refused field, `field_rewrite_repair` when the field was rewritten to the one accepted value the rejection named, a client's `temperature` was moved to the nearest value in the range the rejection named (counted lossy, never learned), or a refused effort level to a lower level the refusal listed (counted lossy: the served value is not the client's; the level is learned only when the refused body's thinking shape lets it be, which the line's `learned` field reports: adaptive or enabled thinking, or an egress with no thinking object, learn; an Anthropic body that omits `thinking` learns only when the refusal says the model does not support the effort level that was sent; disabled or between_tools thinking, or an unreadable shape, learn nothing), `field_rewrite_higher_repair` when a refused effort level was rewritten to a HIGHER level the refusal listed because it listed none lower (counted lossy and learned under the same condition as a lower effort rewrite, see `learned`), or when a client's token limit (`field_path` `max_tokens`) or thinking budget (`field_path` `thinking.enabled.budget_tokens`) was raised to the minimum the rejection named (counted lossy, never learned); in each case the served request may cost more than the one the client sent, `field_ceiling_repair` when a client's token limit was lowered to the ceiling the rejection named, `field_ceiling_fill_repair` when the lowered limit was the one routectl filled in for a client that sent none (lossless: the client asked for no particular limit). Both ceiling repairs learn the named ceiling when it is 4096 or more, in place of a higher one learned before; a smaller one serves this request only (`learned=false`) and leaves an earlier learned ceiling in place |
| `state_key` | Sanitized `[providers]` state key of the repaired target |
| `lane` | Sanitized learned lane (`provider_entry#upstream`) of the repaired target, the key the per-lane lossy map below counts on; `other` for a target with no learned lane |
| `field_path` | The qualified dotted path of the repaired field |
| `reason` | Why the repair fired (`upstream_field_rejection`) |
| `repair_attempted` | The repair arm fired |
| `repair_succeeded` | The repaired re-dispatch reached success / first chunk / a count, or was refused for a different field the sent body carried (which proves this repair, except a re-verification canary's) |
| `learned` | The confirmed verdict was STAGED: admitted into the in-memory learned registry. The durable write is separate and can still be refused; a refused write shows on the doctor panel's `capability_writes`, never here |
| `refused_level` | Effort rewrites only: the refused effort level, a member of the effort rank (`minimal`, `low`, `medium`, `high`, `xhigh`, `max`), or `none` for the setting of a client that turned thinking off. The key is absent, never `none`, on a line that rewrote no level: a refused `none` that was left out reads `action=field_drop_repair` with `field_path` `output_config.effort.none` |
| `chosen_level` | Effort rewrites only: the level written in its place, a member of the same rank |
| `direction` | Effort rewrites only: `lower` or `higher`, where the chosen level sits relative to the refused one |
| `member_path` | Member repairs only: the path of the member the repair removed, one the client carried or a `payload_extras` setting, with array indexes left out, for example `messages.content.<name>` on a Messages or Chat target and `input.content.<name>` on a Responses one, sanitized because its segments are names the client or the config chose. It is a key name, never a value. On such a line `field_path` is the fixed token `carried_member` and `action` is `field_drop_repair`, or `field_lossy_drop_repair` when the member was a client's `parallel_tool_calls: false`, as described under `action`. The member repair runs with `[capability] enabled = false` too, so the field can appear on that line with learning off (`learned=false`) |

A repair on a server on this machine (a loopback `base_url`) reads the same
except that `learned` is always `false`, whatever the `action`: the refusal
is not learned, and the next request is repaired again. Nor does such a
request, once repaired, teach any other capability, however it ends. A
re-probe it held is let go: the DEBUG line `probe_settlement` shows
`outcome=other_error`, and the learned entry stays as it was. Its usage row,
token counts and effect on the breaker are those of any request. A request
that needed no repair can still teach, for example when the server refuses a
capability by name.

The three effort fields are rank tokens, never text read out of the
rejection. A repair that is neither an effort rewrite nor a member repair
carries none of these four fields, so its line holds exactly the eight
fields above them.

Two verdict-lifecycle lines accompany it at INFO, both carrying
normalized keys only: `"field_verdict_commit"` when a repaired retry
confirms a verdict, and `"field_verdict_clear"` when an accepted request
drops a resident one. The commit line reports the in-memory admission and
the event handed on for persistence, not a durable ledger row: that write
can still fail after the line is emitted. `state_key` is the verdict's learned lane
(`provider_entry#upstream`), sanitized at both sites;
`capability_key` is the closed repair-table path literal, never upstream
text, so it is logged as-is for consistency with the WARN line above.

A commit or a clear can instead be REFUSED by the generation barrier
guarding the learned-capability registry, in which case no verdict
event is produced and the line is a content-free DEBUG rather than the
INFO above: `"field_verdict_commit_stale"` /
`"field_verdict_clear_stale"` (the admission predates the live
capability generation), `"field_verdict_commit_reserved"` /
`"field_verdict_clear_reserved"` (an operator purge holds the key's
lease), and `"field_verdict_commit_exhausted"` /
`"field_verdict_clear_exhausted"` (the incarnation sequence is
exhausted). All six carry only the same sanitized `state_key` and
`capability_key` fields as the settling lines -- no additional detail,
since a refusal is definitionally a no-op on the registry.

Two more DEBUG lines from the same target
(`routectl_router::field_verdict`), with the same two fields, report a
commit or clear refused because learning is CLOSED for it:
`"field_verdict_commit_closed"` and `"field_verdict_clear_closed"`.
Closed means that, after the request that would settle the verdict was
admitted, `[capability] enabled = false` was published or a reload gave a
provider entry another address. The refusal stands even if learning is
turned back on before the request settles: only work admitted after the
close may teach. Nothing is learned or cleared and no verdict event is
produced. The request itself is still served, and a repair's single-flight
slot, when it holds one, is released.

A re-verification canary settles through the same registry and logs its
own refusals at DEBUG from `routectl_router::field_verdict`, with the same
sanitized `state_key` and `capability_key` fields:
`"field_canary_confirmation_closed"` (the canary's repaired retry would
have re-confirmed the verdict) and `"field_canary_disproof_closed"` (its
unrepaired request was accepted and would have cleared the verdict).
Closed has the same meaning as above, counted from when the canary was
admitted, and likewise survives a re-enable. Neither settles anything:
the verdict is not refreshed or cleared, pre-flight is not suspended,
nothing is charged to the disproved-request count, and the canary's
cadence and last outcome stay as they were. The claim is released, so a
later canary may claim the identity.

Four counters ride the router metrics snapshot (DEBUG, target
`routectl_router::router::metrics`) so the arm is answerable without a
log level: `rc_field_repair_attempted_total`,
`rc_field_repair_lossy_total`, `rc_field_repair_succeeded_total`, and
`rc_field_verdicts_learned_total`; `rc_field_preflight_lossy_drops_total`
rides it too. All of them, plus the other pre-flight,
parser-blindness, and named-no-row counters, also ride the INFO snapshot below -- the DEBUG snapshot is not readable at a live log level, so an
observability floor satisfied only there would be a floor no operator can
read.
Read them as a pair -- a rising attempted count with a flat succeeded
count means the dropped field was not what the upstream objected to.

`rc_field_repair_lossy_total` is the subset of attempted repairs whose
repaired request carries something other than what the client sent:
`field_lossy_drop_repair` (a drop of a field whose VALUE was refused, or
of a client's request for one tool call at a time),
`field_rewrite_repair` (the field rewritten to the accepted value the
rejection named, a client's `temperature` moved to the nearest value in the
range it named, or an effort level to a lower listed one),
`field_rewrite_higher_repair` (an effort level rewritten to a higher
listed one, or a client's token limit or thinking budget raised to the named
minimum), and `field_ceiling_repair` (a client's token limit
lowered to the named ceiling). It counts reactive repairs only; a choice
left out before dispatch counts under
`rc_field_preflight_lossy_drops_total`. A `field_drop_repair` of a field the lane
does not take, and a `field_ceiling_fill_repair` of the limit routectl
filled in, are not lossy. The same rule decides whether a wire-check
rejection finding answered by a field repair that succeeded reads
`repaired_lossy`. The two counts still differ: this counter counts a repair
when it is made, also one whose retry then fails, and a finding also reads
`repaired_lossy` for a beta flag or a tool that was left out, which this
counter does not count.

The same count is also kept per learned lane (`provider_entry#upstream`,
the `lane` field on the WARN above), surfaced on the INFO snapshot below as
`rc_field_repair_lossy_by_lane` and on the `/status/doctor` panel as
`lossy_repairs_by_lane`. The map names at most 256 lanes; a lane first seen
after that, and a target with no learned lane, count under the overflow
token `other`, which no real lane can equal because every lane key carries
`#`. Total and map move under one lock, so the router's full tally (every
named lane plus `other`, as the doctor panel carries it) sums to
`rc_field_repair_lossy_total`. The INFO rendering is capped at 32 rows like
every row-carrying field on that line: when the tally has more,
`rc_field_repair_lossy_lanes_omitted` says how many were left off, and the
rendered rows then sum to less than the total. There is no `field_path`
split: the WARN already names the path.

Budget exhaustion is kept per learned lane by the same tally rules, surfaced
as `rc_field_repair_budget_exhausted_by_lane` and on the `/status/doctor`
panel as `budget_exhaustions_by_lane`, beside the `repairs_per_request`
bucket array. A rejection counts once when a repair was proposed for it and
the request's shared allowance could not pay; a refusal no repair proposed
for, on an empty allowance, is not exhaustion.

The drop of a refused VALUE never commits a verdict, and neither does any
repair on a server on this machine, so the same rejection is
repaired again on every request that carries the value; a lossy count
rising with the attempted count and a flat learned count is that steady
state, not a fault. The captured `anthropic-api` `thinking.display` enum
rejection is one such case today, and a refusal naming a token limit
below 4096 is another. On any other provider a rewrite or any other client ceiling repair
commits its verdict, so later requests are adjusted before dispatch and
count under `rc_field_preflight_actions_total` instead.

One SETTLEMENT limitation to read alongside the counters, because it
makes two token-count call paths behave differently on purpose. The
verdict lifecycle needs the caller to drain the dispatch metadata's
learned/cleared rows to the capability-event ledger: a verdict persisted
in memory whose row never reached the ledger would be invisible to the
next warm rebuild, and a verdict CLEARED without a row would be
resurrected by it. So the result-only `count_tokens` entry point --
which hands its caller no metadata -- neither learns nor clears. It
still repairs, so the count it returns describes a body the upstream
would accept; it simply records no verdict either way, and
`rc_field_verdicts_learned_total` never moves for such a call. The
`/v1/messages/count_tokens` endpoint uses the metadata-carrying variant
and drains it, so operator-visible traffic does settle. The two messages
walks always settle.

Two target shapes are excluded from the repair ENTIRELY -- not merely
from minting -- so neither appears in any of the counters and neither
has its request body touched: a target whose `base_url` names a local
destination (the rejection is not attributable to the wire format that
hop was configured with), and a target authenticating with a FORWARDED
client credential (routectl owns no credential there, and one client's
rejection would otherwise mint a verdict that steers every other client
through that entry). Both refusals apply on every walk, including the
non-settling result-only token count: a target this stage cannot
attribute a rejection to is one it must not act on, not just one it must
not learn from.

### Live wire-check WARNs (`routectl_router::wire_check`)

The live wire check compares a sample of successful attempts' bodies
across each hop and records what an upstream rejection named. Three
WARNs share the target `routectl_router::wire_check`:

| Message | Meaning | Fields |
|---|---|---|
| `wire check found an unexplained difference` | A checked attempt's body lost, moved, changed or gained a member that no routectl transform declared. Fires once per (lane, path, path class) | `lane`, `leg`, `path`, `path_class` |
| `upstream rejected a request field and it was not repaired` | An upstream rejection named a request path and field repair did not fix it: nothing repaired it, or the repaired retry failed. The client then normally received that rejection or the retry's error, unless a later attempt or another target answered the request. Fires once per (lane, path); repaired rejections never WARN | `lane`, `leg`, `path`, `provenance`, `field_repair_outcome` |
| `wire check warning dedup is full; new paths are counted but no longer warned` | One kind's dedup set reached its cap. Emitted once per kind; later new paths of that kind stay silent while their counters and findings still record | `kind` (`loss` / `rejection`), `cap` |

A rejection naming client `anthropic-beta` flags carries no body path,
so it is joined to the router's beta repair instead: once the attempt
sent without those flags succeeds, the rejection counts as
`repaired_lossy` (the client asked for the flag) and never WARNs; a
failed repaired attempt leaves it unrepaired. A rejection answered by
leaving out another optional part (a web search, the blocks that announce
a tool change, or an effort of `none`), or by sending search results as JSON
data after a refusal routectl does not recognize, is joined the same way. The
refusal that names `searchResult` is a field repair instead and counts as
`repaired`. The retry
itself logs `retrying once without an optional part of the request` at
DEBUG on `routectl_router::router::learn_engine::learn_beta_repair`, with
`state_key`, `capability_key` and `reason`: `named` when the rejection
named the part, `unrecognized` when routectl did not recognize it and
left out the effort of `none` or the web search, or sent the search results
of a Bedrock Converse request as JSON data, in case that was the cause. An `unrecognized` one is never learned, so it repeats on each
request.

Field values are closed labels: `lane` is `<ingress>-><egress>` (for
example `anthropic->bedrock-invoke`), `leg` is `request` / `response`,
`path_class` is `missing` / `moved` / `changed` / `added` /
`translation_unconsumed`, `provenance` is `client_unchanged` /
`client_changed` / `routectl_added` / `unlocalized` / `n_a`, and
`field_repair_outcome` is `unrepaired` on this line.

Three counters ride the router metrics snapshot (DEBUG, target
`routectl_router::router::metrics`): `rc_wire_loss_total{lane,path_class}`,
`rc_wire_check_total{lane,outcome}` and
`rc_request_refused_local_total{lane,reason}`. The last counts requests
routectl refused on its own, without an upstream answer, once each: `lane`
is the ingress feeding the refused target's egress, or `<ingress>->local`
when the ingress refused the request while parsing it, and `reason` is one
token of the closed refusal vocabulary (`cache-breakpoint-cap`,
`cache-ttl-order`, `tool-call-id-missing`, `field-type`,
`previous-response-id`, `beta-header-cap`, `schema-depth`, `schema-size`,
`translation-accounting`, `tool-pairing`, `unrepresentable`,
`forwarded-bearer-missing`, `cloak-relocation`, `gemini-seed`,
`unparseable`; `gemini-seed` belongs to Gemini, which is under development,
not ready to use). The same rows, with a last-seen time, are
listed under `wire_check.local_refusals` in `/status/health`.

`path` names the place in the body the check started from, the client's on
the request leg. An `added` value has no place there. When it is a member of an
object, it is named under the place that object has in the body the check
started from. When it is an element of a list, it is named at the index it has
in the other body. So when routectl sorts a tool list, a change inside a tool, a
member added to it included, is reported at the index the client sent that tool
at, and a whole tool that was added at its index in the sorted list. The sort
and the renamed tools are not reported themselves.

`path` is a sanitized RFC 6901 pointer, never a body value. An object
key renders verbatim only when it is a short ASCII identifier outside an
object whose keys a client, its user or a tool chooses. Any other key
renders as `*`, and so does everything below it. Masked in this way are the
keys below `metadata`, `client_metadata`, `tags` and `labels`; a tool call's
arguments and a tool's `input_examples`; an object where a list of blocks or
items belongs, as in a tool's own output; header maps, prompt `variables`,
`env`, `attributes`, `configs`, `logit_bias`, `chat_template_kwargs` and
`provider_extras`. In a tool's or an answer's schema only the words of JSON
Schema render. Pointers are capped in depth and length, so a
long one names an ancestor of the location. Losses and rejections keep
separate dedup sets, so a stream of distinct rejection paths cannot
silence a loss WARN. Loss findings and unrepaired rejections inside the
status window, with timestamps, are listed under `wire_check` in
`/status/health` (`loss_findings`, `unrepaired_rejections`).

### Why a reply was refused

When routectl cannot accept what a provider sent, the log says which member was
wrong and how, and never a value of the reply. These lines carry it, in the same
words for every provider format:

- A stream whose response head the client has: the WARN `upstream stream error
  -- emitting terminal error event`, in `reason`. Its `kind` says how the stream
  failed:

  | `kind` | Meaning |
  |---|---|
  | `rejected_chunk` | the provider sent something routectl cannot accept; `reason` says what |
  | `connection_cut` | the provider's bytes stopped before the reply's end |
  | `provider_error` | the provider reported an error inside the stream |
  | `other` | anything else, such as a limit of routectl's own |

- A whole reply: the ERROR `response normalization failed; suppressed in HTTP
  response`, in `detail`, when the client gets the failure. When another target
  answers instead, the reason is in the `error` of the router's WARN `fallback to
  next`, for a whole reply as for a first chunk. Two cases log the WARN
  `upstream error sanitized in HTTP response` instead, in `reason`: a Gemini body
  that is not JSON, and a Responses reply with an event that is not JSON or
  without its `response`. A reply that was cut has no reason, and its class is
  `network_error`. The transport's error is in that ERROR, or for Gemini and
  Responses in the `error` of the router's WARN named below.
- A stream refused at its first chunk, before the client has the response head:
  the WARN `upstream error sanitized in HTTP response`, in `reason`, or the ERROR
  above for a Chat chunk that is JSON of the wrong shape.

```
WARN routectl_cli::handlers::ingress_handle
  kind="rejected_chunk" reason=choices[0].index: expected u32, found string
  detail=upstream stream error
  "upstream stream error -- emitting terminal error event"

ERROR routectl_cli::handlers::ingress_handle
  provider=claude detail=content[1].signature: expected string, found null
  "response normalization failed; suppressed in HTTP response"
```

The text is the member's path, then `missing`, or the type expected and the type
found. A chunk that is not JSON has the line and column where it broke. A path
ends in `*` when the fault is somewhere inside the member before it, such as
`output[0].content[0].*: expected array, found string`: the parts of some
replies are read as a unit, and which member failed is not known. A member name
is cleaned and cut at 64 characters, since the provider may have chosen it. The
text holds no value, so `ROUTECTL_LOG_REDACT_PROMPTS` leaves it readable.

A refused reply has the class `refused_reply` (`refused-reply` in the usage
database), and the request moves on to the next target: see
[A reply routectl refuses](CONFIGURATION.md#a-reply-routectl-refuses). The reason
is then in the `error` of the router's WARN `fallback to next`, or of `chain
exhausted` when no target is left. In that case the request logs one of the
lines above too, so one failure can have two lines.

```
WARN routectl_router::router::dispatch_loop
  provider=claude model=sonnet state_key=sonnet
  error=NormalizeResponse("claude", "content[1].signature: expected string, found null")
  "fallback to next"
```

### An empty stream in the log

A stream that ended without content and was not an answer (see
[A stream that ends without content](CONFIGURATION.md#a-stream-that-ends-without-content))
names its finish reason in the `error` of the router's WARN `fallback to next` or
`chain exhausted`. When no target is left, an HTTP 502 names it to the client too.
A client whose stream has already started reads only `upstream stream error`.

```
WARN routectl_router::router::dispatch_loop
  provider=claude model=sonnet state_key=sonnet
  error=Streaming("claude stream closed before any content arrived, finish reason: stop (buffered: role, finish)")
  "fallback to next"
```

One that was the answer logs one DEBUG line instead:

```
DEBUG routectl_router::router::stream_commit
  provider=claude upstream=claude-sonnet-4-5 finish_reason=content_filter
  "stream ended without content; delivering its finish reason"
```

The reason is one of these words, never the provider's own text:
`content_filter` (a refusal or a block), `length` (the output token limit),
`context_window` (the context window was full), `stop`, `tool_calls`, or `other`
for any reason routectl has no word for. A Responses provider that ends a reply
as incomplete without saying why is also `other`. Several choices that ended
differently give several words. A stream that no finish reason ended names none.

### Why part of a reply was lost

Two readers do not refuse a reply for a wrong member and go on without what it
held: the Messages stream reader (anthropic-api and Bedrock Invoke), for an event,
a content block or a delta of a known type, and the Responses stream reader, for
the body of the event that ends the stream. Each logs one WARN on
`routectl_providers::reply_read`:

```
WARN routectl_providers::reply_read
  provider=claude event_type="content_block_delta"
  reason=delta.text: expected string, found null
  "upstream stream event has a wrong member; what it held may be lost"
```

`event_type` is the upstream event and `reason` the same text as for a refused
reply, with the path starting at the member of that event. A reply logs the same `event_type`
and `reason` once, however often the provider sends it, and at most 16 such lines
in all.

| Event | What is lost |
|---|---|
| A Messages event with a wrong member of its own | The event is skipped. |
| `content_block_start` or `content_block_delta` with a wrong member in its `content_block` or `delta` | Only a Messages client may still get the block or the delta, as the provider sent it. |
| `response.completed`, `response.incomplete` | What the body says: the finish reason and the usage. |
| `response.failed`, `response.cancelled` | The provider's error. The client gets a general one. |

For a Messages event a DEBUG line on `routectl_providers::anthropic_api::types_sse`
also has the parser's own text. That text can quote a value of the reply; what
looks like a credential is redacted in it.

One shape is tolerated without a line: a value of the wrong type in a Chat stream
read for `<think>` tags, which counts as absent.

### Missing stream terminals

A stream that answered HTTP 200 but closed before its lane's terminal event
(anthropic-api and Bedrock Invoke `message_stop`, Converse `messageStop`,
an openai-responses terminal `response.*` event, openai-compat `data: [DONE]`
or a `finish_reason`, a Gemini `finishReason` or prompt-level `blockReason`
other than an empty or `*_UNSPECIFIED` value; Gemini is under development,
not ready to use) ends with the lane's `stream ended without a terminal
event` error and its WARN. Each such stream is counted once, at the point the
lane decides the stream was cut, in two places: the request's
`missing_terminals` usage column, and `rc_missing_terminal_total` on the
router metrics snapshot (DEBUG, target `routectl_router::router::metrics`), a
process-wide total since start with no labels; the WARN names the lane.
openai-responses counts on the stream path and on `complete()`, which reads
the same stream. On openai-compat, `[DONE]` does not end a stream cleanly
while a tool call is unfinished: when a choice has no `finish_reason` and the
arguments of one of its calls are neither empty nor one whole JSON value, the
stream ends with the same truncated tool-call error as a stream cut there
without `[DONE]`. A delta with a missing or unusable `index` belongs to call 0,
as Messages and Responses clients receive it. Not counted: an openai-compat
stream that closes mid tool-call, with or without `[DONE]` (it ends with that
truncated tool-call error), a stream the client or a caller stops reading
before the end, and a stream that ends with its own upstream or decode error.
An openai-responses stream whose upstream sent an `error` event with a code and
no terminal event ends with that error, so it is not counted either.

### Rejected routectl edit WARN (`routectl_router::router::learn_revert`)

When an upstream rejection names a path routectl itself put on the wire --
a declared edit, or a `routectl_added` path no declaration explains -- the
router WARNs. A refused operator payload extra is handled like a client's own
field (see [Refused `payload_extras` setting](#refused-payload_extras-setting-warn)).
A placed cache marker is undone and the attempt re-sent once, when the undo
restores exactly what the client sent and the repair budget allows, and nothing
is learned from it. Another declared match reaches the field repair, which can
learn from it, only in these cases: the edit filled a required field; it
carried a value (a renamed or folded field, a learned value, or an earlier
repair) and the rejection names a new value to send instead; or the
rejection lists the effort levels the model takes. Any other declared match
is left unrepaired and teaches nothing.

| Message | Meaning | Fields |
|---|---|---|
| `routectl_edit_rejected` | An upstream rejection named a path a routectl edit put on the wire. Fires once per (lane, path pattern, attribution), naming the first concrete path seen | `lane`, `path`, `edit_site` |
| `routectl_edit_rejected dedup is full; new paths are no longer warned` | The dedup set reached its cap. Emitted once; later new paths stay silent | `cap` |

`lane` is the same `<ingress>-><egress>` label as above. `path` is the
masked, sanitized RFC 6901 pointer (client keys render as `*`, under the
same rules as the wire-check `path`). `edit_site` is the declared edit's
site label (for example `operator_payload_extras`, `cache_placement`,
`model_rename`), `conflict` when several different declared edits match the
path (operator payload extras in one map with masked keys are told apart by
whether the rejected key was added or rewritten), or `undeclared` for a `routectl_added` path no declaration explains
(that rejection then goes to the learners as usual). The dedup key is the
path pattern: every array index renders as `*`, so `/messages/0/x` and
`/messages/7/x` share one warning (the line prints `/messages/0/x`, the
first one seen) while `/tools/0/x` warns again. The dedup set holds at most
1024 (lane, path pattern, attribution) entries per Router and starts empty
again when a config reload rebuilds the Router.

### Effort none refused in unknown words WARN

One line on `routectl_router::router::learn_engine::learn_beta_repair` when an
OpenAI-format provider refuses a request that turns thinking off (an effort of
`none`) with a 400 or 422 routectl does not recognize. The request is sent once more
without the setting and nothing is remembered, so every later turn with thinking off
pays the same extra call. The line is written whether or not the second request is
accepted: when it is refused too, the setting was probably not the cause. Written
once per provider entry, model and setting, and again after a restart or an accepted
config reload.

| Message | Fields |
|---|---|
| `effort of none refused in unknown words; retried without it` | `provider`, `model`, `setting`, `remembered` (always `false`) |
| `unreadable effort refusal dedup is full; new models are no longer warned` | `cap` (1024); written once |

`setting` is `reasoning_effort` on a Chat provider and `reasoning.effort` on a
Responses one. The line carries no upstream text. The provider's own words are in the
`body_excerpt` of the WARN `upstream error` line just before it.

### Refused `payload_extras` setting WARN (`routectl_router::router::config_value`)

One line when routectl leaves out or replaces a value from the config because
the provider refused it. Written once per provider entry, model, setting and
`learned`, so at most twice per setting, and again after a restart or an
accepted config reload. It never carries the value, at any level.

| Message | Fields |
|---|---|
| `payload_extras setting refused by the provider` | `provider`, `model`, `setting`, `action`, `learned` |
| `payload_extras setting dedup is full; new settings are no longer warned` | `cap` (1024); written once |

`setting` is the name as the config writes it, `zz_map.a` for a nested one.
`action` is `removed`, `replaced` (an effort level), or
`undone_not_remembered`: the client's own value or none was sent instead, and
the next request pays one more call. That is the answer when the provider
refused only the value, and when it refused a field that is not remembered: an
entry of a list, a member named through its object's `type`, a key that contains
a dot, a key under one made of digits, a key named `context_management`,
`advisor`, `tool_changes` or `reasoning_replay`, or `output_config.effort` as a
field.
`learned` says whether a learned refusal is behind this change: `true` when this
request taught it or an earlier one had; `false` when this request taught
nothing, because the setting was only undone, its retry failed, another request
was teaching the same thing, the setting is forced, or the server is on this
machine.

For a value the config alone set, `envelope_field_repaired` and the per-request
`envelope_field_preflight` line are DEBUG instead of WARN. When the client set
the same field too they stay WARN, on every request.

### Envelope-field pre-flight decision DEBUG + WARN

The PROACTIVE counterpart of the repair WARN above. When a resident learned
verdict is settled and confirmed, the router rewrites the request BEFORE
dispatch rather than waiting for the upstream to reject it again, and every
such decision is reported. Two tiers, because they carry different
information:

- **DEBUG, one line per DECISION**, acting or not, event
  `"envelope_field_preflight"`. A fail-open is the routine case -- most
  requests on most targets have no eligible verdict -- so a WARN per decision
  would make an ordinary request look faulty and bury the reportable one.
- **WARN, exactly ONE per REQUEST**, and only when at least one decision
  actually acted on something the client set. A request that rewrote a client's
  request before dispatch is the reportable event; one that changed nothing is
  not.

A decision is per CLOSED-TABLE ROW per target, not per target: one request can
carry rows of two transform classes at once and each clears its own gates, so a
per-target record would report only one of two facts. A fallback chain
therefore emits one DEBUG per row per target it planned. An effort rewrite
adds decisions of its own: having written a learned level, the planner decides
that level's row next and keeps going while each written level's verdict acts,
so one carried effort row can produce several decisions, the last of them the
refusal that ended the chain (`not_eligible`, or `value_already_sent` when the
stored level is one the request already emitted).

| Field | Meaning |
|---|---|
| `event` | `envelope_field_preflight` on both tiers |
| `action` | `field_preflight_drop`, `field_preflight_lossy_drop`, `field_preflight_rewrite`, or `field_preflight_ceiling` (the acting decision's own reason token), attached ONLY to a record that acted -- labelling a fail-open with it would name an action the walk did not take |
| `acted` | DEBUG only: whether this decision rewrote the request |
| `state_key` | Sanitized `[providers]` state key of the target the decision was planned for |
| `field_path` | The closed-table qualified dotted path the decision considered, or `none` when the request carried no grounded field or on the whole-target `unattributable_target` record (an attributable entry whose kind or egress no longer matches the target) |
| `transform_class` | `envelope` or `prefix_impacting` -- what decided which gates the decision had to clear. `none` only for a decision that considered no row |
| `reason` | DEBUG only: closed-set token naming why the decision acted or fell open (below). The WARN has no `reason` field; its `action` carries the acting decision's reason token |
| `chosen_level` | On an acting effort rewrite: the level it wrote, a member of the effort rank (`minimal`, `low`, `medium`, `high`, `xhigh`, `max`), the same tokens as the repair WARN's field of that name. `none` on every other decision, a `none` that was left out included: no level is ever replaced by `none`. The level it replaced is the last segment of `field_path` |
| `direction` | On an acting effort rewrite: `lower` or `higher`, where `chosen_level` sits relative to the replaced level, the same tokens as the repair WARN's field of that name. `higher` means the served request may cost more than the one the client sent. `none` on every other decision |
| `provenance_phase` | Detection phase of the acting verdict the decision rested on (`f1` / `f2` / `f3`), or `none` for a decision no authorization permitted |
| `provenance_source` | Evidence source of that verdict (`live` / `probe`), or `none` |
| `confirmations` | Acknowledged confirmation cycles backing the verdict at authorization time. `0` for a decision no authorization permitted -- honest rather than a sentinel, since zero confirmations is exactly what authorized it |
| `canary` | Where that identity's re-verification stood when the decision was authorized (`counting` / `due` / `in_flight`), or `none` |
| `canary_last_outcome` | The last settled canary outcome for that incarnation (`confirmed` / `regressed` / `inconclusive`), or `none` when none has settled |
| `member_path` | Both tiers: on a decision about a member the client carried or a `payload_extras` setting, the sanitized path of that member (its segments are names the client or the config chose; `field_path` is then the fixed token `carried_member`). `none` on every other decision |
| `decisions_acted` | WARN only: how many decisions rewrote something |
| `decisions_planned` | WARN only: how many decisions were recorded for the request, including the refusal that ended each effort chain, so it can exceed the number of rows the request carried |

The five PROVENANCE fields answer "on what evidence?", and they are populated
from the exact authorization snapshot that permitted the action -- never re-read
afterwards, because the identity's state can move between the gates clearing and
the line being emitted, and a re-read would report a provenance the rewrite was
never authorized under.

They appear on BOTH tiers, and the pairing is what makes the two correlate: the
DEBUG line carries the provenance of the decision it describes, and the WARN
carries the provenance of the HEADLINE decision it names. So scanning the DEBUG
lines for the `state_key` a WARN named lands on a line with the same phase,
source, confirmation count, and canary posture.

They are `none` / `0` on every REFUSAL, and on a refusal only: a refusal held no
authorization, so reporting one would attribute permission to a decision that had
none. A `canary_restored` decision DOES carry them even though it did not act --
the authorization permitted an action, and the planner spent it on a
re-verification rather than a rewrite.

The WARN NAMES one acting decision, chosen by three rules in order:

1. **Highest impact wins** -- `prefix_impacting` over `envelope`. One line
   stands for the whole request, and what an operator needs from it is the worst
   thing that happened: a request that rewrote a cache prefix AND an envelope
   field is a prefix-impacting event, whatever else it did.
2. **Among equal impact, a `field_preflight_lossy_drop` wins**, so the line
   names the lost choice when another field was dropped beside it.
3. **Among the rest, the FIRST planned wins** -- which matches the DEBUG
   order above. So after reading a WARN, scanning the DEBUG lines for the
   `state_key` it named lands on the decision it meant, rather than on an
   earlier equal-impact one the WARN skipped. Equal-impact ties are ordinary: a
   two-seat fallback chain whose seats both act on the same class produces one
   on every such request.

Naming one decision never narrows the counts. `decisions_acted` and
`decisions_planned` always describe every decision recorded for the request, so
the headline choice hides nothing. `decisions_planned` counts the refusal that
ended an effort chain too, though it acted on nothing.

Every effort row is `envelope`, so on an effort chain (`xhigh` written to
`high`, then `high` to `medium`) the WARN names the FIRST hop and its
`chosen_level` is that hop's level (`high`). The level that went out is the
`chosen_level` of the last DEBUG line with `acted=true` for that `state_key`
(`medium`).

The `reason` vocabulary is closed. Each token is a different operator
situation, and they are deliberately not collapsed -- which gate is holding is
the whole information content of a fail-open:

| `reason` | Meaning |
|---|---|
| `field_preflight_drop` | ACTED: the mapped field was dropped from the per-target request before dispatch |
| `field_preflight_lossy_drop` | ACTED: the same drop, of `parallel_tool_calls` on an `openai-chat` or `openai-responses` provider (Bedrock Mantle included) from a client that asked for one tool call at a time and offered a tool the model may call. The provider was not told, so the reply may hold several calls |
| `field_preflight_rewrite` | ACTED: the mapped field was rewritten to the verdict's stored value (a member of the row's closed accepted set) before dispatch. A rewrite verdict is never canaried: it re-verifies through decay |
| `field_preflight_ceiling` | ACTED: the request's token limit was above the verdict's stored ceiling and was lowered to it before dispatch. A ceiling never raises a limit, and a ceiling verdict is never canaried: it re-verifies through decay, and the next rejection after it lapses re-learns the limit |
| `no_grounded_field` | The request carries no closed-table field in the target lane's view. A Bedrock Mantle sub-lane's view holds only rows grounded by a refusal captured on that sub-lane, so a Mantle target reports this for a request carrying none of them |
| `unsupported_lane` | The capability kill switch is off, or the target's provider kind is not one field repair acts on (`anthropic-api`, `bedrock`, `openai-compat`, `openai-responses`) |
| `unattributable_target` | A rejection from this target could not be attributed to a routectl-owned seat. Reported for each carried field when the target authenticates with a forwarded client credential, or its entry is gone, is on a provider kind outside the admitted set (`anthropic-api`, `bedrock`, `openai-compat`, `openai-responses`), has no classifiable egress base URL, or names a local hop. Reported once for the whole target, with no `field_path`, when the entry is attributable but its kind or egress no longer matches the target's: a reload re-kinded it, or repointed it between a Mantle sub-lane and its direct sibling in either direction. A Mantle entry whose region names no endpoint reports this per carried row its own Mantle view admits, and `no_grounded_field` when the request carries none; config validation rejects such a region at load |
| `masked_by_override` | An operator `force_supported` override masks this field's capability cell for this target. The operator has said to send the field; the learned verdict is NOT deleted |
| `no_identity` | No identity could be minted for the field on this target |
| `not_eligible` | No settled, acknowledged, acting verdict -- covers absent, lapsed, canary-suspended, zero acknowledged confirmations, a pending inferred verdict (one observation, see below), and a verdict whose state moved under the eligibility read |
| `below_quorum` | The verdict IS eligible, but its acknowledged confirmation count is below the quorum this transform class requires. A prefix-impacting rewrite needs two confirmed cycles; one is not enough |
| `no_target_opt_in` | A prefix-impacting transform whose quorum is satisfied. No target is ever admitted to prefix-impacting pre-flight, so a content rewrite stays dormant however well confirmed the verdict |
| `ambiguous_mutation` | The transform was authorized but removed nothing, or reported success while its field was still present. Fails open to a byte-equivalent original |
| `no_stored_value` | The verdict is authorized, but its field is repaired by writing a value rather than by dropping it, and the verdict carries no stored value for the incarnation it acts on (none was recorded, or the ledger token was refused on replay). Neither applied nor canaried |
| `value_already_sent` | The verdict is authorized and carries a stored value, but the request already sends exactly that value. Nothing to rewrite. On an effort row also: the stored level is one this request already emitted before an earlier pre-flight rewrite, so following it would loop |
| `within_ceiling` | The verdict is authorized and stores a token ceiling, but the request's limit is already at or below it, or the stored ceiling is below 4096, the lowest pre-flight applies (such a ceiling is inert: the request keeps its own limit). Nothing to clamp: a ceiling only ever lowers a limit |
| `canary_restored` | This request is the re-verification canary: the tested field was RESTORED rather than dropped, and the upstream's answer re-verifies or disproves the verdict. Never reported for a verdict on a field a free token count re-checks (on a lane that has such a count): that verdict's only recovery is the re-check, so its repair keeps applying instead |
| `capability_writer_unhealthy` | Durable capability-event persistence cannot currently be guaranteed, so learned pre-flight is suspended for EVERY verdict. Not a verdict gate: it says nothing about whether the verdict is right, only that a wrong one could not be durably retracted (the clear, the purge, and the confirmation are all capability-event writes). Held while ANY of three monotonic failure counters is nonzero -- a store fault, a capability write the channel refused as full, or one it refused as closed -- so a SINGLE failure holds it for the life of the process, including one that happened at boot before the gate was wired. Ordinary usage-record drops are excluded: telemetry falling behind says nothing about capability persistence. Reactive forward-and-repair is unaffected and still serves every request -- see the status token of the same name |

**Inferred-tier verdicts.** The pre-flight gates never read a verdict's
attribution tier (`signal_tier` on the `field_verdict_commit` line): a verdict
learned from an INFERRED attribution drives pre-flight exactly as a
self-identifying one does, once it acts. What differs is when it starts acting.
A self-identifying verdict acts once its repair is first
[proven](CONFIGURATION.md#learned-capability-tempo-capability). An inferred one
persists PENDING at that point and acts only when a proven repair on a later
request corroborates it within `inferred_window_hours` of the first; a
corroboration arriving later restarts it as a fresh pending observation, and
two rejections inside one request count once. While pending, its durable
confirmation acknowledgment is refused, so pre-flight reports `not_eligible`
and the request goes out as the client sent it, to be repaired reactively
again. The effort rows' only inferred source that names a level to move to is
the Bedrock serde refusal (``unknown variant `<x>`, expected one of ...``): an
inferred effort verdict from it rewrites before dispatch only once the
second request's proven repair has corroborated it and that commit's
durable write has been acknowledged.

Content-free by construction, at BOTH tiers. Every field is a closed-set
token, a code-authored path literal, a `sanitize_for_log`-sanitized state key
or member path, or a boolean/count. The member path is the one field whose
text the client chose: it names a member, never its value. No request values, no response body, no credential, no
session key, and no upstream text at any verbosity. That matters most for the
`prefix_impacting` class, whose dropped value is a system prompt rather than an
enum token: the line names the path and the class, never the content.

### Field-verdict snapshot INFO (status / doctor)

One aggregated INFO line, `"envelope field verdict snapshot"`, carries the whole
observability floor -- so the repair counters above, every resident field verdict,
the probe scheduler's state, and the usage writer's health stay visible without
polling metrics or reading the response body.

The line is emitted ON CHANGE, with an HOURLY HEARTBEAT. Building the surface
(a `/status/health`, `/status/doctor`, or `/status` request) offers a line to a
daemon-wide gate, which admits it only when the line's content differs from the
last admitted one, or when an hour has passed since that one. The content
comparison covers every field on the line except the two clock-derived fields
(`rc_probe_next_retry_ms` and `rc_probe_oldest_due_ms`), which count down and up
on every poll while nothing an operator acts on has changed. So a dashboard polling every few seconds over a
quiet daemon yields one line an hour, and a change shows up on the next poll. The
heartbeat is what tells "nothing changed" apart from "no one is polling".

NO POLLER, NO LINE. The line is driven by status requests only; nothing emits it
on a timer of its own. A daemon nobody polls writes none, however long it runs, so
an absent line means no status surface was read -- not that the state is empty.

Within one request, at most one line is offered: the `/status` aggregate builds
BOTH panels but offers once, because two identical snapshots for one moment would
carry different timestamps.

The arbitration is a request-scoped CLAIM rather than a pre-assigned emitter, and
the difference is operationally visible: each panel is built through a guard that
degrades a failing data source to an unavailable panel, and an unavailable build
never reaches its logger. With a pre-assigned emitter, a failing health panel took
the whole line down for that request. With a claim, whichever builder reaches the
logger first wins it -- so health failing still lets doctor offer the line.
Suppression is about the log only; both panels' data is built in full.

A daemon serving with NO on-disk config path offers the line from the doctor branch
too, with unavailable budget data. There is no report to build there, but the
observability floor is about the router, not the report: the counters, the verdict
rows, the probe state, and the writer health all come from state that branch has in
full, and only the per-provider caps (which come from config) are missing. Staying
silent would mean a config-less daemon satisfied the floor only through
`/status/health`.

Reading it is PURE: no lane activates, no cadence advances, no re-verification slot
is claimed, and no work is scheduled. A status poll runs every few seconds, so a
read that mutated would re-verify verdicts on the dashboard's refresh interval and
consume the slots real traffic needs.

| Field | Meaning |
|---|---|
| `rc_field_repair_attempted_total` | Same counter as the repair WARN section above |
| `rc_field_repair_lossy_total` | Same counter as the repair WARN section above: the subset of attempted repairs whose repaired request carries something other than what the client sent (a value-refused drop, a drop of a client's request for one tool call at a time, a rewrite to a lower or higher value, or a lowered client token limit), by the same rule as the `repaired_lossy` wire-check outcome. Rising with the attempted count while `rc_field_verdicts_learned_total` stays flat is a lane refusing a value, not a fault |
| `rc_field_repair_lossy_lanes_total` | Count of lanes the lossy map HAS, before the render ceiling: at most 256 named lanes plus `other` when it has counted anything |
| `rc_field_repair_lossy_lanes_omitted` | Lane rows the render ceiling dropped; non-zero says the map field is a SUBSET |
| `rc_field_repair_lossy_by_lane` | The lossy map rows that fit, one `{ lane, lossy }` per lane in lane-key order then `other`: `lane` is the sanitized learned lane or the overflow token `other`, `lossy` its share of `rc_field_repair_lossy_total`. Capped at the same 32-row code constant as the verdict rows |
| `rc_field_repair_succeeded_total` | Same counter as the repair WARN section above |
| `rc_field_verdicts_learned_total` | Same counter as the repair WARN section above: verdicts STAGED (admitted into the in-memory learned registry) after a confirmed repair, from the same settlement that sets a repair line's `learned`. Not a count of durable writes; a refused write shows on the doctor panel's `capability_writes` |
| `rc_field_outstanding_unconfirmed_total` | CURRENT: requests riding on a verdict no canary has re-confirmed yet, summed over every resident identity. Rises and falls -- exposure that MIGHT later be disproved |
| `rc_field_disproved_requests_total` | LIFETIME: requests that applied a repair a canary later DISPROVED. Monotonic, never falls (including across a clear or reload), and counts requests AFFECTED rather than canary attempts -- one disproof of a verdict that repaired forty requests charges forty |
| `rc_field_preflight_actions_total` | ADOPTED ROW REWRITES: one per closed-table row whose transform was applied before dispatch, NOT one per request. A request carrying rows of two classes rewrites two surfaces and exposes two identities, so it counts two. Read alongside the per-REQUEST WARN below, whose unit is deliberately the other one -- this counter measures exposure, that line reports an event. The count that answers "is pre-flight acting at all", which no log level can. Rising here while `rc_field_repair_attempted_total` stays flat is the feature working: the upstream no longer sees the field, so the reactive arm has nothing to repair |
| `rc_field_preflight_lossy_drops_total` | The subset of `rc_field_preflight_actions_total` that left out a client's request for one tool call at a time (`field_preflight_lossy_drop`), on an `openai-chat` or `openai-responses` provider, Bedrock Mantle included. Pre-flight rewrites and lowered token limits are NOT included, though they also change what the client asked for. Counted per target, whether or not that target served the reply: a target that refused the choice and was repaired counts under `rc_field_repair_lossy_total` instead, so one request that falls over can count under both, or more than once |
| `rc_parser_unlocalized_total` | Upstream rejections eligible to name a field whose envelope the parser located NO field path in -- the am-I-flying-blind metric, modeled on `rc_bedrock_validation_unmatched_total`. A rejection whose located path has no repair row is NOT counted here; it counts in `rc_field_named_no_row_total`. Also counts every rejection laid to a defective tool-call transcript, whatever path it names, since no field verdict may be drawn from one. Both kinds count only on lanes that learn: a rejection on a target that dispatches on a forwarded credential, or while `[capability] enabled = false`, counts on neither, so the ratio's denominator is the learning lanes' rejections, not all traffic. Expected NON-ZERO on real traffic even when everything is healthy, since most caller-shaped 4xxs are not field rejections; the signal is its RATIO against the learned and repaired counts, which is why it is reported beside them. Deduped once per request per target |
| `rc_field_named_no_row_total` | Upstream rejections eligible to name a field whose located path the lane's repair table resolved no row for: the parser saw the field and routectl has no repair for it, so this is not parser blindness. Resolved as the repair's own candidate selection would be without the sent effort level, so a located effort-level path, or one ending in an array index, counts here too. So does an error from an `openai-chat` provider whose `error.param` names `parallel_tool_calls` without refusing the field, unless routectl answered it by undoing an operator's `payload_extras` value. Never counted for the same rejection as `rc_parser_unlocalized_total`. Deduped once per request per target |
| `rc_field_chain_steps_committed_total` | Chained field-repair steps settled as PROVEN: the repaired retry succeeded, or was refused for a different field the sent body carried. One per step, on walks that can settle (a non-settling token count, and a repair on a server on this machine, are not counted). Not `rc_field_verdicts_learned_total`: a proven step whose repair teaches nothing (a refused value repaired by a drop) is committed here and persists no verdict. Neither claims durability; a failed durable write shows on the doctor panel's `capability_writes` |
| `rc_field_chain_steps_dropped_total` | Chained field-repair steps still pending when their plan ended unproven: the same field refused again with no new value to send, an unrelated error, a fallback to another target, or the request ending there. The reason is on the repair WARN above, not a label here. With the committed count, sums to the steps applied on settling walks |
| `rc_field_repair_budget_exhausted_total` | Rejections a repair (field, canary, replay, beta, tool removal, or declared-edit revert) was proposed for that the request's shared repair allowance could not pay, once per rejection. A rejection no repair proposed for is not counted, empty allowance or not |
| `rc_field_repair_budget_exhausted_lanes_total` | Count of lanes the exhaustion map HAS, before the render ceiling: at most 256 named lanes plus `other`, by the same rules as the lossy map |
| `rc_field_repair_budget_exhausted_lanes_omitted` | Lane rows the render ceiling dropped; non-zero says the map field is a SUBSET |
| `rc_field_repair_budget_exhausted_by_lane` | The exhaustion map rows that fit, one `{ lane, exhausted }` per lane in lane-key order then `other`, each its share of `rc_field_repair_budget_exhausted_total`. Capped at the same 32-row code constant |
| `rc_field_repairs_per_request` | Finished requests by repairs drawn: a six-entry array whose index `n` counts the requests that spent exactly `n` repairs, zero through the per-request allowance of five. Recorded once per request on complete, stream and token-count walks, whatever the outcome |
| `rc_acting_field_verdicts_total` | Count of learned rows currently steering dispatch (field-scoped, not cleared) |
| `rc_acting_field_verdicts` | One entry per acting row: `state_key`, `feature_key`, `phase`, `source` |
| `rc_field_verdict_rows_total` | Count of resident field verdicts the surface HAS, before the render ceiling. Rows are produced for every resident verdict, ACTING OR NOT: an operator debugging why pre-flight is not firing needs the row whose `blocked_reason` explains it |
| `rc_field_verdict_rows_omitted` | Rows the render ceiling dropped. Zero in the ordinary case; non-zero says the rows field is a SUBSET, so a truncated line is self-describing rather than silently partial |
| `rc_field_verdict_rows` | The rows that fit -- the per-verdict floor, detailed below. Capped at a fixed code constant (32), because the count grows with what a deployment has learned while this line is re-emitted on every change |
| `rc_acting_field_verdicts_omitted` | Same ceiling, same reading, for the acting list |
| `rc_usage_writer_degraded` | PROCESS-GLOBAL: whether the usage writer can persist rows at all. Emitted ONCE on the line -- the writer is one actor for the whole process. A LATCHING reading derived from the monotonic write-error count: it over-reports a resolved problem rather than under-reporting a live one, and the recovery signal is the write-error count no longer climbing |
| `rc_probe_activations_total` | Lifetime probe lanes activated. A lane activates only to re-check an acting negative on a field a free token count validates, on an admitted real request carrying that field; never at startup, install, config parse, or reload |
| `rc_probe_queued` / `rc_probe_in_flight` / `rc_probe_backing_off` | The bounded scheduler's own queue state, read from the scheduler rather than re-derived -- so these are the numbers it enforces its bounds against |
| `rc_probe_last_settlement` | The most recently settled free-probe outcome (`resolved` / `retryable` / `deferred` / `spent_free_step` / `timed_out` / `abandoned`), or `none` before any has settled. AGGREGATE, not per-lane: on a multi-lane deployment this names whichever lane settled last, so it is an existence-and-kind signal rather than an attribution -- the per-kind lifetime counters carry the distribution. A per-lane history would be a store with its own bound, eviction rule, and reload carry |
| `rc_probe_next_retry_ms` | Milliseconds until the EARLIEST backing-off job may be leased again, or `-1` when nothing is backing off. A negative sentinel rather than an absent field because ZERO is a real answer here (a backoff that already elapsed, leasable next tick). Derived from the deadlines jobs already carry -- no new state, no timer -- and bounded by the same ceiling the backoff itself is |
| `rc_probe_oldest_due_ms` | Milliseconds the longest-waiting LEASABLE probe job has been due, or `-1` when none is. Growth with `rc_probe_in_flight` at the concurrency bound means the worker is not keeping up; growth with nothing in flight means it is not ticking. The same negative sentinel as `rc_probe_next_retry_ms`, for the same reason: zero is a real answer (a job due this instant). Clock-derived like that field, so it is excluded from the change gate's content comparison |
| `rc_probe_clear_persistence_failures_total` | LIFETIME re-checks the upstream ACCEPTED whose `cleared` row could not be made durable -- the writer refused it (a full or closed channel), the write failed, a boundary or purge superseded it, or no answer came within the acknowledgement timeout. Each left its negative acting and its job retryable, so a rising count with a flat `rc_field_verdicts_learned_total` is a lane routectl has proven accepts a field and is still stripping it |

The two alarm halves are reported TOGETHER deliberately: one is exposure
that might yet be disproved, the other is exposure that was, and either
number read alone reads as the other.

#### Per-verdict rows (`rc_field_verdict_rows`)

One entry per resident field verdict. Every value is a closed-set token, a
count, a boolean, or a sanitized identifier.

| Field | Meaning |
|---|---|
| `state_key` | Sanitized learned lane (`provider_entry#upstream`) the verdict applies to -- the form `routectl capability purge` takes |
| `capability_key` | The normalized `field:`-namespaced capability key, read off the resident row |
| `transform_class` | `envelope` / `prefix_impacting`, or `unknown` for a resident verdict whose path THIS build's closed table does not carry (what a verdict persisted by a build with a wider table looks like) |
| `prefix_impacting` | Whether this class's transform costs a prefix the upstream has cached. `false` for an unknown class -- it claims no prefix cost it cannot substantiate |
| `source` | `live` / `probe` |
| `phase` | `f1` / `f2` / `f3` |
| `confirmations` | Acknowledged confirmation cycles backing the verdict |
| `required_quorum` | Cycles this verdict's CLASS requires before a pre-flight rewrite may run, or `unknown` with no class. Reported beside the actual count deliberately: the required value is a per-class code constant, so a bare count of one is either sufficient or half-sufficient depending on a fact the row would otherwise not carry |
| `blocked_reason` | `capability_disabled` / `unsupported_lane` / `masked_by_override` / `capability_writer_unhealthy` / `canary_suspended` / `not_eligible` / `below_quorum` / `no_target_opt_in`, or `none` when nothing is blocking. Reported in the planner's own precedence, so the token names the FIRST gate that holds: the two CONFIG-LEVEL gates come first because they refuse the LANE rather than the verdict -- a verdict on a refused lane is real but can never fire, so no per-key reason about it would be actionable -- and the operator mask follows, since it is about a specific capability on a lane the stage would otherwise act on. These are STATUS-SURFACE tokens with their own table, deliberately not read from the planner's internal constants: those are a debug vocabulary its own module may retune, and a rename there would silently change what every operator dashboard and alert matches on. What keeps the two from meaning different things is that each value is produced by consulting the planner's own predicates (the kill switch, the lane predicates, the override registry, eligibility, the class quorum, the admission answer) rather than by paraphrasing its conditions. Four need reading carefully: **`capability_disabled`** is the global kill switch (`[capability] enabled = false`), so it reports for EVERY verdict at once and its remedy is flipping one setting rather than anything per-target. **`unsupported_lane`** means the target's lane is not one this stage acts on at all -- a provider kind outside the admitted set (`anthropic-api`, `bedrock`, `openai-compat`, `openai-responses`), or no attributable base URL (a forwarded credential, read off the provider entry; a local hop; or no classifiable egress base URL, as on a Mantle sub-lane whose region names no endpoint) -- so the verdict is real and permanently inert. It also covers a verdict whose row the lane's row view omits, the view pre-flight reads: a Mantle sub-lane carries only its own allowlist, a direct `openai-compat` lane no effort level, and a direct `openai-responses` lane only effort levels, so such a verdict reports `unsupported_lane` while one inside the view reports a later token. **`masked_by_override`** is the only reason whose remedy is a CONFIG edit rather than more evidence -- an operator `[capability.overrides]` cell forces the capability supported, so no learned verdict acts on it however well confirmed, and reading `not_eligible` there would send someone hunting confirmations that could never help. **`not_eligible`** additionally covers a verdict whose transform class THIS build's closed table does not carry (a ledger row from a wider build): it is unactionable rather than short of evidence, and the absent `transform_class` beside it is what says which case it is. **`capability_writer_unhealthy`** means durable capability-event persistence cannot currently be guaranteed, so learned pre-flight is suspended for EVERY verdict at once -- and it is NOT a verdict gate: every escape hatch a pre-flight rewrite depends on (the durable clear a disproving canary performs, an operator purge, a later confirmation) is itself a capability-event write, so while those cannot be guaranteed a wrong verdict could not be taken back out of service durably. Reported ahead of every evidence gate for exactly that reason -- an operator reading `not_eligible` or `below_quorum` here would go hunting confirmations when what is needed is a healthy writer -- and BEHIND the operator mask, because a masked row's fate does not change when the writer recovers. Held while ANY monotonic capability-persistence failure counter is nonzero (a store fault, a full-channel refusal, or a closed-channel refusal), compared against ZERO rather than a value sampled when the gate was wired -- the boot warm commits its replay-boundary tombstone before that point, so a baseline would have forgiven a tombstone that never landed and reported durable until a second failure arrived. Ordinary usage-record drops are deliberately excluded. Because the counters are monotonic this is STICKY for the process: recovery is a restart, which a warm rebuild makes cheap. Reactive forward-and-repair is unaffected, so a lane reporting this is still fully served: it forwards and repairs on rejection rather than rewriting ahead of one. `canary_suspended` is the one reason this surface distinguishes that the planner does not: the planner folds it into not-eligible because its decision is the same either way, but a suspension is a verdict a canary proved WRONG whose durable clear may be failing |
| `canary` | `counting` / `due` / `in_flight` |
| `canary_remaining_requests` | Eligible non-streaming completion requests before the next canary is due. A REQUEST count, never a timestamp: the cadence is driven by traffic, so any instant derived from it is a projection an operator would read as a schedule |
| `canary_last_outcome` | `confirmed` / `regressed` / `inconclusive`, or `none` when none has settled for this incarnation. The `none` case is distinct from `inconclusive` on purpose -- a re-verification that never ran must not read as one that ran and proved nothing |
| `requests_in_flight` | Requests currently applying this verdict's repair |
| `unconfirmed_requests` | Requests modified since this verdict's last confirmation -- the exposure a later disproof would charge to the lifetime alarm |

The line never touches a panel's response body -- it is log-only
provenance for an operator watching INFO, not a wire contract. Like the
counters it accompanies, `rc_acting_field_verdicts_total` reads zero on
a build with no grounded rejection parsers; a nonzero count is itself
the signal that a field verdict is live.

## What's never logged

- Resolved secret values (env contents, file contents, OAuth tokens,
  bearer keys, AWS access/secret keys).
- The supplied `x-api-key` / `Authorization: Bearer` value on a
  rejected listener auth (we log only header presence).
- Full upstream request/response bodies, at the default level. Bodies are
  only excerpted on 4xx/5xx upstream paths, intentionally: 256 characters
  in the `body_excerpt` of the upstream WARN (`upstream auth failed`,
  `upstream error`), and 512 in the `body_excerpt` inside an error that a
  fallback line renders as `error=`. Full body
  inspection is available at trace level -- see the Triage recipes
  section above.
- Anything the problem list holds. It adds no line at any level. For each
  kind of problem or known limit seen since the start, the daemon keeps a
  count, times and an outline of the last request it could outline: the
  settings, tools and message shapes, in fixed words and size ranges, and
  the names of top-level settings. For a change the wire check cannot
  explain it also keeps up to eight places. No prompt, reply, value, tool
  name or error text is kept. Two things can be as a client or a provider
  wrote them: the name of a top-level setting, and the name of a member in
  such a place, when it is a short plain name and not below a member whose
  keys a client or a tool chooses (those show as `*`). Read both before you
  post them. It lives in memory only, for at most 64 kinds, across a config
  reload and until the daemon stops, and is served on `/status/problems`
  (see
  [CONFIGURATION.md](CONFIGURATION.md#problems-and-known-limits-on-statusproblems)).
  To make the outline, routectl holds the client's body until the request
  has ended, bodies over 2 MiB excepted; it is then outlined if the request
  is to be listed, and dropped either way. The outline waits until the
  client has the whole answer, after the end of a stream for at most 30
  seconds.
- The inbound per-conversation session key, which is client-supplied and
  may be user-identifying. When the harness sends none, the session key is
  the one routectl derives from the conversation's opening (see
  [CONFIGURATION.md](CONFIGURATION.md#conversation-id-sent-upstream)); it
  appears wherever a session key appears and is never logged either, and
  neither is the opening text it comes from. The header-vs-body conflict warning carries
  only the boolean fact of a mismatch, and `cache_prefix_rewritten_in_epoch`
  carries a hash rather than the value.
  ACKNOWLEDGED EXCEPTION: the inbound session headers themselves
  (`x-session-id`, `session_id`, `session-id`, `agent-session-id`,
  `x-task-id`) do appear verbatim in the direction-1 ingress header
  trace, which is double-opt-in (`ROUTECTL_TRACE_HEADERS` plus trace
  level) and deliberately shows session headers so captured fixtures
  reproduce a real client's request. That set is the `OPENAI_SESSION_HEADERS`
  allowlist in `ingress::session_key`, which is authoritative -- the list
  here is a reader's convenience and follows it.
  BODY SIDE IS NOT PART OF THIS EXCEPTION: the whole `metadata` object
  (Anthropic ingress) and the whole `client_metadata` object (OpenAI
  Responses egress) collapse to the opaque `{"redacted": true}` marker
  under `ROUTECTL_LOG_REDACT_PROMPTS=1` -- not just the named
  `metadata.session_id` / `metadata.user_id` leaves, since either
  object is a caller-supplied free-form key/value bag and an unlisted
  key (e.g. `metadata.user_email`) cannot be enumerated by name. The
  top-level `prompt_cache_key` and canonical `user` fields (never
  nested under `metadata`) still collapse individually to the
  `<redacted len=N>` marker, same as any other prompt-bearing leaf.
  With the knob off, all of the above ride verbatim in the trace body
  (the fixture-capture posture), same as every other unredacted leaf.

## Trace-level surfaces

Operator grep cheat sheet:

| Surface | Direction | Filter |
|---|---|---|
| `"ingress request body"`           | 1 client -> routectl     | `ingress=<openai\|anthropic\|openai-responses>` |
| `"outgoing request body"`          | 2 routectl -> upstream   | `provider_kind=<kind>` |
| `"upstream success body"`          | 3 upstream -> routectl   | `provider_kind=<kind>` |
| `"egress response body"`           | 4 routectl -> client     | `ingress=<openai\|anthropic\|openai-responses>` |
| `"structural summary"`             | 1 + 2 (request-side only) | `direction=ingress\|outgoing` |
| `"stream summary"` `direction=upstream` | provider-side stream end | `chunks=`, `finish_reason=` |
| `"stream summary"` `direction=egress`   | ingress-side stream end  | `chunks=`, `finish_reason=` |

The `"upstream success body"` line is written before routectl normalizes
the response, but it is not a byte copy of the wire. Credential-named keys
and reasoning artifacts are always redacted, prompt fields are redacted
under `ROUTECTL_LOG_REDACT_PROMPTS=1`, the upstream-text scrub replaces what
it recognizes with `[redacted]` (see "Redaction"), and the body is cut at
the trace body cap. The `upstream response headers` line redacts
secret-bearing headers and applies the same scrub (see the header policy
below).

The `"structural summary"` line fires on every REQUEST-side body
(directions 1 and 2 only -- response bodies are not summarized). It
carries a fixed set of prompt-content-free fields for grepping
wire-shape invariants (`model=`,
`max_tokens=`, `thinking_shape=`, `output_config_effort=`,
`tool_choice_shape=`, `cache_control_count=`, `messages_len=`,
`tools_len=`, `anthropic_beta=`, `provider_extras_keys=`, `stream=`)
without fighting the 16 KB body cap that truncates fields appearing
after a large messages array.

### Header trace redaction policy

When `ROUTECTL_TRACE_HEADERS=1` is set, the four `trace_*_headers`
emitters apply DIFFERENT redaction per direction by design:

| Direction | Headers emitted | Redaction |
|-----------|-----------------|-----------|
| 1 -- ingress request (client -> routectl) | Redacted | `authorization` Bearer values are replaced with `Bearer [REDACTED]` (scheme kept); `x-api-key`, non-Bearer `authorization`, and `proxy-authorization` collapse to `[REDACTED]` so a live client session token never lands in log archives |
| 2 -- outgoing request (routectl -> upstream) | Redacted | `authorization` Bearer values are replaced with `Bearer [REDACTED]` (scheme kept); `x-api-key`, non-Bearer `authorization`, and `proxy-authorization` collapse to `[REDACTED]` so live tokens never land in log archives |
| 3 -- upstream response (upstream -> routectl) | Redacted | `set-cookie` session credentials, an `authorization` echo, and the `x-amz-security-token` STS credential collapse to `[REDACTED]` (or `Bearer [REDACTED]`); rate-limit metadata, `x-amz-date`, and other non-secret headers round-trip verbatim |
| 4 -- egress response (routectl -> client) | RAW, no redaction | None -- egress headers carry no secrets |

This is intentional. Directions 1, 2, and 3 are the only directions
that carry auth or session material (a client session token inbound,
Bearer JWTs / api keys outbound, and an occasional session-cookie /
STS echo on the upstream response). Direction 4 is raw so
fixture-capture and triage workflows see the exact wire values
without workarounds; the fixture-capture rig parses the same TRACE
lines these emitters produce, so a direction-1 fixture's
`ingress_request.headers.json` carries the redacted value too --
consistent with the already-redacted `outgoing_request.headers.json`
and `upstream_response.headers.json` on directions 2 and 3.

**Treat TRACE logs as sensitive.** Even with direction-1, -2, and -3
redaction, direction 4 emits header values verbatim. Beta flags that
double as capability indicators still appear in the trace log on
every direction. Restrict log-archive
access accordingly and avoid leaving `ROUTECTL_TRACE_HEADERS=1` on in
long-running production processes.

## Anthropic SSE forward-compat observability

routectl's Anthropic-API egress sink-drains unknown SSE block / delta
/ event types and (when in budget) preserves their wire bytes through
the canonical pipeline for the matching Anthropic ingress to re-emit
verbatim. The capture is bounded per block at 256 KB total bytes
and 10000 deltas; once either cap trips, the block degrades to
sink-drain for the rest of its life and the canonical stream keeps
flowing. The log sites below give operators visibility into
what's being passed through, dropped, or capped. A typed delta that
arrives inside an `Unknown` block is captured opaquely (it surfaces
through `record_delta`'s "captured opaque delta" DEBUG line, like any
other opaque delta) rather than sink-drained, so it has no separate
log site.

| Site | Level | Fields |
|---|---|---|
| Unknown block opened (`sse_unknown::open_unknown_block`) | DEBUG | `provider`, `upstream_index`, `block_type`, `mode="v2_capture"` |
| Index mismatch (`sse_unknown::index_matches`) | WARN | `provider`, `expected_index`, `got_index`, `event_kind`, `open_block_type` |
| Per-stream cap exceeded (`sse_unknown`) | WARN | `provider`, `opaque_bytes_total`, `opaque_events_total`, `canonical_chunk_emitted` |
| Per-delta capture (`sse_opaque::record_delta`) | DEBUG | `provider`, `upstream_index`, `delta_bytes` |
| Block stop summary (`sse_opaque::record_stop`) | DEBUG | `provider`, `upstream_index`, `block_type`, `captured_bytes`, `delta_count`, `start_emitted` |
| Re-serialize failure (`sse_opaque::record_start`, `sse_opaque::record_delta`): `anthropic SSE: failed to re-serialize opaque block start; skipping event`, `anthropic SSE: failed to re-serialize opaque delta; skipping event` | WARN | `provider`, `upstream_index`, `error` |
| Carried event over the caps (`sse_carriage`): `anthropic SSE: carried event over the opaque-capture caps; ending the stream`. The stream then ends with an error | WARN | `provider`, `event_kind`, `event_bytes`, `carried_bytes_total`, `carried_events_total` |
| Cap exceeded / degrade (`sse_opaque::degrade`) | WARN | `provider`, `upstream_index`, `block_type`, `reason`, `captured_bytes`, `delta_count` |

Opening an unknown block is the forward-compat capture working as designed
(`server_tool_use` and friends arrive on ordinary traffic), so it is DEBUG, and
so is the per-block stop summary that records each captured block.

Example lines (formatted for readability; real output is one event
per line and inherits the `request_id` span field):

```
WARN routectl_providers::anthropic_api::sse_unknown
  provider=anthropic-prod opaque_bytes_total=4194816 opaque_events_total=913
  canonical_chunk_emitted=true
  "anthropic SSE: per-stream opaque-capture cap exceeded; degrading stream to sink-drain"

WARN routectl_providers::anthropic_api::sse_unknown
  provider=anthropic-prod expected_index=0 got_index=1
  event_kind=delta open_block_type=text
  "anthropic SSE: content-block index mismatch; dropping misattributed event"

DEBUG routectl_providers::anthropic_api::sse_opaque
  provider=anthropic-prod upstream_index=1 delta_bytes=312
  "anthropic SSE: captured opaque delta"

DEBUG routectl_providers::anthropic_api::sse_opaque
  provider=anthropic-prod upstream_index=1 block_type=web_search_tool_result
  captured_bytes=2048 delta_count=4
  "anthropic SSE: opaque block closed"

WARN routectl_providers::anthropic_api::sse_opaque
  provider=anthropic-prod upstream_index=1 block_type=web_search_tool_result
  reason=byte_overflow captured_bytes=261888 delta_count=287
  "anthropic SSE: opaque-capture cap exceeded; degrading block to sink-drain"
```

`reason` on the degrade WARN is one of `byte_overflow` or
`delta_overflow` -- filter on this field, not on the message
string.

DEBUG-level logs are off by default; enable with
`ROUTECTL_LOG=routectl=debug` to see per-delta opaque-capture
detail and the per-block stop summary. At the default level only the WARN
rows above are written.

## Auth-failure log shapes

No secret values, ever:

| Surface | Log line |
|---|---|
| Listener auth (wrong `x-api-key` / `Bearer`) | `WARN routectl_cli::server::auth has_x_api_key=<bool> has_bearer=<bool> route=<path> "listener auth rejected"` |
| Bad secret ref (`env://NONEXISTENT`) | `WARN routectl_auth::memory_store scheme=env:// var=<NAME> reason="not set" "secret resolution failed"` -- `var` is the name when it is an environment variable name (ASCII letters, digits and `_`, not starting with a digit), else the fixed text `<a value that is not an environment variable name>` |
| Bad secret ref (file perm too open) | `WARN routectl_auth::memory_store scheme=file:// path=<P> mode=<oct> reason="group/other readable; chmod 600 or 400" "secret resolution failed"` |
| Bedrock SigV4 / cred chain failed (Profile) | `WARN routectl_providers::bedrock::auth auth_kind=Profile profile=<name> region=<r> error=... "bedrock credential resolution failed"` -- `credential = "aws://profile/<name>"`; the `auth_kind` log field names the AWS credential source |
| Bedrock SigV4 / cred chain failed (DefaultChain) | `WARN routectl_providers::bedrock::auth auth_kind=DefaultChain region=<r> error=... "bedrock credential resolution failed"` -- `credential = "aws://chain"` |
| Bedrock upstream 401 | `WARN routectl_providers::bedrock provider=<id> status=401 body_excerpt=... "bedrock upstream auth rejected"` |
| Bedrock SigV4 sign failure | `ERROR routectl_providers::bedrock::signing failure_kind=<kind> ... "bedrock auth failed"` -- where `<kind>` is one of `bearer_header_invalid`, `creds_unavailable`, `body_unbuffered`, `signing_params_build`, `non_ascii_header`, `signable_request_build`, `sigv4_sign`, `signed_header_name_invalid`, `signed_header_value_invalid`, `unexpected_query_params` |
| Bedrock 403 (IAM denied) | `WARN routectl_providers::bedrock provider=<id> status=403 action=<bedrock-runtime:InvokeModel...> principal_present=<bool> "bedrock IAM access denied"` -- `action` extracted from the AWS error body so you immediately see WHICH IAM action your role lacks; shown only in the IAM `service:Action` form (a service of lower-case letters, digits and `-`, up to 40 characters, then `*` or an action name starting with an upper-case letter, up to 128 characters, optionally ending in `*`) and only when the upstream scrub leaves it unchanged, otherwise `None` |
| Bedrock in-stream auth event | `WARN routectl_providers::bedrock::eventstream provider=<id> event_type=accessDeniedException\|unauthorizedException\|authentication_error\|permission_error message=... "bedrock in-stream auth/permission exception"` |
| Anthropic upstream 401/403 | `WARN routectl_providers::upstream_log provider=<id> status=<401\|403> auth_kind=<ApiKey\|OauthBearer> context=anthropic body_excerpt=... "upstream auth failed"` -- the `auth_kind` log field is `ApiKey` for `auth = "x-api-key"` and `OauthBearer` for `auth = "bearer"` |
| OpenAI-compat upstream 401/403 | `WARN routectl_providers::upstream_log provider=<id> status=<401\|403> context=openai-compat body_excerpt=... "upstream auth failed"` |

Both rows share the message string `"upstream auth failed"` and the target `routectl_providers::upstream_log` (the openai-responses and gemini egresses log through it too; Gemini is under development, not ready to use); the `context` field distinguishes the call site.

## Rejected authority claims (anti-DNS-rebinding)

Three surfaces validate the authority a request CLAIMS before serving it: the
read-only `/status*` subtree, the `/v1/*` routes when no listener token is
configured (`[server.auth].tokens` unset), and the mutating control route
(`POST /control/capability/purge`). `/status*` and the control route refuse
with a fixed 403 `forbidden_host` envelope; `/v1/*` refuses with a 403 in the
route's API format, error type `permission_error`. All three report the
refusal the same way, so a rejection can be correlated across them without
learning two vocabularies.

| Surface | Level | Target | Message |
|---|---|---|---|
| `/status*` and token-less `/v1/*` | WARN (SAMPLED) | `routectl::status::gate` | `rejected a request with a disallowed authority claim` |
| control route | WARN | `routectl_cli::handlers::control` | `capability purge refused a request with a disallowed authority claim` |

| Field | Type | Meaning |
|---|---|---|
| `surface` | string | Which guard refused, from a CLOSED set: `status` (`/status*` or the dashboard at `/`) or `ingress` (a `/v1/*` route with no listener token). Present on the `routectl::status::gate` line only. |
| `claim_site` | string | Which claim failed, from a CLOSED set: `host_header` (a `Host` header value was disallowed, or was not valid UTF-8 and so could not be evaluated) or `uri_authority` (the request URI's authority -- an absolute-form request target, or HTTP/2's `:authority` -- was disallowed). |
| `host_403_total` | integer | Running process-wide total of authority rejections on both `routectl::status::gate` surfaces together. Present on that line only, and it is what the sampling is keyed on. |

```
WARN routectl::status::gate host_403_total=1 surface="ingress" claim_site="host_header"
  "rejected a request with a disallowed authority claim"
```

**The claimed value is never logged.** It is attacker-controlled, and the SITE
is the only part an operator needs in order to know where to look. Requests
carrying no authority at all (origin-form HTTP/1) make no claim and are not
refused, so they produce no line.

**The `routectl::status::gate` line is SAMPLED** (first, then every Nth) off
`host_403_total`, so a rejection burst does not emit one line per request --
the count is the complete record, the lines are a readable sample. Do not read
the line count as an event count. The control-route line is not sampled: an
operator-initiated control call is not a traffic source.

With no listener token, `serve` also logs one INFO line at start, target
`routectl_cli::server::serve`:
`listener auth off; /v1 serves only requests naming localhost, 127.0.0.1 or [::1]`.
With tokens configured it logs `listener auth enabled (x-api-key or Authorization: Bearer required)` instead.

## Usage accounting log shapes

The `routectl-usage` writer subsystem emits the following lines.
All have `target: "routectl_usage::writer"`, `"routectl_usage::handle"`,
`"routectl_usage::db"` or `"routectl_usage::migrate"` (the database open and
its schema upgrade, which run on the opener's thread)
and inherit no `request_id` span (the writer runs on a dedicated OS thread).

| Level | Module target | Key fields | Message |
|---|---|---|---|
| ERROR | `routectl_usage::writer` | `error=...` | `"usage writer degraded -- dropping rows it cannot persist"` (healthy->degraded edge; fired once on transition) |
| ERROR | `routectl_usage::writer` | `write_errors=<N>` | `"usage writer still degraded"` (rate-limited: every 1024 errors after the first) |
| INFO  | `routectl_usage::writer` | (none) | `"usage writer recovered -- persisting rows again"` (degraded->healthy recovery edge) |
| ERROR | `routectl_usage::writer` | `error=...` | `"usage db open failed -- running degraded (records will be dropped)"` (once per start; a refused or failed schema upgrade ends here, and `error` names the cause and the remedy) |
| INFO  | `routectl_usage::db` | `wait_secs=<N>` | `"another process has the usage db open; waiting for it before upgrading"` (once per start, only when a schema upgrade has to wait) |
| INFO  | `routectl_usage::db` | `path=<copy> from_version=<N> to_version=<N>` | `"copied usage db aside before upgrading it"` (once per schema upgrade of an existing database, before any step runs; a failed copy refuses the upgrade and surfaces as the open-failed line above) |
| INFO  | `routectl_usage::migrate` | `from_version=<N> to_version=<N> steps=<N>` | `"applied usage schema migrations"` (once per open that upgraded the schema, after the last step; a new database logs `from_version=0`; a database already in the current format logs nothing) |
| WARN  | `routectl_usage::migrate` | `from_version=<N> reached_version=<N> error=...` | `"usage schema migration stopped before the current format"` (a format step failed after earlier steps of the same run committed; the file stays at `reached_version`, the open fails as the open-failed line above, and the next open resumes from there) |
| WARN  | `routectl_usage::db` | `path=... error=...` | `"could not remove an old usage db copy"` / `"could not list old usage db copies"` (removing older or unfinished copies failed; this does not stop the upgrade) |
| WARN  | `routectl_usage::handle` | `dropped_total=<N>` | `"usage channel full -- dropping record (capture lags writer)"` (rate-limited: first drop + every 1024 thereafter) |
| WARN  | `routectl_usage::handle` | `dropped_total=<N>` | `"usage writer channel closed -- dropping record (writer stopped)"` (rate-limited: first drop + every 1024 thereafter) |
| INFO  | `routectl_usage::writer` | `deleted=<N> retention_days=<N>` | `"usage retention prune complete"` / `"capability ledger retention prune complete"` / `"ledger gap retention prune complete"` (startup prune of the `requests`, `capability_events` and `ledger_gaps` tables; none is written when retention is 0) |
| INFO / WARN | `routectl_usage::writer` | `deadline_ms=<N> flushed=<N>`, plus `abandoned=<N>` on the counted WARN | `"usage writer drain deadline exceeded -- senders still open, queue empty"` (INFO: a producer handle was still alive, nothing was queued and the writer held no unwritten message, so no row was lost) / `"usage writer drain deadline exceeded -- queued rows abandoned"` (WARN: a producer handle was still alive; `abandoned` counts the writer messages left unwritten, queued or in the writer's hands, and a batch or an account-readings message counts once) / `"usage writer drain deadline exceeded -- queued rows abandoned, count unknown"` (WARN: no producer was attached to read the queue depth, for example the writer was stuck on the database after every handle closed) |
| WARN  | `routectl_usage::writer` | `error=...` | `"usage retention prune failed -- continuing"` / `"capability ledger retention prune failed -- continuing"` / `"ledger gap retention prune failed -- continuing"` (bumps the prune-error counter) |
| INFO  | `routectl_usage::writer` | `cleared=<N>` | `"speculative measurements cleared"` (once per database, when the background clear of the old `would_trim_*` values has finished; `cleared` counts the rows changed by this process only; see [Removed trim measurements](CONFIGURATION.md#removed-trim-measurements)) |
| WARN  | `routectl_usage::writer` | `error=...` | `"speculative measurement clear stopped -- continuing at the next start"` (at most once per process: the failed step changed nothing and earlier steps stay done) |
| DEBUG | `routectl_usage::writer` | `error=...` | `"usage log checkpoint after a clear step failed"` (what the step saved stays saved; the space its log took can stay in use until a later checkpoint) |

### `request finished` (INFO)

Every client request routectl records a usage row for (inference and
`/v1/messages/count_tokens`) writes exactly one INFO line, `request
finished`, target `routectl_cli::handlers::request_finished_log`. It is
rendered from the finished row just before the row is handed to the usage
writer, so it is written even when the writer's queue refuses the row, and
on every exit: success, upstream error, a request that was not sent to a
provider (`gate_blocked`), an observed client hangup (`client_disconnect`) and
a dropped handler (`cancelled`). Every key below is always present, in this
order; a column the row leaves unset renders as `-`.

| Field | Meaning |
|---|---|
| `request_id` | The request correlation id (also the row's id), quoted. |
| `operation` | `inference` or `count_tokens`. |
| `outcome` | `ok`, `upstream_error`, `client_disconnect`, `cancelled` or `gate_blocked`. A request that ran past a deadline is `upstream_error`. `gate_blocked` means that the request failed and was not sent to a provider: a rate limit, an open circuit or an unusable login held it back, a login could not be renewed before the request was sent, or every model tried refused it before sending, for instance because its format cannot carry a tool or an image of the request. `routectl usage`, the dashboard and the `/status` answers count such a request as not sent (`not_sent_total`), never as an error. |
| `http_status` | The transport status the client received. |
| `harness` | `claude_code`, `codex_cli` or `other` (the user-agent itself is never logged). |
| `probe` | `true` for routectl's own probe traffic. |
| `alias`, `model`, `upstream`, `provider`, `seat` | The served target's routing names, quoted; an unset one is a bare `-`. |
| `attempt_count`, `fallback_count` | Calls to a provider that were sent or tried, retries included, and fallbacks past the first target. A failed connection and a timeout count as a call; a model that refused the request before sending, or whose credential could not be read, does not. |
| `latency_ms`, `ttfb_ms` | Total time, and time to the first byte. |
| `input_tokens`, `output_tokens`, `cache_read` | Token columns as the row stores them (`input_tokens` is cache-exclusive). |
| `wire_losses`, `translation_drops`, `local_refusals`, `field_repairs`, `missing_terminals` | The request's five per-request counts. The kinds `translation_drops` counts are on the usage row, not on this line: see `translation_kinds` below. |

Content-free: never a body, prompt, error detail, credential, session id or
user-agent. The request id is the only header value the line carries: a
client's `x-request-id` is used only when it is 1-128 ASCII letters, digits or
`-_.:`, and otherwise replaced by a generated id. `harness` is a closed token
classified from the user-agent; no raw header or other header value appears.
The routing names can carry the client's requested model id
(a pre-dispatch failure names the requested alias; a forwarded-credential or
default-alias route sends the requested id upstream), and the request id can be
client-chosen, so all six strings are escaped and capped at 256 characters like
every other client-influenced field, and written as double-quoted values with
`"` and `\` backslash-escaped. A model id spelled `x outcome=ok` therefore
stays inside its own quotes and cannot add a key: a reader that splits on the
spaces outside quotes always sees the fixed key set above. The closed tokens
(`operation`, `outcome`, `harness`), `probe` and every count stay bare.

```
INFO routectl_cli::handlers::request_finished_log: request finished request_id="probe-1" operation=inference outcome=ok
  http_status=200 harness=claude_code probe=false alias="sonnet" model="sonnet"
  upstream="claude-sonnet-4-5" provider="anthropic" seat="main" attempt_count=1
  fallback_count=0 latency_ms=2140 ttfb_ms=610 input_tokens=12 output_tokens=380
  cache_read=48210 wire_losses=0 translation_drops=0 local_refusals=0
  field_repairs=0 missing_terminals=0
```

The line names `request_id` as its own field because it is not always written
inside the request span (a complete body's row is finalized after the handler
has returned the response). Because the value is quoted here, `grep
request_id=probe-1` matches the span-carried lines but not this one; `grep
probe-1` matches both. The request span, not its close line, carries
`request_id` onto the WARNs emitted inside the request. It does so at the
default level; a filter that leaves out INFO, such as `ROUTECTL_LOG=warn`,
turns the span off.

A request that ends before its usage row exists has no `request finished`
line; see [`request refused`](#request-refused-info).

A request row the writer channel refuses is counted by cause and never
silently lost. A FULL channel (the writer is alive but behind) counts
`dropped_full`; a CLOSED channel (the writer is stopping or never started)
counts `dropped_closed`. After each message it handles, and once more as it
stops, the writer compares `dropped_full` with the total it has already
recorded and appends one `ledger_gaps` row (`cause = queue_full`,
`dropped` = the difference) when they differ, so a time window that lost
rows to a full queue stays marked incomplete across a restart. Closed-channel
drops are not written to `ledger_gaps`: there is no writer left to write
them, so they are visible only on the live `dropped_closed` counter of the
process that dropped them, and are lost if that process then exits.

A request row whose insert fails (a lock held past the 5-second busy
timeout, for example) is dropped and never retried. The writer counts such
rows by when their requests started and, once a write lands again or as it
stops, appends one `ledger_gaps` row for each distinct start with
`cause = write_error`, `dropped` = the rows lost with that start and `ts_ms` =
the start itself, so exactly the windows that would have held a lost request
are marked. Failed capability, account reading and address writes add no gap
row. A gap insert that fails counts as a write error and is retried later with
the full count. A count still pending when the process exits is lost.

`/status/usage` and `/status/doctor` read these together. Both carry an
`observation` block for a window (the requested one on `/status/usage`,
today on `/status/doctor`) with the window's `ledger_gaps` rows and a
`complete` flag, and the doctor panel carries the three live counters as
`ledger_health {dropped_full, dropped_closed, write_errors}`. `complete` is
false when a gap row falls inside the window, or when the live
`dropped_closed` or `write_errors` counter is nonzero: neither counter says
when a row was lost or whether a gap row already covers it, so either one
marks every window incomplete until the process restarts. `dropped_full`
alone does not, because its gap row already marks the window it landed in.
The residual: closed-channel drops, and failed inserts a process had not
recorded before it exited, are not recorded anywhere, so a window they
touched can read `complete` while missing rows.

A request that ends without an answer the client received writes one of two
non-upstream outcomes. `client_disconnect` means routectl saw the client
leave: a stream whose client channel closed or whose send failed (before the
first content, mid-stream or during the end-of-stream frames), or a complete
body dropped before it was handed to the client. `cancelled` means the
request's handler was dropped before any of those exits ran, so nothing
observed why: a server shutdown or a task abort mid-dispatch, and also, under
axum, a client that hangs up before the response is built, since that drops
the handler the same way. Some client cancels therefore land as
`cancelled`; read the two together for "the client never got an answer".
A `cancelled` row still names the last target the request reached (alias,
model, upstream, provider, provider kind, seat) and carries the per-request
counts gathered before the drop, with `missing_terminals` 0. Neither outcome
counts in `errors` on `/status/usage`, `/status/query` or `routectl usage`;
each has its own total (`client_disconnect_total`, `cancelled_total`), as has
`gate_blocked` (`not_sent_total`).

The usage ledger's `http_status` column records the transport status the
client received: 200 for a delivered non-streaming body and once the SSE
head commits, while a mid-stream provider failure keeps 200 and is carried
by `outcome` / `error_class` / `stream_stage` instead (streaming rows
written before this rule was in force are NULL and are not back-migrated).
`extra.stream_stage` says where such a stream failed: `pre_content_dispatch`
(no target answered after the stream had been opened to the client),
`mid_stream` (the provider's stream broke off, or routectl could not read an
event of it) or `render` (the provider's stream was good and routectl could not
write a part of it in the client's format; rows written before this word existed
have no `stream_stage` for that case). Treat any other word as unknown.

A row whose terminal error carried a typed credential reason records it as
`extra.upstream_reason` (`credential-expired` or `credential-invalid`; no
schema column). A reasonless error leaves the key absent, and a rejection the
fallback chain recovered from is not the terminal error, so its row carries
none. Treat an unrecognized token as unknown.

A row whose session routectl derived from the conversation's opening,
because the harness sent no conversation id, holds that derived key (64
lowercase hex characters) in `session_id` and carries
`"conversation_key_source": "derived-v1"` in the same `extra` JSON (no
schema column). A row whose session came from the client has no
`conversation_key_source` key. For example, `SELECT count(*) FROM requests
WHERE json_extract(extra, '$.conversation_key_source') = 'derived-v1'`.

A row whose `translation_drops` is above 0 names what was lost in the same
`extra` JSON (no schema column), under `translation_kinds.dropped`: a sorted
list of `<lane>/<drop class>` strings, each pair once however many attempts or
fallback hops lost it, so the list is as long as the number. For example:

```json
{"translation_kinds":{"dropped":["anthropic/hosted_web_search_unrepresentable","openai-compat/non_custom_tool_unrepresentable"]}}
```

The lane is the provider format the content was lost in, which after a fallback
need not be the one that served. Both halves are fixed names from routectl's
source, never content, a tool name or a configured name. The `TRANSLATION-DROP:`
markers in the provider sources are the inventory of the provider formats'
classes (see [WIRE-DROP-AUDIT.md](WIRE-DROP-AUDIT.md)), and
[Visibility moved to DEBUG](#visibility-moved-to-debug) describes many of
them. A row that lost nothing has no `dropped` list, and neither has a
row written before routectl saved the kinds, whatever its number. To count
requests by kind: `SELECT value, count(*) FROM requests, json_each(extra,
'$.translation_kinds.dropped') GROUP BY value`.

Beside `dropped`, `translation_kinds.odd_events` lists, in the same form,
upstream events that contradicted their own stream without a loss routectl can
show. They are not in `translation_drops`, and a row without one has no such
list. The only one is `openai-responses/done_event_names_other_call`: see
[Responses stream events that fit no open item](#responses-stream-events-that-fit-no-open-item).

A request refused because every lane in its chain has a confirmed negative
for a capability it needs records `error_class = capability_unsupported`
(distinct from `not_implemented`, which means capability overrides emptied
the chain). The refusal happens before any upstream contact, so the row's
`outcome` is `gate_blocked` with `attempt_count` 0. The same `extra` JSON
carries `unsupported_capability` (the capability key) and
`unsupported_lanes` (the refusing lane keys, each log-sanitized); the client
body names only the capability, never a lane.

An Anthropic-ingress streaming row also carries its context meter opening in
the same `extra` JSON (no schema column): `opening_present` (`false`, and no
other opening key, when no opening event was enqueued for the client -- a
pre-opening HTTP error, a stream that errors or fails to render before its
first event, or a client gone before one), then
`opening_source` (`upstream_wire`, `upstream_wire_unverified`, `anchor`,
`session_ratio`, `model_ratio`, `calibrated`, `raw`), `opening_reason` (the anchor verdict,
kept when a later tier produced the count), `opening_input` (the cache-inclusive
count the client frame showed: `input_tokens` plus the write and read cache
fields, the per-TTL breakdown not added), `opening_raw` (only on a
`session_ratio` or `model_ratio` opening: the request's raw estimate the
learned ratio multiplied), `opening_ratio_permille` (only on those same rows:
the learned ratio applied, in permille), `opening_provisional`,
`opening_lane_switched`, `opening_first_event_ms` (the serving upstream's own
first event; first content is `ttfb_ms`), `opening_first_enqueue_ms` (when
the first body event was handed to the response's SSE channel -- a
server-side time, not when the client received it), `terminal_source`
(`explicit_final`, `vendor_opening`, `proxy_opening`, `interim_carry`,
`partial_final`, `unmarked` for a count whose parser stated no provenance,
`unrecognized` for a provenance this build does not name, `missing`),
`terminal_input` and `terminal_vendor_verified`. Counts, milliseconds and
flags are JSON numbers and booleans. The terminal fields are refreshed each
time the renderer accepts a new terminal report, so a stream that later
errors or loses its client keeps the last one. `terminal_vendor_verified`
comes from the endpoint the parser read the report from (the first-party API
host, or an AWS Bedrock stream), never from numbers agreeing; `false` means
not established: an explicit final report relayed by an Anthropic-compatible
endpoint (a routectl back hop included) is only what that endpoint reported.
A slow turn whose in-flight attempt had sent its first event when the 2500ms
flush grace expired opens on that event's count: the row reads
`opening_source` `upstream_wire` or `upstream_wire_unverified`,
`opening_reason` `upstream_opener`, `opening_provisional` `true`, and
`opening_input` the count the client was shown. That attempt may still fail
before content and fail over to another lane (`opening_lane_switched` stays
`false` for it; `fallback_count` shows the failover), so `opening_first_event_ms`
and `terminal_input` are the serving upstream's, and only the serving
terminal teaches the context meter's ratios. A fast-path upstream-wire
opening has `opening_provisional` `false`.
Other dialects' rows carry none of these keys. A naturally completed turn
also logs the source, reason, provisional and terminal labels on the
`context meter opening settled` DEBUG line. The vocabulary lives in
`crates/routectl-cli/src/handlers/opening_diagnostics.rs`.
`routectl usage --opening-accuracy` reads these keys back read-only
(CONFIGURATION.md, "Context meter opening accuracy"); it treats a label
outside these sets as a data defect, so adding a label means extending the
closed sets in `opening_diagnostics.rs`.

### `request refused` (INFO)

A request to routectl's own HTTP routes that ends without a usage row, and so
without a `request finished` line, writes one INFO line, target
`routectl_cli::server::request_id`, when it failed:

| Message | When | Fields |
|---|---|---|
| `request refused` | The answer had status 400 or above. | `status`, `latency_ms` |
| `request ended with no answer: the client left or routectl stopped` | The request was dropped before there was an answer. | `latency_ms` |

`latency_ms` is the time from the request's head to its end, in milliseconds.
Examples of a refusal are a body that is not valid JSON, lacks a required
field or is larger than `[server].max_body_bytes`, a wrong content type, an
unknown path and a wrong method. A client that leaves while its body is still
being read shows as `request refused` with `status=400`: routectl answers the
cut body, and nobody receives the answer. A refusal that has a WARN of its
own, such as `listener auth rejected`, writes both lines.

Two kinds of failed request never reach those routes and write neither line:

- one whose HTTP head cannot be read, for example a malformed header line or
  headers that are too large: the HTTP library answers it with a 400 or 431;
- one that the MITM front proxy passes on to the vendor and the vendor refuses:
  it is counted in the WARN
  [`the vendor refused a request the proxy passed on`](#routectl-cli-request-handling-ingress-mitm-proxy)
  instead, written for the first refusal of a method, path class and status and
  then at most once per 24 hours for them. It shows the address and path of the
  refusal it is written for, including any id in that path.

The line is written inside the request span, so it also carries `method`,
`path` and `request_id`:

```
INFO request{method=POST path=/v1/messages request_id=probe-1}: routectl_cli::server::request_id:
  request refused status=400 latency_ms=0
```

It never names the reason, which is in the reply. Nothing from the body or the
parse error is on it, and from the headers only the `x-request-id` a client
sent, when it has a form routectl accepts. A provider's 4xx or 5xx is on
`request finished`, not here. The read-only polling routes (`/health`,
`/status` and the declared `/status/*` routes) never write either line, and a
successful request with no usage row, such as `GET /v1/models`, writes none.

## Config-edit audit shape

`routectl config set` emits exactly one audit event on a successful
write (a no-op set or a rejected edit emits nothing):

| Level | Fields | Message |
|---|---|---|
| INFO | `surface="cli"`, `verb="set"`, `path=<dotted path>`, `restart_required=[<field>, ...]`, `high_consequence=<bool>` | `"config edit committed"` |

The event records WHICH key changed and whether the change was
egress-defining or restart-only -- never the value written. The value
may be a `literal:` secret, so it is deliberately absent from the audit
trail (as it is from every other log surface).

## Prompt-cache auto-emission log shapes

The dispatch-path prompt-cache auto-emitter (see CONFIGURATION.md,
"Prompt-cache auto-emission") emits two kinds of line. A
`cache_auto_decision` at DEBUG is written for each fallback-chain target the
request is prepared for, so a request that falls back logs more than one; a
retry on the same target reuses the prepared request and logs no second
line. A `cache_auto_outcome` at DEBUG follows only when the last
prepared target got at least one of routectl's own markers (`front_decision`
or `terminal_decision` is `auto_emitted`) and the upstream reported a nonzero
cache write and a cache read, zero included. When writes that nothing read
keep repeating for one provider and model, a
`cache_auto_outcome` at WARN sums them up, at most once a day. All of these
carry names, counts and fixed tokens only, never bodies, prompt content, or
secrets.

### `cache_auto_decision` (DEBUG, per dispatch)

Emitted once per dispatch target with the decision the auto-emitter
made for that target. routectl places up to TWO markers per request -- a
FRONT per-block marker (on the last wire-eligible system block, else the
last custom tool) and a TERMINAL top-level marker -- so the line carries
one decision per marker plus the legacy aggregate.

| Field                | Meaning                                                   |
|----------------------|-----------------------------------------------------------|
| `provider`           | The provider name the request dispatched to.              |
| `model`              | The resolved model id.                                    |
| `strategy`           | The TERMINAL marker's decision token (vocabulary below); kept under this name for continuity with existing log consumers. |
| `front_decision`     | The FRONT marker's decision token, same vocabulary.       |
| `terminal_decision`  | The TERMINAL marker's decision token, same vocabulary.    |

The two markers are gated independently, so the tokens routinely differ:
a Bedrock Converse target records `auto_skipped:provider_disabled` for the
front marker and `auto_skipped:no_capability` for the terminal one, and an
opted-in openai-compat target records `auto_skipped:provider_disabled` for
the front marker and can record `auto_emitted` for the terminal one. Request-level facts
(`caller_supplied`, `auto_skipped:global_disabled`) apply to both.

The tokens are one vocabulary shared by this log line and the usage
ledger's `cache_front_decision` / `cache_terminal_decision` columns. The
legacy `requests.strategy` column stays write-stopped (retained in the
schema, NULL for every row written by this version onward):

| Token                                  | Meaning                                                                 |
|----------------------------------------|-------------------------------------------------------------------------|
| `auto_emitted`                         | routectl injected an ephemeral_5m breakpoint in this marker's slot.     |
| `caller_supplied`                      | The caller already supplied a breakpoint; routectl deferred entirely.   |
| `volatile_vetoed`                      | The stable prefix carried high-confidence volatile tokens; vetoed.      |
| `auto_skipped:global_disabled`         | `[cache] auto_emit_top_level_breakpoint = false` (the master kill for both markers). |
| `auto_skipped:provider_disabled`       | Front marker only: the provider kind does not take one (every kind but `anthropic-api` on the default base URL). Rows from older releases may also carry it for a since-retired per-provider switch. |
| `auto_skipped:no_capability`           | The target's egress cannot carry this marker (or its capability is unknown -- fail closed): no top-level support for the terminal marker, no per-block surface for the front marker. |
| `auto_skipped:breakpoint_cap`          | Injecting would exceed the 4-breakpoint maximum.                        |
| `auto_skipped:no_placement_region`     | The request offers no slot this marker could occupy -- a front marker on a flat-string system with no typed custom tool. |
| `auto_skipped:k_below_break_even`      | Written by older versions only, on both decisions: an opt-in setting, since retired, decided to skip both markers because the session's measured reuse was below a break-even figure. It does not say that a marker would otherwise have been sent. |
| `auto_skipped:validation_rolled_back`  | Injection was attempted but the combined breakpoint sequence failed validation; the whole candidate was discarded. |

### `cache_auto_outcome` (DEBUG per request / WARN when unread writes repeat)

The DEBUG line is emitted only when routectl auto-emitted a breakpoint, front
or terminal, AND the upstream reported cache creation AND a cache-read count
this request. A reply that states no cache read emits no line: it says neither that the
entry was read nor that it was not. A request that got both markers is one
line and one count: the upstream reports one write total for the two.

| Field (DEBUG)    | Meaning                                                  |
|------------------|----------------------------------------------------------|
| `provider`       | The provider name.                                       |
| `model`          | The served upstream model id.                            |
| `strategy`       | Always `auto_emitted` for this line. It does not say which marker was sent; the usage row's `cache_front_decision` and `cache_terminal_decision` do. |
| `cache_creation` | Cache-write tokens the upstream reported, over every lifetime (the row's `cache_write_tokens`). |
| `cache_read`     | Cache-read tokens the upstream reported. Above `0`: healthy, the cache is paying off. `0`: an unread write, the request created an entry and read none. |

One unread write is normal: the first request of any conversation writes an
entry that nothing has had a chance to read. A pattern of them is not, so
routectl counts unread writes per provider and upstream model and writes one
WARN when 20 of them fall within one hour. Ordinary use makes about two an
hour; a client that keeps sending one-off requests makes well over a hundred.
Reads on the same provider and model do not reset the count, because other
conversations go on reading the cache beside such a pattern.

| Field (WARN)     | Meaning                                                  |
|------------------|----------------------------------------------------------|
| `provider`, `model`, `strategy` | As on the DEBUG line.                     |
| `unread_writes`  | Unread writes since the last WARN for this provider and model, or since the first one counted. |
| `unread_tokens`  | Cache-write tokens of those writes.                      |
| `span_secs`      | Seconds from the first of those writes to the last.      |

While the pattern goes on, the WARN comes at most once per 24 hours for each
provider and model, and again needs 20 unread writes within an hour. A pair
with no unread write for 24 hours starts over. The counts are kept in memory:
a config reload keeps them, a restart does not. routectl counts at most 256
pairs and drops the least recently seen one for a new one; a dropped pair
that returns starts from zero and can warn again before its 24 hours are over.

Writes that never reach 20 within an hour never warn, however long they go
on: for example one every 190 seconds, about 450 a day.

**What the WARN means:** the stable prefix is being cached over and over
without being re-read, so the premium cache-write tokens are spent for no
payoff. **Remedy:** which setting helps depends on the marker (see
CONFIGURATION.md):

| Setting | Terminal marker | Front marker |
|---|---|---|
| The provider's `cache_capability` with `supports_top_level_cache_control = false` | stopped for that provider | still sent |
| `[cache] auto_emit_top_level_breakpoint = false` | stopped everywhere | stopped everywhere |

Only an `anthropic-messages` provider on `api.anthropic.com` or the AWS
`cloud` gets the front marker, and no setting stops it for one provider alone.
For such a provider the first setting can leave the front marker's writes
unread, and they go on being counted here. For every other provider the first
setting is enough. A request that got neither marker from routectl is never
counted -- routectl only warns on decisions it made itself.

**To see single unread writes,** add
`routectl_cli::handlers::usage_capture=debug` to `ROUTECTL_LOG` and look for
`cache_auto_outcome` lines with `cache_read=0`. Without it, the usage row of
every request carries `cache_write_tokens` and `cache_read`; the
[`request finished`](#request-finished-info) line carries only `cache_read`.

### per-request cache summary (`cache=READ/PROMPT (PCT%)`, DEBUG)

Emitted once per request from the usage-capture finalize path, alongside
the DEBUG `cache_auto_outcome` above. The message reads `cache=READ/PROMPT (PCT%)`:

- **READ** -- the cache-read token count the upstream reported
  (`cache_read`). It also prints `0` when the upstream reported no cache
  read; `cache_read` on the `request finished` line reads `-` then.
- **PROMPT** -- the cache-INCLUSIVE prompt total. The usage DB stores a
  cache-EXCLUSIVE `input_tokens`, so this line reconstructs the inclusive
  prompt as `input_tokens + cache_read + cache_write_tokens`, where
  `cache_write_tokens` is the write total over every lifetime.
- **PCT%** -- integer cache-hit percentage, `READ * 100 / PROMPT` (guards
  `PROMPT == 0` -> `0%`).

| Field          | Meaning                                                   |
|----------------|-----------------------------------------------------------|
| `request_id`   | The request correlation id.                               |
| `provider`     | The served provider name.                                 |
| `model`        | The served upstream model id.                             |
| `strategy`     | The TERMINAL marker's decision token (vocabulary above).  |
| `cache_read`   | Cache-read tokens the upstream reported; `0` when none were reported. |
| `prompt`       | Cache-inclusive prompt total (reconstructed, see above).  |
| `cache_hit_pct`| Integer cache-hit percentage.                             |

Always DEBUG (target `routectl_cli::handlers::usage_capture`). At the
default level the [`request finished`](#request-finished-info) line carries
`cache_read` and `input_tokens`; cache writes that keep going unread raise the
`cache_auto_outcome` WARN above.

Counts, ids, and fixed tokens only -- never bodies, prompt content, or
secrets.

### `cache_prefix_rewritten_in_epoch` (INFO)

Emitted when the prefix-rewrite detector observes that the CLIENT rewrote
history inside its own conversation prefix. The detector runs once per client
request, before any dispatch target is chosen, over the raw canonical prefix
(system + tools + every message except the newest turn -- the newest turn grows
every turn by construction, so including it would report a rewrite every time).
A rewritten prefix invalidates the upstream cache from the rewrite point
onward, so every later turn pays full input price on bytes that were already
cached.

The line is INFO because an ordinary client session can produce it early
on, when the client re-renders an earlier turn; one line is not a fault.
Development builds before this change logged it at WARN, with the same
message and fields; no release did.

| Field                 | Meaning                                                                |
|-----------------------|------------------------------------------------------------------------|
| `session_key_hash`    | Per-process-salted hash of the inbound session key. Stable within one run so an operator can correlate lines, unpredictable across runs. The raw key is never logged. |
| `previous_prefix_len` | Message count the stored baseline prefix covered.                      |
| `prefix_len`          | Message count the prefix covers on this turn.                          |
| `epoch`               | Rewrites observed for this session within its tracked lifetime.        |

Dedup is per-process edge-triggered: the FIRST in-epoch rewrite any session
shows emits this line, and later rewrites stay silent (same trade as
`cache_volatile_in_caller_prefix`). The unsuppressed volume rides the usage
DB's `prefix_epoch_event` column instead -- 0 stable, 1 rewritten, 2 reseeded.

Never a false positive, by construction:

- A prefix that SHORTENED is recognized by length alone as the compaction shape
  (a summary replacing history) -- recorded as a reseed, never logged. The
  accepted residual is a bounded false NEGATIVE: a rewrite that also shortens
  the prefix is unobservable.
- A first-seen session (including the first turn after a process restart, and a
  session evicted from the bounded store) is recorded as a baseline with no
  classification and no line.
- A request carrying no session key produces no state and no line -- there is
  nothing to compare a later turn against. A key routectl derived from the
  conversation's opening counts as none here: two conversations with the
  same opening share that key, and interleaving them would read as
  rewrites.

**Remedy:** the rewrite happens client-side, so routectl cannot fix it. Look
for a client that edits, re-orders, or re-renders earlier turns (a re-generated
system preamble, a re-serialized tool history, an injected per-turn timestamp)
rather than only appending to them.

### Refused cache-write lifetime member (DEBUG)

| Level | Module target | Key fields | Message |
|---|---|---|---|
| DEBUG | `routectl_core::cache_lifetime` | `member=<name>` `reason=<unparsed_name\|non_integer_value\|lifetime_cap>` | `"cache write member refused; its tokens count as unknown lifetime"` |

One line per refused member of an upstream usage `cache_creation` object:
a name that encodes no single valid lifetime, a value that is not a whole
token count, or a lifetime past the 16-per-object cap. The member adds
nothing to the per-lifetime split; the reported write total is unchanged.
No counter. The member name is sanitized; the value is never logged.

## Startup cache-policy banner

At server startup, immediately after the `routectl listening on ...` line,
routectl emits one INFO banner summarizing the two cache-policy switches:

| Field                 | Meaning                                                  |
|-----------------------|----------------------------------------------------------|
| `auto_emit_top_level` | `[cache] auto_emit_top_level_breakpoint` (bool).         |
| `reduction`           | `[reduction] enabled` (bool).                            |

The human message reads `cache policy: auto-emit top-level breakpoint
<enabled|disabled>, context reduction <enabled|disabled>`. It lets an
operator confirm at a glance which cache behaviors are live for this
process without grepping the config.

## Startup env-knob status lines

`serve` reads these environment variables once, before it serves, and
logs one INFO line per variable with the value the process will keep.
Changing a variable after launch has no effect until the next restart,
and a config reload never reads them again.

| Variable | Default | Message | Fields |
|---|---|---|---|
| `ROUTECTL_LOG_REDACT_PROMPTS` | off | `ROUTECTL_LOG_REDACT_PROMPTS resolved (frozen for the rest of this process)` | `redact_prompts` |
| `ROUTECTL_TRACE_BODY_BYTES` | 16384 | `ROUTECTL_TRACE_BODY_BYTES resolved (frozen for the rest of this process)` | `trace_body_cap`, `default` |
| `ROUTECTL_TRACE_HEADERS` | off | `ROUTECTL_TRACE_HEADERS resolved (frozen for the rest of this process)` | `trace_headers` |
| `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN` | 100 | `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN resolved (frozen for the rest of this process)` | `sample_one_in`, `source` (`env` / `default`), `default` |

`ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN` sets the live wire check's 1-in-M rate
past the first 8 checked attempts per lane and client version (see
[CONFIGURATION.md](CONFIGURATION.md#live-wire-check)). Unlike the log
knobs, a set value that is not a whole number from 1 to 4294967295
(including an empty one) is not ignored: `serve` refuses to start with
`config: ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN must be a whole number from 1
to 4294967295; unset it to check 1 in 100 successful attempts`, which
never includes the value.

## Auto-activation inventory audit events

routectl tracks which of its own OAuth providers (anthropic, codex, xai,
antigravity) currently carry a usable LOCAL credential -- computed at
server boot and recomputed on every config or credentials reload. Each
transition into or out of the activated set emits one audit event. All
share the message `activation inventory` (grep this to isolate the
trail). The probe is local-only: it reads the in-memory OAuth token cache
and never touches the network.

| Level | Trigger condition | Key fields | Message |
|---|---|---|---|
| INFO | A provider became activated | `provider`, `kind`, `trigger`, `transition=activated`, `referenced_by_aliases` | `activation inventory` |
| INFO | A provider became unresolved (lost its credential) | `provider`, `kind`, `trigger`, `transition=deactivated`, `reason`, `referenced_by_aliases` | `activation inventory` |
| WARN | No OAuth credential store to probe (no HOME/XDG) | `trigger` | `activation inventory: no OAuth credential store available to probe` |
| WARN | At boot only: alias-reached provider entries whose `oauth://` credential is unresolved (never activated, so no transition reports them) | `trigger=startup`, `count`, `entries`, `omitted` | `activation inventory: alias-referenced provider entries have no usable credential` |

Nothing is emitted when a recompute changes nothing (a routine token
refresh that keeps every provider activated is silent). Field vocabulary:

| Field | Meaning |
|---|---|
| `provider` | OAuth provider id (`anthropic`, `codex`, `xai`, `antigravity`). |
| `kind` | The provider's family token, derived from its `format` (`anthropic-api`, `openai-responses`, `openai-compat`, `gemini`; Gemini is under development, not ready to use). |
| `trigger` | What caused the recompute: `startup`, `config_change`, or `credentials_change`. |
| `transition` | `activated` or `deactivated`. |
| `reason` | Deactivation reason code (deactivated only): `oauth_missing`, `oauth_expired`, `oauth_store_unavailable`, `not_cataloged`, or `unknown`. |
| `referenced_by_aliases` | `true` when an alias reaches a model that can use this login: the model's `provider` is an entry with this credential, or a pool with such an entry as a member. `false` for a login no alias reaches, such as a bare login with no matching config. |
| `count` | Boot summary only: how many alias-reached provider entries have an unresolved credential. |
| `entries` | Boot summary only: the first 8 of those `[providers.X]` keys in config order, sanitized. |
| `omitted` | Boot summary only: `count` minus the number of keys `entries` names. |

These fields carry only display-safe discriminants -- never a token, a
filesystem path, or an env value. The initially-activated set at boot
surfaces as `transition=activated` events with `trigger=startup`.

The boot summary fires once per process, never on a reload. An entry it
names cannot serve its alias chains until its credential resolves: log
its seat in (`routectl login <provider> --label <label>`, or `routectl
login <provider>` for the default seat), which then reports a
`transition=activated` event.

```bash
# Watch activation transitions (login / logout / expiry) live.
ROUTECTL_LOG=info,aws_config=warn ./routectl serve 2>&1 | grep "activation inventory"

# Only the deactivation reason codes.
ROUTECTL_LOG=info,aws_config=warn ./routectl serve 2>&1 \
  | grep "activation inventory" | grep transition=deactivated
```

## Context-reduction log shapes

The dispatch-path context reducer (see CONFIGURATION.md, "Context
reduction") emits one line for each fallback-chain target a request is
prepared for, and only when reduction actually stripped bytes for that
target. A request that falls back can therefore log more than one line; a
retry on the same target reuses the prepared request and logs no second
line. The line carries counts and fixed tokens only, never
message bodies, tool content, prompt text, or secrets.

### `context_reduction` (DEBUG, only when applied)

Emitted once per prepared target when the whitespace-only minify pass
changed at least one JSON-valued string in the mutable tail. A request where
reduction is disabled, has no mutable tail, or finds nothing to strip
logs nothing here. Its decision is still recorded: every dispatched request
stores the decision token of the last target it was prepared for in the
usage DB's `reduction_decision` column (see below).

| Field             | Meaning                                                       |
|-------------------|---------------------------------------------------------------|
| `provider`        | The provider name the request dispatched to.                  |
| `model`           | The resolved model id.                                        |
| `strategy`        | The decision token (always `applied` for this line).          |
| `strings_minified`| How many JSON-valued strings were minified this request.      |
| `bytes_saved`     | Total bytes removed across those strings.                     |
| `est_tokens_saved`| Estimated tokens saved (a byte-derived approximation).        |

The `strategy` token is shared by this log line and the
usage DB's `reduction_decision` column. Only the `applied` token ever
reaches a log line, because `context_reduction` is emitted only when
reduction actually stripped bytes; the `skipped:*` tokens below appear in
the column only. `reduction_decision` is NULL when no target was dispatched
and on rows written before the column existed. The older
`reduction_strategy` column is write-stopped (retained in the schema, NULL
for every row written by this version onward):

| Token                       | Meaning                                                                  |
|-----------------------------|--------------------------------------------------------------------------|
| `applied`                   | Reduction ran and stripped whitespace from at least one JSON string.     |
| `skipped:disabled`          | Reduction not effective (global off, or provider `reduction_enabled = false`); the minify pass never ran. |
| `skipped:no-tail`           | No mutable tail (every message is frozen behind a caller breakpoint); nothing to safely touch. |
| `skipped:nothing-to-strip`  | The pass ran but no JSON-valued string in the tail had insignificant whitespace to remove. |
| `skipped:unknown`           | Reduction ran but produced an outcome this build does not map (forward-compat catch-all). |

Only `applied` emits a `context_reduction` log line; the `skipped:*`
tokens produce no log line and are read from `reduction_decision`.

## Config-reload transition fields

Every applied hot reload logs one INFO line on target
`routectl_cli::server::reload`:

```
config reloaded; router rebuilt and swapped path=... trigger=config change
```

`[reduction] enabled` is the operator's live kill switch for the
dispatch-path reducer (see CONFIGURATION.md, "Context reduction"), so a
reload that CHANGED it adds its before/after pair to the same line:

| Field                      | Meaning                                                              |
|----------------------------|----------------------------------------------------------------------|
| `reduction_enabled_before` | The `[reduction] enabled` value the outgoing config carried.          |
| `reduction_enabled_after`  | The value the freshly-loaded config carries (now live).               |

The pair is emitted TOGETHER and ONLY when the value changed. A reload
that left it alone logs the line without either field, so the pair's
presence is itself the signal that the flip landed:

```
config reloaded; router rebuilt and swapped path=~/.config/routectl/config.toml \
  trigger=config change reduction_enabled_before=true reduction_enabled_after=false
```

The line is the operator's confirmation that the intended transition took
effect. Absence of a pair after a config write that was meant to flip
that switch means the reload applied a config whose value was already what
the file now says -- or that the reload never fired at all (which logs no
success line). A reload that FAILED parse or validation also logs no
success line, so a declined candidate can never stamp a transition it did
not make. CONFIGURATION.md, "Context reduction", carries the recovery
runbook that uses this line.

A declined reload logs one WARN instead. A loader refusal (read, parse or
validation) is `config reload failed; keeping previous config` on target
`routectl_cli::server::config_load`, with the redacted loader error in
`error` on one line: a refusal naming several keys joins them with `"; "`,
and `reasons` counts them. `serve` at cold start prints the same refusal
to stderr one reason per line. A value of the wrong type reads the same here
as in the terminal: its position, then a message with the key, or with the
table when the key is not shown (see
[Unknown keys](CONFIGURATION.md#unknown-keys)). Position and message are
joined the same way, so `reasons` is 2 for that one error.

```
config reload failed; keeping previous config path=... \
  error=`models.gpt.effort_levels` is retired: ...; delete it; `models.gpt.max_thinking_budget` is retired: ...; delete it reasons=2
config reload failed; keeping previous config path=... \
  error=TOML parse error at line 7, column 18; value rejected (type/value mismatch) in table `aliases`; the key is not shown, in case it is a secret reasons=2
```

A credentials reload that rebuilds the router logs `credentials reload
rebuilt the router and swapped it in` (INFO) with `seats_before`,
`seats_after` and `seat_set_changed`. The rebuild also runs when a seat
that could not be built is logged in again under the same key, when the
token of such a seat is renewed, also when the renewed login could not be
saved, when a
login changes that a model which failed to load waits on, and when a
`credentials.json` that could not be read is read for the first time. Equal
counts with `seat_set_changed=false` mean one of these four, not a lost seat.

## Stream first-activity mark

`try_stream_with_first_content` (routectl-router) emits one DEBUG line the
instant a streaming upstream's response headers arrive -- before the
first content chunk is awaited. This is the first sign of upstream
life, distinct from the existing first-CONTENT `ttfb_ms` mark
(`mark_first_byte`), which additionally waits out any upstream
`message_start`/`ping` events the SSE parser swallows. There is no
automated regression test for this line (capturing a `tracing` event
through a thread-local subscriber proved flaky under the parallel test
harness); observe it manually instead:

```bash
ROUTECTL_LOG=routectl_router=debug ./routectl serve
```

Then issue a streaming request. Look for:

```
stream first-activity: upstream response headers received provider=... upstream=... elapsed_ms=...
```

`elapsed_ms` is measured from the per-attempt clock at dispatch. The
gap between this mark and the request's existing first-content mark
(`mark_first_byte`, recorded as `ttfb_ms` in the usage DB -- see
`routectl usage`) is the first-activity-to-first-content delta --
effectively the upstream prefill time.

## Dispatch walk DEBUG lines

Completions, streams, and `/v1/messages/count_tokens` run one shared chain
walk, so its per-attempt lines carry the same text on every surface; the
`surface` field, where present, says which one. Enable them with
`ROUTECTL_LOG=info,aws_config=warn,routectl_router::router::dispatch_loop=debug`.

| Level | Target | Message | Fields | Emitted by |
|---|---|---|---|---|
| DEBUG | `routectl_router::router::dispatch_loop` | `upstream 401; refreshing auth and retrying once` | `provider`, `model`, `attempt` | Every surface, on an upstream 401 of a non-forwarded target whose credential was asked for a new token (a stream only before content). The target is retried only when that worked; a login that could not be renewed is not, see `fallback to next` and `seat_unusable`. Logged once per target, and once more when a stored login's token was replaced while the request was out. Not logged when there is nothing to retry with: a static key the 401 names invalid, a stored login with no refresh token that it names invalid and whose record has not been replaced, or a stored login whose token was itself obtained because of a rejection (refreshed, or just taken from the credentials file) and was rejected within a minute, before it served any request. |
| DEBUG | `routectl_router::router::dispatch_loop` | `retry decision` | `provider`, `state_key`, `surface`, `attempt`, `status`, `upstream_type`, `retry_after_ms`, `breaker_effect`, `same_provider_retry`, `preserved_upstream_error` | Every surface, once per failed attempt that reaches the fallback decision. `breaker_effect` is `opened` when this attempt's failure debit moved a closed or half-open circuit to open, `parked` when an upstream reset hint parked the circuit open, and `none` otherwise, including a further debit on a circuit that is already open and a failure that does not debit. |
| DEBUG | `routectl_router::router::dispatch_loop` | `retrying same provider` | `provider`, `model`, `attempt`, `error` | Completions only: streams and token counts never retry the same provider. `[retry] max_attempts = N` allows at most N - 1 of these per client request, shared across every target the walk reaches, so a later target retries only with what an earlier one left. |
| DEBUG | `routectl_router::router::credential_park` | `gate blocked`, `count_tokens gate blocked` | `provider`, `model`, `gate_kind`, `error` | Every surface, when the refusing gate is a credential park or an unusable seat credential (`gate_kind = credential_parked` or `credential_unusable`); other gate refusals are WARN. |

## Walk summary INFO line

A request whose walk retried a target, passed over a target an earlier
failure excluded, recognized an upstream failure pattern, or met an upstream
failure the request itself caused logs one INFO line when the walk ends (a stream's at its commit or exhaustion), on every
surface. A walk with none of these logs nothing, so a first-try success
stays at the one [`request finished`](#request-finished-info) line. Every
field is a count or a closed token: never the upstream body or a hash of it,
a header, an account id, or an endpoint.

| Level | Target | Message | Fields | When |
|---|---|---|---|---|
| INFO | `routectl_router::router::walk_state` | `walk summary` | `surface`, `attempts`, `retries`, `request_caused`, `excluded_endpoint`, `excluded_model`, `excluded_target`, `excluded_probe_run`, `recognizer` | Once per request whose walk took one of the detours above. `surface` is `complete`, `stream` or `count_tokens`; `attempts` is the upstream calls the walk made; `retries` is the same-target retries it spent. `request_caused` counts the upstream failures the request itself caused: those scoped to the endpoint or the model (a native 400 or 422, or a recognized pattern of that scope such as `anthropic-bare-rate-limit`); a failure scoped to the seat alone (a 5xx, an unrecognized 429) or to its credential never counts. Each `excluded_*` counts the targets the walk skipped because an exclusion covered them, under the scope of the first covering exclusion: `endpoint` (a failure scoped to the upstream origin, such as a generic 400), `model` (an unsupported feature or exceeded window on that `[models]` entry), `target` (the seat that failed, named again later in the chain) and `probe_run` (targets outside the run of seats an availability probe started in). `recognizer` is the token of the most recent recognized upstream pattern (`anthropic-bare-rate-limit`), or `none`. |

## Circuit-breaker transition INFO lines

A target's circuit breaker logs one INFO line each time its state changes,
on every surface and on a committed stream's tail alike. The failures and
successes that leave the circuit where it was stay in the DEBUG `retry
decision` line above. With the breaker disabled (`circuit_failures
= 0`), a failed re-test of a circuit that was still open closes it without
a line; a disabled breaker never logs `breaker_opened`. Each line carries the `event` token and the target's
`state_key` (sanitized and written as a double-quoted value, so a key with a
space stays one field), plus `cooldown_ms` on a park; nothing from the
request or the upstream response.

| Level | Target | `event` | Fields | When |
|---|---|---|---|---|
| INFO | `routectl_router::router::breaker_transition` | `breaker_opened` | `state_key` | A failure debit opened a closed circuit (the count reached `circuit_failures`), or a half-open re-test failed and re-opened it. A further debit on a circuit that is already open logs nothing. |
| INFO | `routectl_router::router::breaker_transition` | `breaker_parked` | `state_key`, `cooldown_ms` | An upstream reset hint longer than the in-loop retry cap parked the circuit open for `cooldown_ms` (the hint clamped to `max_honored_retry_after_ms`), whatever the failure count. |
| INFO | `routectl_router::router::breaker_transition` | `breaker_closed` | `state_key` | A success closed a circuit that was open or half-open. A success on a closed circuit logs nothing. |

## Seat transition lines

A credential account logs one WARN when it becomes unusable and one INFO
when it recovers. Nothing logs per request: a seat that refuses a thousand
requests logs once, and a re-mark with the same cause logs nothing. A mark
with a different cause (an `expired` seat whose refresh token is then
refused) is a new transition and logs again with the new cause. Every
source of the mark logs through these two lines: the background seat
driver, a refused refresh during a request, a pool member whose
credential could not be read at build, and a login that is not stored or
whose file cannot be read when a router is built or the credentials are
reloaded.

| Level | Target | `event` | Fields | When |
|---|---|---|---|---|
| WARN | `routectl_router::router::seat_transitions` | `seat_unusable` | `pool`, `member`, `account`, `cause`, `eligible`, `configured` | The account's credential became unusable. A placeholder seat a reload builds is marked, and logged, only when that reload commits; a rejected reload logs nothing. `cause` is `revoked` (the identity provider refused the refresh token), `not_logged_in` (no login is stored), `unreadable` (the credential source exists but cannot be read, or its login could not be refreshed when the router was built) or `expired` (the access token passed its expiry while background refreshes kept failing without a refusal, on network errors, 429 or 5xx for example). `eligible` / `configured` are the pool's live seat counts after the change. Every model on the account answers `credential_unusable` until it recovers: re-login the seat (`routectl login <provider> --label <label>`, or `routectl login <provider>` for the default seat). |
| INFO | `routectl_router::router::seat_transitions` | `seat_recovered` | `pool`, `member`, `account`, `cause`, `eligible`, `configured` | A reload that may have changed the credential reset the account, or the background check renewed the token of an `expired` seat or found it renewed. `cause` is the cause that was cleared. |

One line is logged per pool seat on the account. An account no pool holds
(a direct model's login) logs one line with `account` and `cause` only. A
pool member or login that is unusable at startup logs its WARN once when
the daemon starts; a reload logs only one that is newly unusable. A mark or a
refresh outcome that a re-login or another refresh already overtook changes
nothing and logs at DEBUG only (`background refresh outcome overtaken by a
newer credential; not marking`, `seat refresh token refused before a reload
reset the seat; not marking`).

The router metrics snapshot (DEBUG, target
`routectl_router::router::metrics`) carries the same live counts summed
over every pool: `rc_pool_seats_configured`, `rc_pool_seats_eligible`, and
the non-eligible seats by reason, `rc_pool_seats_credential_unusable`,
`rc_pool_seats_account_parked`, `rc_pool_seats_breaker_open` and
`rc_pool_seats_rate_limited`. These are gauges read at snapshot time, not
running totals. `rc_pool_degraded_dispatch_total` counts the pooled chain
expansions that found at least one seat not dispatchable, and
`rc_pool_unavailable_total` the subset that found none (plus any expansion
of a pooled model with no seats at all, which no current build produces).

## Pace placement counters and the ledger record

A placement is a seat pick the pace rule made and won on a
`sticky-least-loaded` pool: a new conversation's birth whose pin claim won, a
move off a seat with a lasting outage whose repin won, or a request with no
session key led by the best-standing seat. A conversation staying on its seat,
a request of a conversation whose concurrent sibling wrote the pin first, a
pool none of whose seats the usage meter can read, and a keyless request that
walks the fill-first order because no eligible seat has a fresh reading make
no placement.

The router metrics snapshot (DEBUG, target `routectl_router::router::metrics`)
carries running totals since the daemon started (a hot reload keeps them):

| Field | Counts |
|---|---|
| `rc_placement_births_roomy` | Births and keyless placements on a seat of tier `roomy`. |
| `rc_placement_births_low_room` | The same, on a `low_room` seat. |
| `rc_placement_births_unread` | The same, on an `unread` seat (no fresh reading, as after a restart). |
| `rc_placement_moves_credential_unusable` | Moves off a seat whose credential is unusable. |
| `rc_placement_moves_account_parked` | Moves off a seat whose account is parked for at least 5 minutes. |
| `rc_placement_moves_breaker_open` | Moves off a seat whose breaker is open for at least 5 minutes. |
| `rc_placement_cap_forced_moves` | The `breaker_open` moves whose old seat stood `low_room` at the move: an outage that likely came from the account reaching its cap. |

Each placement also lands in its request's usage row as `extra.placement`
(no schema column), whichever target served: another seat of the pool, or a
later model of the alias chain outside the pool. When two pools in one chain
both place, the first pool's record is stored:
`{"rule": "pace_v1", "event": "birth" | "move" | "keyless", "arm": "roomy" |
"low_room" | "unread", "seat": "<account key>", "trigger": "<reason>"}`.
`arm` is the tier of the seat the request was placed on (for a move, the seat
it moved to); `seat` is that seat's account key, in the form the
`requests.seat` column uses. `requests.seat` is the account that served the
request, so after a fallback it can name another seat or be NULL while
`placement.seat` still names the placed one; `trigger` is present on a move only and is
`credential_unusable`, `account_parked` or `breaker_open`. The record holds
nothing else: no credential, header, session key or request content. Treat
an unknown token as unknown. A row with no placement has no `placement` key.
For example, `SELECT json_extract(extra, '$.placement.arm'), count(*) FROM
requests WHERE json_extract(extra, '$.placement.event') = 'birth' GROUP BY 1`.

## Background usage poll lines

The background usage poll (see [CONFIGURATION.md](CONFIGURATION.md#background-usage-poll))
logs one DEBUG line per seat it polls, target `routectl_cli::server::usage_poll`,
`event=usage_poll`, message `usage poll finished`, with fields `account` (the
seat key), `outcome` and `status`. `outcome` is one of `accepted`, `no_windows`
(the account reported no usage windows), `token_not_ready` (no token, or one
due for a refresh; nothing was sent), `paused` (a 429 paused the vendor), `redirect`,
`auth` (401 or 403, or a Codex login with no account id), `http` (any other
non-200 status, carried in `status`), `timeout`, `transport`, `too_large`,
`malformed` (the body did not reduce, or the meter refused it) and `superseded`
(the seat was re-logged in or removed while the poll was in flight). `status`
is set only for `http`. The line never carries the token, the response body or
headers, or a vendor account id. A rejected reading also counts in the
`quota_observation_rejected` WARN totals. The driver stopping before shutdown
is an ERROR with `job=usage_poll` (see the catalog).

When an Anthropic or Codex seat's entry sets a `user_agent` that is not a
valid HTTP header value, each poll of that seat logs one WARN, target
`routectl_cli::server::usage_poll`, `event=usage_poll_user_agent_refused`,
message `configured user_agent is not a valid header value; the usage poll
sends the default`, with fields `account` (the seat key) and `reason`
(`invalid_header_value`). The poll then sends the vendor's built-in
`User-Agent` (Claude Code or Codex CLI). The line never carries the configured value; fix the entry's
`user_agent` (no control characters such as a line break).

## Capability intelligence events

routectl's learned-capability subsystem (see CONFIGURATION.md,
"Capability intelligence") emits a fixed vocabulary of structured events
as it learns, re-probes, clears, and strips per-target capability
negatives, plus two config-layer events for operator override hygiene.
Every event carries an `event` discriminator: filter on that
field, not on the human message string. The events share one unified
field vocabulary: `event` names the kind, `state_key` names a target, and
`capability_key` carries the normalized capability token. Which target
`state_key` names depends on the event: on `clear`, `purge`,
`purge_abandoned`, `expire_probe`, `evict` and `model_access_clear` it is the learned lane
(`provider_entry#upstream`) the registry keys on; on `learn`, `observe`,
`route_away`, `count_tokens`, `strip` and `suppression` it is the dispatch
target's runtime key (`nickname[#member]`), and `learn` and `observe` carry
the learned lane separately as `lane`. All fields are display-safe discriminants -- capability
TOKENS, session/target keys, and counts only. Never a request body,
prompt content, or secret.

**Revision:** field vocabulary last changed in 0.9.0 (the capability
event vocabulary was unified on `event` / `state_key` / `capability_key`;
the tail-demotion event was renamed to `route_away` with INFO/WARN
levels; the `learn` event gained the `provider_kind` / `upstream_status`
/ `upstream_code` / `upstream_param` enrichment fields; `clear`,
`expire_probe`, `count_tokens`, and `purge` were added). The field names
and `outcome` / `signal_tier` / `event` tokens below are the ones this
release emits.

**`doctor --json` is for reading.** `routectl doctor --json` surfaces the capability
panel (operator overrides read by a fresh process;
the learned registry is runtime-only and NOT visible to doctor) for
human triage, and its shape may change between releases. To follow
capability decisions from a script, read the events documented here
(these `event` tokens and field names), not `doctor --json`.

Summary (grep the `event` field to isolate a kind):

| `event` | Level | Module target | Message |
|---|---|---|---|
| `learn` | WARN | `routectl_router::router::capability_learn` | `learned-capability negative observed` |
| `observe` | WARN | `routectl_router::router::capability_observe` / `routectl_router::router::beta_report_learn` | `response-evidence capability observation acted` / `beta re-probe accepted by the upstream; recorded as verified` |
| `clear` | INFO | `routectl_router::learned_capability` | `learned-capability negative cleared by successful re-probe` |
| `model_access_clear` | INFO | `routectl_router::router::model_access` | `model restriction cleared for one account and model` |
| `purge` | INFO | `routectl_router::router::capability_purge` | `operator purged a learned-capability entry` |
| `address_change` | INFO | `routectl_router::router::capability_owner_sweep` | `dropped learned capabilities whose provider entry got another address` |
| `expire_probe` | INFO | `routectl_router::learned_capability` | `lapsed learned negative admitted for its single re-probe` |
| `evict` | WARN | `routectl_router::learned_capability` | `learned-capability registry at capacity; evicted oldest entry` |
| `route_away` | DEBUG / WARN | `routectl_router::router::feature_filter` | `capability negative de-prioritized this target to the tail` (DEBUG) / `capability negative routed this target away; request survives only via the de-prioritized tail` (WARN) |
| `hard_exclusion` | WARN | `routectl_router::router::feature_filter` | `capability refused on every lane; request excluded before dispatch` |
| `count_tokens` | DEBUG | `routectl_router::router::count_tokens` | `count_tokens seat failed; resilience class policy applied` |
| `invalidation` | WARN | `routectl_router::router` | `catalog/overlay changed across reload; catalog-scoped learned capabilities are evicted at the replay boundary` (no longer emitted) |
| `strip` | WARN | `routectl_router::router::feature_filter` | `capability_strip_decision` |
| `suppression` | WARN | `routectl_router::router::capability_learn` | `force_supported override contradicted: masked capability still rejected upstream` / `f2 feature-naming negative suppressed: same-chain f1 already observed for this capability` |

## Bounded probe-scheduler diagnostics

The background probe scheduler emits THREE edge-triggered warnings and carries
the rest of its state as counters. Each condition repeats -- per request, or per
settlement -- and would otherwise flood exactly when the daemon is busiest, so
every line is latched and its counter carries the suppressed volume. The line is
the existence proof; the counter is the rate.

The latch SCOPES differ, because the conditions do:

- `probe_activation_refused` and `probe_payload_retention_refused` latch once
  per ROUTER INCARNATION. Both latches are fields on `Router`, so a reload
  publishes a new one with the latch clear: saturation or a refused beta shape
  under a NEW configuration is new information.
- `probe_tombstone_capacity_saturated` latches once per SATURATION EPISODE. It
  stays suppressed until retirement clears the marker -- which can outlast a
  single incarnation -- because the condition is a property of the marker set
  rather than of the router that observed it.

| Message | Level | Module target | Meaning |
|---|---|---|---|
| `probe_activation_refused` | WARN | `routectl_router::router::probe_lifecycle` | The probe queue is at its depth bound, so a lane could not be activated. Carries `queued` / `in_flight` / `backing_off` / `queue_full_total`. |
| `probe_payload_retention_refused` | WARN | `routectl_router::router::probe_payload_capture` | A lane's beta context breached a payload retention bound or validity rule, so no probe was activated for it. Carries `payload_refusals_total` only -- deliberately no token, value, or identity, since the refusal is precisely that the shape was unacceptable. |
| `probe_tombstone_capacity_saturated` | WARN | `routectl_router::probe_scheduler::schedule` | Terminal-marker capacity is exhausted for this incarnation, so the scheduler fails closed and refuses further activations until a republication. |

### Probe counters (`ProbeSchedulerSnapshot`)

These are TELEMETRY on the router's snapshot accessor, and a consumer reads
them through `Router::probe_scheduler_snapshot()`. Most are not rendered by
`status` or `doctor`; the two probe-health ones below are, on the field-verdict
snapshot line (`rc_probe_clear_persistence_failures_total` and
`rc_probe_oldest_due_ms`). Three are worth naming because each is the only
signal its condition produces:

- `payload_refusals_total` -- lanes not probed because their beta context was
  refused. A lane counted here produces no job, no settlement, and no
  tombstone, so without this counter it is indistinguishable from a lane that
  was never admitted.
- `clear_persistence_failures_total` -- re-checks the upstream accepted whose
  `cleared` row could not be made durable (no acknowledgement installed, a
  refusal, or no answer within the acknowledgement timeout). Each left its
  negative acting and its job retryable.
- `oldest_due_age` -- how long the longest-waiting leasable job has been due,
  or absent when none is. Growth with `in_flight` at the concurrency bound
  means the worker is not keeping up; growth with nothing in flight means it
  is not ticking.

A re-check that clears a negative logs `"probe_clear"` at INFO from
`routectl_router::router::probe_lifecycle` (sanitized `state_key`,
`capability_key`). Three DEBUG lines from the same target, each carrying only
`capability_key`, explain a re-check that did not clear: `"probe_clear_stale"`
(the negative moved while the probe was in flight), `"probe_clear_not_durable"`
(the clear was not acknowledged durable), and `"probe_clear_learning_closed"`
(the re-check was accepted, but `[capability] enabled = false` was published
or a provider entry got another address after the probe was dispatched, so
nothing was cleared and no clear was queued;
this holds even if learning was turned back on meanwhile). The
daemon's acknowledgement (`routectl_cli::server::probe_clear_ack`) says why at
DEBUG with a closed `outcome` token (`write_failed`, `superseded_by_boundary`,
`superseded_by_purge`, `superseded_by_address_change`) for a clear it refused at admission or whose write did not
land.

### `learn` (WARN)

Emitted once per request per `(state_key, capability_key)` when an
upstream rejection teaches routectl a new (or reconfirming) capability
negative. `capability_key` is the CANONICAL capability the shared
resolver attributed the fault to (e.g. `web_search`, `structured_output`)
-- not the raw upstream `error.code` token, which is carried separately as
`upstream_code` for observability.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `learn`. |
| `state_key` | string | The dispatch target's runtime key (`nickname[#member]`), the breaker / RPM identity. |
| `lane` | string | The learned lane the negative was recorded on (`provider_entry#upstream`): the key the registry, the ledger `lane_key`, and `capability purge` use. Shared by every nickname on that provider entry and upstream. |
| `capability_key` | string | The normalized canonical capability token learned unsupported. |
| `provider_kind` | string | The target provider's egress kind (`anthropic-api`, `openai-compat`, ...). |
| `upstream_status` | integer | The upstream HTTP status that carried the rejection (`400` or `422`). |
| `upstream_code` | string | The upstream `error.code` token, or empty when the upstream sent none. |
| `upstream_param` | string | The upstream `error.param` value -- PRESENT ONLY when the sanitizer deemed it safe to log verbatim (bounded, single-token, no whitespace/control bytes); the field is OMITTED entirely otherwise, so an adversarial or oversized `error.param` never reaches the log. |
| `signal_tier` | string | `self-identifying` or `inferred` -- how the negative was classified. |
| `observations` | integer | How many times this negative has been observed (>= 1). |
| `acting` | bool | `true` once the entry is acting (routes away / strips); `false` while still pending. |

```
WARN routectl_router::router::capability_learn event=learn state_key=m1
  lane=openai#gpt-4.1 capability_key=structured_output provider_kind=openai-compat
  upstream_status=400 upstream_code=unsupported_parameter
  upstream_param=response_format signal_tier=self-identifying
  observations=1 acting=true "learned-capability negative observed"
```

### `observe` (WARN)

Emitted when response evidence (a structural positive, or a suspected absence
on a request that asked for the capability) changes what a lane's learned
entry acts on. A refresh of an already-recorded positive emits nothing.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `observe`. |
| `state_key` | string | The served target's runtime key (`nickname[#member]`). |
| `lane` | string | The learned lane the observation was recorded on (`provider_entry#upstream`). |
| `capability_key` | string | The normalized capability token observed. |
| `provider_kind` | string | The served provider's egress kind. |
| `evidence_class` | string | The pinned observation-evidence token the detector matched. |
| `direction` | string | `verified` or `suspect_absence`. |
| `signal_tier` | string | `self-identifying` or `inferred`. |
| `source` | string | Always `live`. |

A successful beta re-probe logs the same event from
`routectl_router::router::beta_report_learn`, with
`evidence_class=beta_accepted`, `direction=verified`, and the message
`beta re-probe accepted by the upstream; recorded as verified`. It stays WARN
for the same reason as the acting observation: it changes what the learned
registry steers on (a beta flag routectl was withholding on that lane is now
forwarded). It fires once per settled re-probe, not per request, so it is rare
by construction. No action is needed when the change is expected; if it flaps,
review the lane's beta history and pin the flag with an override.

```
WARN routectl_router::router::capability_observe event=observe state_key=sonnet
  lane=anthropic#claude-sonnet-4-5 capability_key=web_search
  provider_kind=anthropic-api evidence_class=search_blocks direction=verified
  signal_tier=self-identifying source=live
  "response-evidence capability observation acted"
```

#### Streamed replies: settled at the natural end

A streamed reply's response evidence is read once the whole stream,
end-of-stream frames included, has reached the client, never at first
content. Only `direction=verified` observations are admitted from a stream:
the streamed reading may miss an evidence shape a complete body carries, so
it never produces a `suspect_absence`. Any other end (an upstream error, a
render failure, a client disconnect, including one during the end-of-stream
frames, or a cancelled task) reads nothing and writes nothing. The read goes
through the configuration live at that moment, so a reload mid-stream that
turns the capability subsystem off, or that crosses a catalog boundary,
admits nothing.

The counter `rc_stream_evidence_total{result,exit}` counts every stream that
carried evidence, once, when it ends. It rides its own DEBUG line beside the
router metrics snapshot (target `routectl_cli::handlers::stream_evidence_settle`,
message `stream evidence snapshot`, flushed on the same interval and at
shutdown), Debug-rendered as a list of non-zero `(result, exit, count)` cells:

| Label | Values |
|---|---|
| `result` | `settled` (a folded response was read by the detectors at the natural end; it does not mean an observation acted) or `abandoned` (nothing was read) |
| `exit` | `ended`, `disconnect`, `cancelled`, `render_failure`, `upstream_error` |

`settled` only ever pairs with `ended`. `abandoned` pairs with `ended` when
the stream ended naturally but its fold could not be read: the reply carried
more than one choice or ran past the fold's byte cap, or a reload mid-stream
turned the capability subsystem off or dropped the served provider entry. A
reload that crosses a catalog boundary still counts `settled`: the detectors
read the reply and the stale observations are refused at admission. A stream
carries no evidence, and is
not counted, when the dispatch failed before content, the client left before
first content, the capability subsystem is off, or the lane uses a forwarded
credential. A high `abandoned`/`disconnect` share is clients stopping early,
not a fault.

```
DEBUG routectl_cli::handlers::stream_evidence_settle
  rc_stream_evidence_total=[("settled", "ended", 412), ("abandoned", "disconnect", 9)]
  "stream evidence snapshot"
```

### `clear` (INFO)

Emitted when a successful re-probe clears a resident learned negative.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `clear`. |
| `state_key` | string | The learned lane (`provider_entry#upstream`) of the cleared entry. |
| `capability_key` | string | The normalized capability token cleared. |
| `signal_tier` | string | `self-identifying` or `inferred` (from the cleared entry). |

```
INFO routectl_router::learned_capability event=clear
  state_key=anthropic#claude-sonnet-4-5 capability_key=web_search signal_tier=self-identifying
  "learned-capability negative cleared by successful re-probe"
```

### `model_access_clear` (INFO)

Emitted once per learned model restriction (`capability_key=model_access`,
see CONFIGURATION.md, "A model one Codex account may not use") that ends
before its expiry because the account served the model or its login or
provider entry changed. A purge logs `purge`, an entry that was removed or
renamed `owner_sweep`, and an eviction `evict` instead. Learning one emits
the ordinary `learn` event. No account id, login label or upstream text appears.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `model_access_clear`. |
| `state_key` | string | The learned lane (`provider_entry#upstream`). |
| `capability_key` | string | Always `model_access`. |
| `reason` | string | `served`: the account served the model. `login_changed`: a reload found a new login behind the entry, or a change to an entry that is still configured. |

### `purge` (INFO)

Emitted once per operator purge request the daemon accepts -- one line
per call to the loopback-only capability-purge control route (see
CONFIGURATION.md, "Dropping ONE learned observation"), whether or not the
key held anything. `removed` is what tells the two apart, so an operator
reading the log can distinguish "I removed a verdict" from "there was
nothing there".

Content-free by construction: the fields below are the whole record.
The state key and the normalized capability key are the same
display-safe discriminants every sibling event carries, and both are run
through the shared log sanitizer since the caller supplies them. No
request body, prompt, upstream text, or caller address ever appears.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `purge`. |
| `state_key` | string | The learned lane (`provider_entry#upstream`), as requested. |
| `capability_key` | string | The NORMALIZED capability token the purge was keyed on. |
| `removed` | bool | `true` when a resident entry was removed; `false` for a clean no-op on a key that held nothing. |
| `seed_lifted` | bool | Present only on a purge of a seeded Bedrock beta flag with nothing resident, on a line with `removed=false`. `true`: the shipped seed stops withholding the flag on that lane. `false`: the provider entry got another address meanwhile, so the seed stays. |

```
INFO routectl_router::router::capability_purge event=purge
  state_key=anthropic#claude-sonnet-4-5 capability_key=web_search removed=true
  "operator purged a learned-capability entry"
```

A `removed=true` line is emitted only AFTER the `cleared` row has durably
committed to the capability-event ledger -- that row is what stops the next
boot's warm rebuild from replaying the negative, and the ordering is what
makes the log trustworthy: a `removed=true` line can never describe a
removal the ledger did not receive. A `removed=false` line writes no row,
nor does a purge of `model_access`, which the ledger never holds.

### `purge_abandoned` (WARN)

Emitted when a purge could NOT persist its clear. The purge removed nothing,
and the operator received a non-2xx answer: check the usage database, then
retry if still needed. The entry still acts, unless its provider entry got
another address while the purge ran, which removed it.

Carries the same two display-safe key fields and nothing else. The wire
answer collapses every cause to one code, but this line names the cause
for the operator reading their own daemon's log, via a companion WARN
carrying an `outcome` token (`writer_unavailable`, `writer_channel_full`,
or `write_failed`).

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `purge_abandoned`. |
| `state_key` | string | The learned lane (`provider_entry#upstream`), as requested. |
| `capability_key` | string | The NORMALIZED capability token the purge was keyed on. |

A `purge_abandoned` line is never accompanied by a `cleared` row, which is
the property that makes the pair readable: exactly one of
`purge`/`removed=true` and `purge_abandoned` is emitted per attempted
removal.

Both are emitted by a DAEMON-OWNED task rather than by the request, so a
client that disconnects mid-purge still produces exactly one of them. Two
further lines belong to that ownership:

- `purge_incarnation_mismatch` (ERROR) -- the clear committed, but the
  resident entry was no longer the version the operator approved
  removing, so nothing was deleted. Nothing in normal operation produces
  this; it means a mutation reached a leased key.
- an ERROR naming an unaccounted-for settlement, which also stops the
  daemon. After a batch is admitted, a settlement that neither finalizes
  nor abandons leaves the daemon unable to say whether its registry
  agrees with its ledger for that key, so it stops serving rather than
  routing on state it cannot verify. A restart reads the ledger and is
  authoritative again.

### `incarnation_exhausted` (ERROR)

Emitted when the per-key ordering sequence a purge floor compares against
has no values left. The mutation that hit it is REFUSED, having changed
nothing: the value is reserved before any entry is touched, so exhaustion
cannot leave a mutated entry that no event describes.

Carries one field, `event=incarnation_exhausted`, and no key or request
fields. Nothing an operator does causes it: the sequence is
64-bit and advances once per learned-capability mutation, so at one
mutation per nanosecond it outlives the process by centuries. A line here
means something is driving the registry far outside real traffic, and the
daemon is refusing to wrap rather than let a superseded event compare as
newer than the purge that superseded it. A restart resets the sequence.

The refusal is also counted, so it is visible without a log level.

One writer-side counter accompanies the per-key purge floor:
`capability_events_superseded` counts events dropped because a committed
clear of the same key (an operator purge, or any other durable `cleared`
row) had already superseded them, or because their provider entry got another
address after they were learned. Zero on a daemon that does neither.
A large value is a throughput signal (events queueing long enough to
straddle purges), not a correctness one -- the drop is the protection
working.

### `expire_probe` (INFO)

Emitted when a lapsed learned negative is admitted for its single
re-probe. Never emitted for a field negative a free token count re-checks
(on a lane that has such a count): that negative does not lapse, and only
the re-check, acknowledged durable (`probe_clear`), retracts it.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `expire_probe`. |
| `state_key` | string | The learned lane (`provider_entry#upstream`) being re-probed. |
| `capability_key` | string | The normalized capability token being re-probed. |
| `signal_tier` | string | `self-identifying` or `inferred`. |

```
INFO routectl_router::learned_capability event=expire_probe
  state_key=anthropic#claude-sonnet-4-5 capability_key=web_search signal_tier=self-identifying
  "lapsed learned negative admitted for its single re-probe"
```

#### Refused re-probe settlements (DEBUG)

The request carrying an admitted re-probe settles it when the target
answers: a success clears the negative, the same capability rejection
extends it, and anything else only frees the re-probe slot. Two DEBUG
lines report a settlement that was refused instead:

| `event` | Module target | Meaning |
|---|---|---|
| `probe_settlement_stale` | `routectl_router::router::runtime_gate` / `routectl_router::router::count_tokens` / `routectl_router::router::beta_report_learn` | The settlement was refused because its admission predates the live capability generation (a reload landed while the request was out). Nothing was recorded. From `beta_report_learn` (an accepted beta re-probe, `attempted_outcome=beta_accepted`) it also covers every other refusal of that write, the learning-closed one included. For a `model_access` re-probe it also means that the login or the configuration the request started under was replaced meanwhile, or that a purge holds the entry; the re-probe slot is released. With `attempted_outcome=same_capability` it can also mean that the request no longer held the re-probe, because an override change dropped its hold or the entry was replaced since; the entry is left as it was |
| `probe_settlement_closed` | `routectl_router::router::runtime_gate` | The settlement was refused because learning is CLOSED for it: `[capability] enabled = false` was published, or a reload gave a provider entry another address, after the re-probe was admitted. The refusal stands even if learning was turned back on before the request settled; only work admitted after the close may teach. Nothing was cleared or extended, and the re-probe slot is released so a later request can re-probe. Only a success or a same-capability settlement can be refused this way, since freeing the slot teaches nothing |

Both carry the sanitized `state_key` of the dispatch target, the
normalized `capability_key`, and `attempted_outcome`, the settlement that
was refused (`success`, `same_capability`, `other_error`, or
`beta_accepted`). The lines from `runtime_gate` and `count_tokens` also
carry `surface` (`complete`, `stream`, or `count_tokens`).

### `evict` (WARN)

The learned-capability registry's capacity-management event, emitted when a
new entry meets a full bound. One variant evicts nothing:
`reason=beta_lane_cap_leased` refuses the new key without evicting anything,
when a new beta-flag key arrives on a lane (under one provider kind) already
holding 32 beta-flag entries and every one is held by a purge lease. Nothing
is stored, and the key is learned on a later observation once a lease
releases.

The other two variants evict a resident entry to admit the new one:
`registry_cap` when the registry is at capacity, evicting its oldest entry,
and `beta_lane_cap` when a new beta-flag key arrives on a full lane, evicting
that lane's beta-flag entry with the fewest observations (the latest first
seen among equals) and nothing else, so a burst of new flags churns among
itself. The lane bound is checked first. A
safety valve, not a routine cache policy.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `evict`. |
| `reason` | string | `registry_cap`, `beta_lane_cap`, or `beta_lane_cap_leased`. |
| `state_key` | string | The evicted entry's learned lane (`provider_entry#upstream`); for `beta_lane_cap_leased`, the refused key's. |
| `capability_key` | string | The evicted entry's capability token; for `beta_lane_cap_leased`, the refused key's. |
| `max_entries` | integer | `registry_cap` only: the registry capacity that triggered eviction. |
| `max_beta_entries_per_lane` | integer | `beta_lane_cap` / `beta_lane_cap_leased` only: the per-lane beta-flag bound. |

```
WARN routectl_router::learned_capability event=evict reason=registry_cap
  state_key=anthropic#claude-sonnet-4-5 capability_key=cap_a max_entries=2
  "learned-capability registry at capacity; evicted oldest entry"
WARN routectl_router::learned_capability event=evict reason=beta_lane_cap
  state_key=anthropic#claude-sonnet-4-5 capability_key=beta:zz-flag-0
  max_beta_entries_per_lane=32
  "learned-capability lane at its beta-flag cap; evicted the lane's least-observed beta entry"
```

### `route_away` (DEBUG / WARN)

Emitted once per learned-tail demotion when an acting capability negative
de-prioritizes a target. The LEVEL distinguishes the two outcomes:

- **DEBUG** when a supported alternative still fronts the chain -- the
  learned negative simply moved this target to the tail.
- **WARN** when the chain survives ONLY via the de-prioritized learned
  tail (every other target was filtered out), so the request rides the
  route-away floor. This is the level to alert on: it is the moment a
  learned negative -- possibly a mislearn -- actually changes which target
  serves traffic.

A learned refusal of a request field (`capability_key` starting with `field:`)
emits no `route_away` when routectl repairs the request before sending it: the
target keeps its place, and the repair is on the `envelope_field_preflight`
line instead. The event does appear for such a field when the repair will not
be made (the refusal is not confirmed, capability writes are failing, no usable
value is stored, or the replacement is refused too). When the target also
refused something the request depends on, the event appears and
`capability_key` names that capability, not the repaired field. When what it
also refused is the model itself (`model_access`), `capability_key` names the
field. A usable learned `max_tokens` output ceiling (at or above the 4096-token
floor every learned ceiling must reach) also emits none for a request whose
explicit limit is at or below it. A stored ceiling below the floor exempts no
request.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `route_away`. |
| `state_key` | string | The demoted target's session/target key. |
| `capability_key` | string | The normalized capability token that routed the target away. |
| `source` | string | Where the negative came from: `learned` or `override`. |

```
DEBUG routectl_router::router::feature_filter event=route_away state_key=front
  capability_key=web_search source=learned
  "capability negative de-prioritized this target to the tail"

WARN routectl_router::router::feature_filter event=route_away state_key=only
  capability_key=web_search source=learned
  "capability negative routed this target away; request survives
   only via the de-prioritized tail"
```

### `hard_exclusion` (WARN)

Emitted once per refused request when every target in an inference
request's chain (complete or stream, never count_tokens) refuses a
requested capability outright, or cannot be sent a web search the request
requires, so the request fails before any upstream contact. A target refuses outright only when an acting self-identifying
F1 or F2 learned negative routes it away: the capability is not
strippable there (or the operator listed it in `[capability] essential`),
no operator `force_supported` override masks it, and no operator beta
floor pins it. An inferred negative never counts, nor does an
envelope-field (`field:`) negative, which is repaired instead. A lapsed
negative whose single re-probe slot is free makes the request dispatch
that probe instead; one whose slot another request holds still counts.

Each refusal also bumps `rc_capability_hard_excluded_total` on the DEBUG
router metrics snapshot. The client gets a 400 `invalid_request_error`
naming only the capability, and the usage row
(`error_class = capability_unsupported`) records the same refusal. This
WARN is the refusal's only WARN line: the ingress that renders the 400
logs nothing for it.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `hard_exclusion`. |
| `alias` | string | The requested model or alias. |
| `capability_key` | string | The first requested capability (in request order) every target refuses. |
| `lanes` | string | The lanes that refuse it or cannot be sent it (`provider_entry#upstream`), comma-separated, each log-sanitized. |
| `surface` | string | `complete` or `stream`. |

```
WARN routectl_router::router::feature_filter event=hard_exclusion alias=chain
  capability_key=web_search lanes="p#a, p#b" surface=complete
  "capability refused on every lane; request excluded before dispatch"
```

Operator action: for a required web search, add a target whose format has a
search tool to the alias. Otherwise, if the negative is wrong, `routectl capability purge` it
or add a `force_supported` override for the lane; otherwise route the
alias to a lane that supports the capability. Recovery is automatic once a
negative lapses and its re-probe succeeds.

### `count_tokens` (DEBUG)

Emitted once when a `count_tokens` seat reaches its class/debit
settle point -- an upstream health error (rate-limit / server / timeout /
network / overload) or a reply routectl refused. Most such errors end the
count; an attempt whose `request_timeout_ms` expired, or whose reply was
refused, walks on to the next capable seat and still emits this event for the
seat that failed. The messages path emits a class-decision
event at every error arm; the token-count path was otherwise silent, so
this event makes a `count_tokens` breaker debit or park triageable. A
clean count (the happy path) and a capability walk (a wire-501 that
advances to the next capable seat) do NOT emit it. Safe dimensions only
-- never a body or prompt.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `count_tokens`. |
| `state_key` | string | The seat's session/target key. |
| `provider` | string | The provider name the seat dispatched to. |
| `status` | integer | The upstream HTTP status, or `0` when the error carries no upstream HTTP failure status. A router deadline (`timeout`) and a transport failure (`network_error`) are the common causes; others include a reply routectl refused (`refused_reply`). `effective_class` tells them apart. |
| `upstream_type` | string | The upstream error `type` token, or empty. |
| `upstream_code` | string | The upstream error `code` token, or empty. |
| `effective_class` | string | The failure class (`rate_limited`, `server_error`, `timeout`, `network_error`, `overloaded`, `refused_reply`, `bad_request`, `unknown`, ...). An expired `request_timeout_ms` is `timeout`; a transport failure is `network_error`. Both log `status=0`, which other classes can also carry. |
| `matched_by` | string | How the native class was decided (`variant`, `status`, `upstream_type`). |
| `debit` | bool | `true` when the class-based rule debited or parked the seat's circuit breaker: a threshold-gated debit for a debiting class, or a park when a non-probe request carried an upstream reset hint longer than 5 seconds. A probe's 429 or 529 is excluded whatever its hint and logs `false`, as does a non-debiting class; the slot is then released without a health debit. A native 400 or 422 logs `false`. |

```
DEBUG routectl_router::router::count_tokens event=count_tokens state_key=haiku
  provider=prov status=500 upstream_type= upstream_code=
  effective_class=server_error matched_by=status debit=true
  "count_tokens seat failed; resilience class policy applied"
```

### Capability replay boundary (INFO / ERROR)

The four reload lines in the first table are historical lookup only. The
boot lines in the second table are current.

No hot reload moves the replay boundary any more: capability events and
tombstones are stamped with a fixed catalog version (4) and overlay
revision (0), so a reload never changes them. The four reload lines below are
no longer emitted; they are kept so a line in an older log can be looked
up. They named the boundary a reload once committed: every earlier ledger
row became invisible to later boots, so the reload re-appended the
carried verdicts past the new boundary in one atomic batch before
publishing the replacement router.

| Level | Message | Meaning |
|---|---|---|
| INFO | `capability replay boundary committed; catalog-independent verdicts restated` | No longer emitted. The tombstone and every restatement were durable. `restated_survivors` counted the carried verdicts, `generation` the registry generation then active, and `pruned_catalog_scoped` the entries the transition removed. |
| ERROR | `capability replay boundary NOT admitted; keeping the previous router` | No longer emitted. The batch was never queued (`reason`: unavailable writer or full channel); the reload was rejected. |
| ERROR | `capability replay boundary NOT committed; keeping the previous router` | No longer emitted. The batch was admitted and the transaction failed (`reason`; `pending_survivors` counted what would have been restated); the reload was rejected. |
| WARN | `shutdown during a capability boundary write; publishing nothing` | No longer emitted. Shutdown won the race against the boundary write; nothing was published. |

A `debug` line on target `routectl_usage::writer` --
`dropped a capability event older than the committed replay boundary` --
records a capability event the writer refused because it carries a registry
generation older than the newest committed boundary (`event_generation` /
`boundary_generation`). Only a reload boundary advances that generation, so
this line is no longer emitted either.

At boot, an acknowledged write commits a fresh boundary when the ledger's
tombstone is missing or stamped a different revision. A ledger whose newest
tombstone carries another revision (one written before the stamps were
fixed) has every verdict past it restated after a fresh tombstone, so no
verdict is dropped for its revision:

| Level | Message | Meaning |
|---|---|---|
| INFO | `capability tombstone revision differs from this boot; restating learned verdicts past a fresh tombstone` | The newest tombstone carries another revision. Every verdict past it is replayed and restated after a fresh tombstone in one atomic batch. `catalog_version` and `overlay_revision` are this boot's stamps. |
| INFO | `committed fresh capability tombstone at boot with survivor restatements` | The fresh tombstone and every restatement are durable; `restated_survivors` counts the verdicts restated. The registry is then warmed from the same rows. |
| INFO | `committed fresh capability tombstone at boot (fail-closed replay boundary)` | No usable tombstone (a cold or unreadable ledger, or none written yet): this boot's fail-closed boundary is durable. Nothing replayed. Verdicts learned this session sort after it and replay on the next boot. |
| ERROR | `capability boot tombstone NOT committed; verdicts learned this session may not survive a restart` | The fail-closed boundary write for a cold, unreadable or tombstone-less ledger failed. Boot continues (it never fails on the usage subsystem), but the consequence is named: this session's verdicts may sit before a stale boundary and be invisible to later boots. |

A reload writes no boundary and emits none of these lines.

### `invalidation` (WARN)

Historical lookup only. No longer emitted, and `rc_invalidations_total` stays 0: no catalog or
overlay change evicts a learned capability, because every verdict is
stamped with the same fixed catalog version and overlay revision. The
section is kept so a line in an older log can be looked up. It was emitted
when a catalog or overlay change across a hot reload evicted the learned
capabilities other than the envelope-field verdicts (keyed
`field:<dotted.path>`), which were carried across.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `invalidation`. |
| `catalog_changed` | bool | Whether the baked catalog version changed. |
| `overlay_changed` | bool | Whether the operator overlay revision changed. |
| `previous_catalog_version` | integer | The outgoing Router's catalog version. |
| `catalog_version` | integer | The incoming Router's catalog version. |
| `previous_overlay_revision` | integer | The outgoing Router's overlay revision. |
| `overlay_revision` | integer | The incoming Router's overlay revision. |

```
WARN routectl_router::router event=invalidation catalog_changed=true
  overlay_changed=false previous_catalog_version=7 catalog_version=8
  previous_overlay_revision=0 overlay_revision=0
  "catalog/overlay changed across reload; catalog-scoped learned capabilities
   are evicted at the replay boundary"
```

### `owner_sweep` (INFO)

Emitted on a hot reload when learned capabilities were dropped because the
provider entry their lane names was removed from `[providers]`, or now has a
`format` whose family token differs from the one the entry was written
under. A same-token change (`bedrock-invoke` to `bedrock-converse`) drops
nothing here; a new address is [`address_change`](#address_change-info). The sweep runs at the reload. Each dropped entry also
emits a DEBUG `owner_sweep` line carrying `reason` (`owner_entry_removed` or
`owner_kind_changed`), the sanitized `state_key`, and `capability_key`.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `owner_sweep`. |
| `dropped_owner` | integer | Learned entries removed because their provider entry no longer owns their lane. |

A request still holding the pre-reload router can read or write a lane after
the sweep. The registry keys each entry by the `kind` that wrote it, so such a
write lands as its own version beside the current kind's, never acts for the
current kind, and never removes or refreshes the current kind's entry; no read
or write removes anything. The stray version occupies registry capacity until
the next reload's sweep removes it, it is evicted, or a restart skips its row.

### `address_change` (INFO)

Emitted on a config reload when learned capabilities were dropped because their
provider entry got another address: another `base_url`, or another region of its
`cloud`. A change found at a start has no line of its own; the rebuild then
skips the rows, and a DEBUG line on `routectl_cli::server::ledger_reader`
carries their number as `skipped_address`. No address is logged.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `address_change`. |
| `dropped` | integer | Learned entries removed with the old address. |

### Capability warm rebuild (INFO)

Emitted once at serve bootstrap after the learned-capability registry is
warmed from the usage ledger: `warmed learned-capability registry from
usage ledger`, on target `routectl_cli::server::capability_rebuild`. The
per-verdict fields (`replayed_verified`, `replayed_negative`,
`replayed_cleared`, `cleared_noop`, `replayed_probe`) tally what replayed;
`loaded_rows` and `row_cap` report the read. When the read hits the cap
(`loaded_rows == row_cap`), a one-shot WARN precedes it on the same target:
`capability warm rebuild hit the row cap; warm state may be truncated` (see the
[catalog](#warn-and-error-catalog) for why this one stays WARN while the
calibration warm cap is DEBUG).

The skip tallies are deliberately separate, because they answer different
questions and only their combination distinguishes an empty verdict
history from a fully skipped one:

| Field | Type | Meaning |
|---|---|---|
| `skipped_unknown` | integer | Rows skipped because a persisted TOKEN (verdict / phase / source / tier / evidence class) is not one this build recognizes. |
| `skipped_revision` | integer | Always 0. No row is skipped for its stamped catalog or overlay revision: every verdict replays whatever revision it carries. Kept so the field set is unchanged. |
| `skipped_vocab` | integer | Rows skipped whole before decoding because their stored vocabulary version is unknown to this build (for example a row a newer build wrote) or a vocabulary step retires one of their tokens. Stored rows are never rewritten; a known older vocabulary is mapped forward on read. Each skip also emits a `rebuild_skip` DEBUG event with `reason` `unknown_vocab_version` or `retired_vocab_token`. |
| `skipped_lane` | integer | Rows skipped because their lane key does not parse as a learned lane (`provider_entry#upstream`), in any capability namespace: such a row names no provider entry to check ownership against. Checked before ownership and revision, so these rows count nowhere else. Each skip also emits a `rebuild_skip` DEBUG event with `reason` `unparseable_lane`. |
| `skipped_owner` | integer | Lane-keyed rows skipped because the provider entry their lane names no longer owns them: the entry is absent from the current config, it now has a different `kind` than the row recorded, or the row recorded no kind. Each skip also emits a `rebuild_skip` DEBUG event with `reason` `owner_entry_removed`, `owner_kind_changed`, or `owner_kind_unrecorded`. Rows learned at another address of the entry are skipped before this count (see `address_change`). |
| `skipped_namespace` | integer | Rows skipped because their key is one no stored row may load: an envelope-field key field repair could not have written, or `model_access`, which is kept in memory only. Each `model_access` skip also emits a `rebuild_skip` DEBUG event with `reason` `memory_only_key`. |
| `degraded_value` | integer | NOT a skip: envelope-field rows that replayed, but whose persisted value token (`upstream_token`, read only for a row whose repair transform writes a value) the strict decode refused. Each replays as a plain negative carrying no value, so pre-flight never applies it as a rewrite (`no_stored_value`). Each refusal also emits a `field_verdict_value_malformed` WARN. |

### `strip` (WARN)

Emitted once per capability-strip decision. `capability_key` names the
verdict's keys (already sorted + normalized; comma-joined at the
per-decision site, a single token at the probe-bypass site). `outcome`
is the decision token.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `strip`. |
| `state_key` | string | The target's session/target key. |
| `capability_key` | string | The normalized strip verdict key(s), comma-joined. |
| `outcome` | string | The decision token (vocabulary below). |

Filter on the `outcome` token, not on the
message:

| Token | Meaning |
|---|---|
| `applied` | The strip ran and removed the capability surface from the attempt request. |
| `noop` | The verdict named a capability the request did not carry; nothing to strip. |
| `validation_rolled_back` | The strip created a post-strip hazard; the request was restored byte-for-byte and the attempt routes away. |
| `probe_bypassed` | A strip-eligible feature was admitted for re-probe, so it was intentionally NOT stripped (emitted at the verdict site). |

A `disabled` kill switch (empty strip verdict) emits NO `strip` event --
the verdict is skipped entirely, so there is no per-decision context to
name.

Why `applied` stays WARN although it repeats on every matching request once a
negative is acting: unlike the fixed wire translations at DEBUG, the strip is
driven by LEARNED state, and it removes a capability the client asked for. A
mislearned negative silently degrades every request it touches, and this line
is the only per-request record that it is happening. The operator action is to
check `capability_key` on `state_key` and run `routectl capability purge` if
the negative is wrong. The volume is bounded by the number of acting
negatives, and `rc_strip_total` on the DEBUG metrics snapshot carries the rate.

```
WARN routectl_router::router::feature_filter event=strip state_key=nick
  capability_key=advisor outcome=applied "capability_strip_decision"
```

### `suppression` (WARN)

Two variants, each emitted once per request (deduped):

- An operator `force_supported` override is contradicted: the masked
  capability was still rejected upstream. Message `force_supported override
  contradicted: masked capability still rejected upstream`.
- A rejection that names a capability was not learned, because an acting
  negative for the same capability had already been observed on an earlier
  target of the same request. Message `f2 feature-naming negative
  suppressed: same-chain f1 already observed for this capability`. It is
  deduped on the capability alone, so several targets produce one line.

| Field | Type | Meaning |
|---|---|---|
| `event` | string | Always `suppression`. |
| `state_key` | string | The target's session/target key. |
| `capability_key` | string | The normalized capability token: the one the operator forced on, or the one that was not learned. |
| `phase` | string | Second variant only: always `f2`. |

```
WARN routectl_router::router::capability_learn event=suppression state_key=m1
  capability_key=unsupported_parameter
  "force_supported override contradicted: masked capability still rejected upstream"

WARN routectl_router::router::capability_learn event=suppression state_key=m1
  capability_key=structured_output phase=f2
  "f2 feature-naming negative suppressed: same-chain f1 already observed for this capability"
```

## Quota reading INFO lines

Two INFO lines explain how routectl treated an account usage reading. Neither
is a fault, so neither is in the WARN and ERROR catalog.

| Level | Target | Message prefix | Meaning |
|---|---|---|---|
| INFO | `routectl_router::quota::model_scope` | `placement_scope_ignored` (`scope`; once per scope tag per process, at most 64 tags) | A usage window carried a scope routectl does not map to a model family (message: "a usage window with an unrecognized scope does not count for placement"). The window is still listed on `/status/accounts`; placement ignores it. Expected for Codex extra limits (`codex_<limit>`); a new Anthropic scope is worth a bug report so it can be mapped. |
| INFO | `routectl_router::quota::store` | `quota_correction_confirmed` (`seat`, `window_secs`, `scope` (empty for an account-wide window), `old_used`, `new_used`) | Three consecutive agreeing lower readings replaced a stored window that was still running (message: "consecutive lower quota readings replaced the stored window"). Expected after a vendor resets or recomputes a window early; frequent lines for one seat mean its sources disagree: file a bug. |
| INFO | `routectl_router::quota::store` | `usage_body_member_skipped` (`vendor` (`anthropic`), `member`, `members`, `members_omitted`; once per logged member name and inner list per process, at most 32) | An Anthropic usage answer carried a `seven_day_<something>` object with neither `utilization` nor `resets_at`, and the poll skipped it as not being a usage window (message: "a usage body member is not a window and was skipped"). `member` is that member's name; `members` is its own member names, each with its JSON type (`object`, `array`, `string`, `number`, `boolean`, `null`), as `name:type` joined by `,` in sorted name order, and `members_omitted` counts the names left out. Names follow the `quota_observation_rejected` rule: only `A-Z`, `a-z`, `0-9`, `_` and `-` are kept, every other character is written `?`, a name over 64 characters is cut to 64 and followed by `~`, and at most 32 names are listed. No value from the answer is ever logged. A line is written the first time its key is skipped. The key is what the line shows: the sanitized, cut `member` together with `members` and `members_omitted`. So the same name skipped later with different inner members (for example `seven_day_opus` first as an empty object, later with `reset:string,used_pct:number`) logs again, while two names that sanitize or cut to the same text with the same inner members share one line. At most 32 keys are remembered; the first new key after that writes `usage_body_member_skipped_log_full` instead, and later new keys are neither remembered nor logged until restart. Expected for a report that is not a window. If `members` looks like a renamed window (a percent and a reset under other names, for example `seven_day_opus` with `reset:string,used_pct:number`), that window is no longer read: its last stored reading keeps binding until it resets or three complete reports in a row have left it out, and then it is dropped. File a bug quoting the line. |
| INFO | `routectl_router::quota::store` | `usage_body_member_skipped_log_full` (`cap`; once per process) | The `usage_body_member_skipped` lines have reached their cap of `cap` distinct keys (message: "the skipped usage body member log is full; later skipped members are not logged"). From here until restart, a skipped member not already logged writes nothing, so the absence of skip lines no longer means nothing was skipped. Expected only for a vendor answer whose skipped member names or shapes keep changing; worth a bug report quoting the earlier skip lines. |

## Bedrock Converse unknown model vendor INFO

A `bedrock-converse` provider whose `model` is an ARN that names no vendor
(an application inference profile, or a provisioned, custom or imported
model) cannot tell whether the model behind it is Claude, so it forwards
every Anthropic-shaped request field as sent instead of withholding the ones
a non-Claude model would refuse. Each configured model says so once, on its
first request, and again after a config reload, which rebuilds it. It is not
a fault, so it is not in the WARN and ERROR catalog. A `bedrock-invoke` provider never logs it.

| Level | Target | Message prefix | Meaning |
|---|---|---|---|
| INFO | `routectl_providers::bedrock` | `converse cannot prove the model vendor; forwarding request fields unjudged` (`provider`, `resource_type`, `family=unknown`, `members=forwarded_unjudged`; once per configured model on its first request, and again after a config reload) | `provider` is the config entry and `resource_type` the ARN's resource type (for example `application-inference-profile`), or `unparsed` when the ARN has no readable type. The full ARN is never logged: it carries the AWS account number. No request content appears. A plain model id or a `foundation-model` ARN names the vendor, so a provider configured with one never logs this. |

## WARN and ERROR catalog

Every class of line that this version can log at WARN or ERROR, grouped by
crate, with the reason it is actionable and what to do. INFO lines are not
listed here. A WARN or ERROR that an older version logged and this one
cannot is in [Lines no longer emitted](#lines-no-longer-emitted), so a line
from an older log can still be looked up. A row is a CLASS: one row can
cover several call sites that share a target, a message shape, and a remedy,
and `{a,b}` in a target lists sibling modules. Messages are prefixes -- grep
on them, or on the `event` field where one exists. Event details for
the capability and probe lines are in the sections above; this table is the
operator index.

Repeat behavior is noted where the line is latched, sampled, or aggregated
(see [Level policy](#level-policy)). An unmarked row fires once per occurrence.

### routectl-cli: request handling, ingress, MITM proxy

| Level | Target | Message prefix | Why actionable / operator action |
|---|---|---|---|
| WARN | `routectl_cli::handlers::ingress_handle` | `upstream error sanitized in HTTP response`; fields `provider`, `status`, `upstream_type`, and `error` only when the provider could not be reached; `reason` for a refused first chunk of a stream and for the two whole-reply cases under [Why a reply was refused](#why-a-reply-was-refused), and `kind` in place of the first three where a first chunk could not be read | The upstream refused the request, and its verdict was relayed to the client and recorded on the usage row; or, with `status=0`, it gave no usable answer. `reason` says what was wrong with a reply routectl refused ([Why a reply was refused](#why-a-reply-was-refused)). `error` says [which address could not be reached and why](#the-address-of-a-provider-that-cannot-be-reached); for a token count, or a request with fallback off, this is the only line at the default level that does. If one provider or status repeats, check that provider's credential, quota, or reachability. |
| WARN | `routectl_cli::handlers::ingress_handle` | `upstream stream error -- emitting terminal error event` | An upstream stream failed after the response head (overload and the like); the client got a terminal error event. `kind` says how it failed and `reason` what was wrong with a chunk routectl refused ([Why a reply was refused](#why-a-reply-was-refused)): for `rejected_chunk`, file a bug with `reason`; otherwise, if one provider repeats, check its status and capacity. |
| ERROR | `routectl_cli::handlers::ingress_handle` | `{auth,config,internal,I/O,JSON} error suppressed in HTTP response` | A routectl-side failure was hidden from the client behind a generic error. Auth: re-login or fix the provider credential. Config: fix config.toml per the error. I/O: check the disk or filesystem. Internal or JSON: file a bug with the `request_id`. |
| WARN | `routectl_cli::handlers::ingress_handle` | `credential error suppressed in HTTP response` (every request while the condition lasts); fields `error`, `reason` (`credential-expired` / `credential-invalid`), `parked_until_ms` | routectl already knows the credential is unusable and the request failed on that: an OAuth login can no longer refresh, or every account the request could use is parked after a credential rejection. The client gets a fixed message with the `reason` token, ending with ``run `routectl doctor` to see why``. Log in again or fix the credential; the `seat credential rejected; parking the seat` WARN names the account. |
| ERROR / WARN | `routectl_cli::handlers::ingress_handle` | `request normalization failed; suppressed`, `response normalization failed; suppressed`, `unknown provider suppressed in HTTP response` (ERROR); `capability not implemented; suppressed`, `local refusal before egress sanitized` (WARN) | Normalization failures are translation bugs or an upstream shape routectl does not know: file a bug with `detail`. A refused reply that another target answered is not here but in the WARN `fallback to next`. `response normalization failed` is also logged for a cut or invalid reply from the provider, so it is not always a bug to report: if one provider repeats, check its status first. Unknown provider: routing names an unconfigured provider, fix the config. Capability or local refusal: the request has no legal shape on that egress, route the alias or client to a capable provider; `rc_request_refused_local_total{lane,reason}` and the `wire_check.local_refusals` rows in `/status/health` name the refusing lane and reason. |
| ERROR | `routectl_cli::handlers::ingress_handle` | `ingress chunk render failed` | An ingress renderer bug ended a stream with a terminal error: file a bug. |
| WARN | `routectl_cli::handlers::control` | `capability purge refused ...`, `capability purge superseded ...`, `capability purge could not persist its clear ...` | The purge did not happen. A non-loopback caller or a foreign authority means the control route is exposed or a browser page reached it: check the listen address and find the caller. Busy, stale registry, shutting down, or superseded: retry. Could not persist: check usage-writer health (`outcome`). |
| ERROR / WARN | `routectl_cli::handlers::usage_capture` | `capability events carried no registry generation` (ERROR); `cache_auto_outcome` (WARN, at most once per 24 hours for each provider and model) | ERROR: an internal invariant broke and capability learning for that request is lost; file a bug. WARN: 20 requests within an hour wrote a cache entry through an auto-emitted breakpoint and read none; `unread_writes` and `unread_tokens` say how large it is. The `cache_auto_outcome` section says which setting stops which marker. |
| WARN | `routectl_cli::handlers::pure_proxy_metrics` | `forwarded-mode ingress request rejected at admission` | A forwarded client failed admission: check its credentials or session per `reason`. |
| WARN | `routectl_cli::handlers::models` | `the upstream did not return its model list for a forwarded /v1/models request; serving the local model list`; field `status` | The upstream answered the forwarded list request with `status`, not a 2xx, so the client got routectl's local aliases and models instead. 401 or 403: log in again in the client. If a 5xx repeats, check the upstream's status. An upstream that could not be reached logs `upstream unreachable` instead and also leaves the client with the local list. |
| WARN | `routectl_cli::handlers::models` | `failed to build the forwarded /v1/models proxy client` (once) | The TLS backend is unavailable, so forwarded `/v1/models` serves the local list until it is fixed. |
| WARN | `routectl_cli::ingress{::session_key,::anthropic::parse,::openai_responses::parse}` | malformed or conflicting client input dropped, replaced, or saturated (e.g. `inbound session key mismatch between header and body`, `anthropic-beta header is not valid UTF-8`, `unrecognized thinking.type`, `input_image block has neither image_url nor file_id`) | Client intent was lost or overridden before routing. Fix the client named by the request; the message names the field. `unrecognized thinking.type` is narrower: canonical reasoning cannot represent the type, so the native object is kept only for Anthropic-shape forwarding (anthropic-api and both Bedrock shapes send it as written); a cross-dialect egress loses it and counts that as the `thinking_type_unrepresentable` drop class instead of logging again. |
| WARN | `routectl_cli::ingress` | `ingress: anthropic-beta values contain a byte outside visible ASCII; dropping` (at most once per request); fields `dialect` (`anthropic` / `openai`), `dropped`, `value_len_max` | The client sent `anthropic-beta` flags holding a space, a control byte or a non-ASCII byte. Those flags were not forwarded; the rest were. The line carries the count and the longest dropped length, never the values. Fix the client's `anthropic-beta` header or body value. |
| WARN | `routectl_cli::ingress::openai_responses::parse` | `store=true ignored (routectl is stateless ...` (once per process) | routectl does not store responses for retrieval by id. Disable `store` in the client if it expects to fetch responses later. |
| WARN / ERROR | `routectl_cli::ingress::{anthropic,openai_responses}::stream` | upstream stream protocol violations dropped (`dropping chunk ...`, `dropping second finish_reason`, opaque block start/delta/stop without a matching start, `tool_call index exceeds cap`) (WARN); `anthropic ingress: unknown OpaqueSseEvent variant; skipping` (WARN); `failed to serialize SSE event` (ERROR) | Protocol-violation WARN: the upstream broke its stream protocol and content was dropped from the client; report it with the provider if it recurs. Unknown `OpaqueSseEvent` variant: the ingress renderer does not yet handle an event this build can produce, and that event was skipped; file a bug. ERROR: a serializer bug; file it. |
| WARN / ERROR | `routectl_cli::proxy::ca` | `MITM cert ... regenerating` (WARN); `failed to generate the MITM CA and leaf certificate` (ERROR) | WARN: the CA was regenerated, so every MITM client must re-trust the new CA. ERROR: the MITM proxy cannot start; fix the cert directory permissions or disk. |
| WARN / ERROR | `routectl_cli::proxy::{forward,listener,mitm,split,metrics}` | forwarding, tunnel, and handshake faults (`upstream unreachable`, `blind-tunnel target unreachable`, `MITM TLS handshake failed`, `rejecting malformed CONNECT request`, ...) (WARN); semaphore invariants and `MITM const inference path returned 404` (ERROR); `repeated MITM TLS handshake failures` (ERROR, every Nth); `unrecognized proxy request path` (WARN, deduped). `method` is one of the usual HTTP methods, or `other` | Network faults: check DNS and reachability of the target; `upstream unreachable` gives [the address and the reason](#the-address-of-a-provider-that-cannot-be-reached) in `error`. Handshake failures: install the CA in the client trust store, fix a host mismatch, or find the scanning peer. Semaphore or path-table ERRORs: an internal invariant broke; restart and file a bug. Unknown path: check whether routectl needs to handle it. |
| WARN | `routectl_cli::proxy::metrics` | `the vendor refused a request the proxy passed on (the count includes this one and any since the last line for this method, path class and status)`, at most once per 24 hours for each method, path class and status; fields `method`, `url`, `path_class`, `status`, `refused_since_last_line` | The vendor answered 4xx or 5xx to client traffic that routectl does not serve itself (everything but `/v1/messages`, `/v1/messages/count_tokens` and `/v1/models`), and the client got that answer. 401 or 403: log in again in the client. If a 5xx goes on, check the vendor's status. The first refusal for a method, path class and status is logged at once, with `refused_since_last_line=1`. After that, the first refusal that comes 24 hours or more after the last line is logged, and `refused_since_last_line` counts it and every one after that last line. Refusals after the last line are reported only if another one comes once the 24 hours are over: no line is written on a timer, so a refusal that stops leaves the last ones unreported. Different paths of one class share a line and a count, and `url` is the address and path of the one refusal that the line was written for, by [the rule for addresses](#the-address-of-a-provider-that-cannot-be-reached): a path can hold an id, such as a session id, and it is shown. `method` is `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS` or `other`; `path_class` is `control_plane` for the paths routectl knows and `unknown` for any other. The query, headers and body are never on the line. A 1xx or 3xx is not a refusal, and the proxy passes a WebSocket handshake on as a plain request, so its refusal is logged like any other. The counts are kept in memory and a restart loses them. On Linux, time the machine spends suspended does not count toward the 24 hours. |
| WARN | `routectl_cli::proxy::metrics` | `the proxy's store of vendor refusals is full: a new combination of method, path class and status is not logged, the stored ones still are` (once per process); field `cap` | The vendor has refused requests in `cap` (1024) different combinations since the start. Those go on being counted and logged as above; a refusal in any other combination is neither logged nor counted until routectl restarts. |

### routectl-cli: daemon, reload, commands

| Level | Target | Message prefix | Why actionable / operator action |
|---|---|---|---|
| WARN | `routectl_cli::server::auth` | `listener auth rejected` | A client sent no token or a wrong one: fix that client's key. Repeated rejections from unknown sources mean the listener is exposed. |
| WARN | `routectl_cli::server::{calibration_rebuild,ledger_reader,capability_rebuild}` | `usage ledger read failed during ... startup warm`, `usage ledger not readable during capability startup warm`, `capability event ... read failed after the boundary read` | The usage DB could not be read at boot, so the store starts cold or empty: check the DB file's permissions and integrity (`failure_class` / `reason`). |
| WARN | `routectl_cli::server::capability_rebuild` | `capability warm rebuild hit the row cap; warm state may be truncated` (once per boot) | The boot replay read only the newest 5000 capability-ledger rows past the replay boundary. Older verdicts were not replayed, and a lost learned NEGATIVE is re-learned only by failing real requests again. Action: shorten the usage `retention_days` (it prunes the capability ledger too) or accept the truncated replay. This differs from the calibration warm cap, which is DEBUG: that store keeps only a short recent window anyway, so a cap there only shortens the warm window and drops nothing an operator would act on. |
| ERROR | `routectl_cli::server::capability_rebuild` | `capability event slice unreadable after the boundary read`, `capability boot boundary NOT committed`, `capability boot tombstone NOT committed` | A boot-time ledger write or read failed: verdicts learned this session may not survive a restart, or the registry starts empty. Check usage DB writes and disk space. |
| WARN | `routectl_cli::server::cc_pin_drift` | `client self-reports a Claude Code version this build does not mint` (once per version); `Claude Code version dedup set reached its cap` (once) | The outbound fingerprint no longer matches the client: upgrade routectl. A full dedup set means many distinct versions; check for odd user agents. |
| WARN | `routectl_cli::server::config_load` | `config reload failed; keeping previous config`, `config file is group/world-readable and carries secrets` | Fix config.toml per the redacted error (`routectl config check`); `chmod 600` the config file. |
| WARN / ERROR | `routectl_cli::server::file_watch` | `watch target has no parent directory`, `failed to install fs watch on parent directory`, `watched file was removed`, `reload coordinator channel closed` (WARN); `fs watcher backend error` (ERROR) | Hot reload for that file is off or degraded: raise inotify limits or reload with SIGHUP. A removed file should be restored (in-memory state is kept). A closed coordinator outside shutdown means the reload pipeline is dead: restart. |
| WARN | `routectl_cli::server` | `WARNING: routectl bound to {host}, exposing your local LLM credentials` | The listener is reachable beyond loopback: bind to loopback unless public exposure is intended and token-protected. |
| ERROR | `routectl_cli::server::{purge_settlement,serve}` | `capability purge settlements did not finish before the shutdown deadline`, `a capability purge settlement did not complete ...`, `a capability purge settlement could not be accounted for` | The registry and ledger may disagree for a purged key; the daemon stops on purpose in the terminal cases. Check usage DB health, restart, and re-check the purged keys. |
| WARN | `routectl_cli::server::reload` | `file-watch init failed`, `failed to install SIGHUP handler`, `activation inventory: no OAuth credential store available to probe`, `activation inventory: alias-referenced provider entries have no usable credential`, `credentials reload failed` (`file`, the name without its folder; `error`, the class of the failure), `credentials reload needed a router rebuild, but it failed` (`seat_set_changed`), `config reload failed: ...` (the loader one carries `is_panic` / `is_cancelled`), `config reload swapped routing state, but the listed fields require a daemon restart ...` | A reload path is off or a reload was rejected and the previous state kept. Fix the named config or credentials (`routectl doctor` shows why the file is refused; the last rejected reload is shown on `/status/doctor` and the dashboard), set HOME/XDG for OAuth providers, restart for `restart_required` fields, and file a bug for a panicked loader (`is_panic=true`; a cancelled loader is the runtime shutting down). |
| WARN | `routectl_cli::server::reload_shutdown` | `reload task join failed during shutdown` (`event=reload_task_join_failed`), `reload task did not stop within deadline` (`event=reload_task_deadline_exceeded`, field `deadline_secs`) | A reload task panicked or hung at shutdown: file a bug with the preceding lines; check the usage DB if it recurs. Match on the `event` field, not the message. |
| ERROR | `routectl_cli::server::seat_driver` | `{job} seat driver stopped before shutdown; the job no longer runs in the background`; fields `job`, `exit` | A background seat job's loop ended while the daemon kept serving; `job` names it (`refresh`: managed logins are no longer refreshed in the background, though seats still refresh on demand when a request uses them; `usage_poll`: idle seats are no longer polled for usage, so they get a reading only from response headers, and `/status/health` shows `usage_poll_driver.running` false). Restart the daemon to restore the job, and file a bug with the preceding lines. Match on the `job` field, not the message. |
| ERROR | `routectl_cli::server::usage_poll` | `usage poll client could not be built; the background usage poll does not run`; fields `job` (`usage_poll`), `error`. `a usage poll already runs for this daemon; the second one is not started`; field `job` (`usage_poll`) | Client: at startup no TLS client could be built for the usage endpoints. The daemon serves without the poll, and `usage_poll_driver.running` stays false. Restart; file a bug if it recurs. Second poll: a code fault; the first poll keeps running and nothing is polled twice. File a bug with the preceding lines. |
| WARN | `routectl_cli::server::router_build` | `codex identity warning`, `cloud-code host warning`, `cloud-code model warning`, `auth-reserved header warning`, `payload_extras warning` (once per finding at serve startup and at each accepted config reload; a credentials seat-change rebuild repeats none) | A config advisory: adjust or remove the named knob, or accept it. `auth-reserved header warning`: a `[models.X] header_extras` key (`authorization`, `x-api-key`, `anthropic-version`) is dropped from every request; remove it and put credentials in the provider's `credential` / `auth`. `payload_extras warning`: `parallel_tool_calls` in the `payload_extras` of the named `[providers.X]` or `[models.X]` entry is not `true` or `false`; the line gives the kind of value, never the value. |
| WARN | `routectl_cli::server::secrets` | `OAuth credentials store unavailable ...`, `OAuth credentials store could not be constructed` | `oauth://` references will fail: set HOME/XDG, or fix the credentials directory per `error`. |
| ERROR / WARN | `routectl_cli::server::serve` | `MITM proxy failed to start`, `usage writer drain task failed`, `usage writer panicked while draining` (ERROR); `graceful drain deadline elapsed`, `failed to install SIGTERM handler`, `failed to install SIGINT handler`, `failed to install Ctrl-C handler` (Windows), `usage writer stopped at its drain deadline; queued rows were abandoned` (field `abandoned`), `usage writer stopped at its drain deadline; queued rows may be lost` (WARN) | MITM down: fix its port or cert per `error`, restart. Drain task failed or writer panicked: queued usage rows may be lost; file a bug. Writer drain deadline: `abandoned` writer messages were lost (a batch or an account-readings message counts once), or with `may be lost` an unknown number; see the `routectl_usage::writer` deadline line just before it. When nothing was queued and the writer held no unwritten message at the deadline this line is INFO, `usage writer stopped at its drain deadline; no queued rows were lost`. Drain deadline: in-flight requests were cut, or a stored login was still being renewed (the next line then names it); recurring means stuck requests or a token endpoint that does not answer. No SIGTERM, SIGINT or Ctrl-C handler: a graceful stop by that signal is unavailable. |
| WARN | `routectl::status::gate` | `rejected a request with a disallowed authority claim`, `status surface overloaded; shed a request` (both sampled) | A foreign `Host` on `/status*` (`surface="status"`) suggests DNS rebinding: find the page polling it. On `/v1/*` (`surface="ingress"`, no listener token) it is either a web page doing the same or a harness that reaches routectl through another host name: point that harness at `127.0.0.1`, `localhost` or `[::1]`, or set `[server.auth].tokens`. Shedding means a poller is hammering `/status`: slow it down. |
| WARN | `routectl::status` | `status panel became unavailable` (on the edge only; fields `panel`, `code`) | A `/status` panel stopped serving data because its source is degraded: `code` is `db_busy` (another process holds the usage DB, or on `status_query` / `status_query_series` another query is still reading it), `db_unavailable` (the usage DB is unreadable, or the panel build failed), `query_timeout` (the read outran its deadline: narrow the window), `schema_mismatch` (the usage DB was written by a different routectl version: run the matching binary, or restore the copy made before the upgrade as [Restoring the usage database](CONFIGURATION.md#restoring-the-usage-database) describes), `config_unavailable` or `doctor_unavailable` (check `routectl config check` and `routectl doctor`). Logged once when the panel turns unavailable, never per poll; `no_data` and `no_config_path` (nothing recorded yet, no config file bound) and the return to available log at DEBUG. |
| WARN | `routectl_cli::local_time` | `local time zone could not be loaded; local usage windows and timestamps use UTC` (once per command or status request) | The `TZ` value or `/etc/localtime` could not be read (`reason`: `tz_unreadable`, `tz_not_utf8`, `localtime_unreadable`). `routectl usage` windows, `/status/usage`, `/status/query` and `/status/doctor` count local days in UTC until it is fixed. Set `TZ` to a zone name such as `Europe/Berlin` or fix the `/etc/localtime` link. |
| WARN | `routectl_cli::commands::prices` | `price table written but its directory fsync failed; the write may not survive a crash`; field `io_error` | `routectl prices refresh` replaced `prices.json`, but the config folder could not be flushed to disk, so a crash right after may lose the new file. Check the filesystem that holds the config folder, then run `routectl prices refresh` again. |

### routectl-providers

The rows that name Gemini describe a provider that is under development,
not ready to use.

| Level | Target | Message prefix | Why actionable / operator action |
|---|---|---|---|
| WARN | `routectl_providers::mantle` | `mantle credential resolution failed` | Fix the AWS credential source named in `error` (expired SSO, missing profile, instance role). |
| WARN | `routectl_providers::upstream_log` | `upstream auth failed`, `upstream error` (not for the 429 of a client request, which the router reports; see `routectl_router::router::dispatch_loop` below) | Auth: re-login or rotate the credential for `provider` (the `auth_kind` log field names the provider's wire auth form). Other: read `status` and `body_excerpt` -- an outage, a quota, or a body shape the upstream rejects (file a bug for a 400). |
| WARN | `routectl_providers::http_client` | `upstream response body exceeded cap; truncated`, `skipping malformed header name/value`, `ignoring auth-reserved header from header_extras` | Oversized body: check `provider` for a runaway response. Header lines: fix `header_extras` in config; configure auth on the provider instead. |
| WARN | `routectl_providers::{tool_calls,anthropic_api::messages}` | `tool_call.arguments not valid JSON; wrapping under _arguments` | The client sent malformed tool arguments; the upstream will likely reject them. Inspect the client. |
| WARN | `routectl_providers::anthropic_api::parts` | `empty image_url.url`, `data: URI with empty base64 payload`, `data: URI with non-allowlisted media_type` | The request will 400: fix the client's image upload. |
| WARN | `routectl_providers::anthropic_api` | `anthropic-api stream: upstream closed before message_stop`, `failed to read upstream error body` | The upstream truncated the stream or the error body: check upstream health and any proxy timeouts between routectl and the upstream. |
| WARN | `routectl_providers::anthropic_api::tools` | `Responses hosted-MCP tool withheld`, `Responses hosted web search tool withheld`, `tool that is no function withheld`, `tool_choice with type="function" but missing name` | The MCP tool cannot run on this lane: route that client to a Responses-capable provider. The web search line means the turn ran without web search (anthropic-api, Bedrock Invoke, and Bedrock Converse for a request whose builtins ride its field bag); it names counts only. The line about a tool that is no function means a Chat or Responses client declared or chose a tool such as `file_search`, `local_shell` or `bash_20250124` that only an Anthropic client's request carries to Claude (anthropic-api and Bedrock Invoke); it names counts only, at most once per request and not for a background probe: to use such a tool, route the request to an `openai-responses` provider that is not on Bedrock Mantle. A malformed `tool_choice` will 400: fix the client. |
| WARN | `routectl_providers::anthropic_api::{cloak,cloak::identity}` | `cloak system relocation refused; failing the request`, `cloak system relocation: dropping client system blocks a user turn cannot carry` | Client system content was refused or lost under cloak: review the cloak config (`strict_mode`) and the client shape. |
| WARN | `routectl_providers::anthropic_api::client` | `anthropic-api oauth 4xx beta decision context` (status 400 only), `anthropic-api 4xx on a body carrying mid-conversation system ...` (any 4xx but 429), `anthropic subscription billing flipped to overage` (on transition) | The 4xx companions say which beta or which system turn the upstream rejected: adjust the alias or model. Overage: the seat is now billed as overage; rebalance or pause it. |
| WARN | `routectl_providers::reply_read` | `upstream stream event has a wrong member; what it held may be lost` (fields `provider`, `event_type`, `reason`) | The provider changed the shape of a reply, and the client got the reply without that part. See [Why part of a reply was lost](#why-part-of-a-reply-was-lost); report the `reason`. |
| WARN | `routectl_providers::anthropic_api::{sse_unknown,sse_opaque}` | `anthropic SSE: content-block index mismatch ...`, `... opaque-capture cap exceeded ...` (block and stream), `anthropic SSE: carried event over the opaque-capture caps; ending the stream` (target `routectl_providers::anthropic_api::sse_carriage`), `failed to re-serialize opaque ...` | Index mismatch: an upstream protocol violation, report it with the provider. Cap exceeded: forward-compat content past the cap is lost to the client; check for runaway server-tool output. Carried event over the caps: the stream ended with an error for the same reason. Re-serialize: file a bug. |
| WARN | `routectl_providers::anthropic_api::output_schema` | `output_config.format.schema carries an additionalProperties value other than false ...` | The upstream will reject the caller's schema: fix it at the logged `paths`. |
| WARN / ERROR | `routectl_providers::anthropic_api::context_management` | `thinking-cache entry exceeds per-entry byte cap` (WARN); `thinking cache RwLock poisoned; recovered` (ERROR) | WARN: the next turn misses the thinking cache; the 1 MiB entry cap is fixed, so the request completes without the cached thinking. ERROR: a thread panicked holding the lock; find the earlier panic and file a bug. |
| WARN | `routectl_providers::anthropic_api::messages` | `cannot translate OpenAI file part ...`, `skipping Thinking blocks on replay: signature missing`, `skipping reasoning blocks on replay: format is not anthropic-claude-v1`, `assistant content assembled empty ...` | File part: expect a 400, the client must send a base64 PDF. Replay skips: reasoning was lost on replay; pin the session to one provider family if it matters. Empty assistant content: a predicate drifted, file a bug. |
| WARN | `routectl_providers::anthropic_api::request` | `response_format ... dropping structured-output directive` (five shapes) | Structured output was silently lost: fix the client's `response_format`. |
| WARN | `routectl_providers::bedrock` | `bedrock upstream auth rejected`, `bedrock IAM access denied`, `bedrock validation error`, `bedrock upstream 5xx`, `bedrock upstream error` (not for the 429 of a client request, which the router reports; see `routectl_router::router::dispatch_loop` below), `failed to read upstream error body`, `bedrock upstream error-type header unusable` | Auth: rotate the AWS credential or bearer key. IAM: grant the logged `action`. Validation: fix the model id or region, or report the field. 5xx / other: check AWS health. Header unusable: a proxy is garbling `x-amzn-errortype`, so capability learning cannot attribute 400s. |
| WARN | `routectl_providers::bedrock::invoke` | `bedrock-invoke 4xx on a body carrying mid-conversation system turns: ...` (any 4xx but 429; fields `status`, `system_role_turn_count`, `has_mid_conversation_system_beta`) | The Invoke twin of the anthropic-api companion above: it says the upstream rejected a body with system turns forwarded in place. Check that each system turn precedes an assistant turn or ends the array, and that the model takes mid-conversation system turns, or route that client elsewhere. |
| WARN | `routectl_providers::bedrock::{frame,eventstream}` | `bedrock in-stream auth/permission exception`, `... frame decode failed`, `bedrock chunk payload ...; skipping`, `bedrock invoke stream: upstream closed before message_stop` (with `had_output`; the stream then ends with an error) | Credentials or IAM were revoked mid-stream, the stream framing is corrupt (check proxies; file a bug with the WARN's `prelude_hex` and `frame_len` if it recurs; a frame split after its prelude carries `prelude_staged=true` instead, and its bytes only at TRACE), or the upstream truncated the stream (check upstream health and proxy timeouts). |
| WARN | `routectl_providers::bedrock::auth` | `bedrock credential resolution failed` | Fix the named AWS profile or provide credentials to the default chain (env, SSO login, instance role). |
| ERROR | `routectl_providers::bedrock::signing` | `bedrock auth failed` (by `failure_kind`) | The request could not be signed. Invalid bearer or non-ASCII header: re-enter the key or fix the header. Credentials unavailable: refresh them. The remaining kinds are internal invariants: file a bug. |
| WARN | `routectl_providers::bedrock::{invoke,converse::extras}` | `... top-level cache_control dropped ...`, `top-level cache_control on Converse path does not produce ...` | The caller's caching request cannot be honored, so expect uncached cost: send per-block markers, or use the Invoke shape for cache-sensitive traffic. |
| WARN | `routectl_providers::bedrock::converse::tools` | `dropping a non-Anthropic tool kind on Converse egress ...`, `tool_choice ...; dropping ...`, `dropping a forcing tool_choice on Converse egress ...` | A Chat or Responses client's non-function tool, or any builtin on a non-Claude model, is unavailable on Converse (route that traffic to a provider that takes it), or the client sent a malformed `tool_choice` (fix the client). A forcing `tool_choice` on a request whose only tools are Anthropic-defined ones in the field bag is not sent, since `toolConfig` ships no tool for it to force (the model decides whether to call one). Anthropic-defined tools from an Anthropic client reach a Claude model in the field bag and log nothing. |
| WARN | `routectl_providers::bedrock::converse::{eventstream,response}` | `converse: model selected the reserved history-compat dummy ...` (once per response), `stream ended after messageStop without metadata ...`, `bedrock converse stream: upstream closed before messageStop` (with `had_output`; the stream then ends with an error) | Dummy tool: the client receives a call to a tool it never offered; offer real tools on such transcripts or route elsewhere. No metadata: usage for that request is lost; file a bug if it recurs. No messageStop: the upstream truncated the stream; check upstream health and proxy timeouts. |
| WARN | `routectl_providers::bedrock::converse::messages` | `dropping file part ...`, `dropping ... image ...`, `dropping ... document ...`, `dropping unrecognized citations value ...` | The model never sees that content: send base64 PDFs, images, and documents in a supported type, or route to a provider that accepts the source. |
| WARN | `routectl_providers::{gemini,gemini::cloudcode,openai_compat,openai_responses}` | `failed to read upstream error body` | The transport failed mid error body and only the status was reported: check the network path to the upstream. |
| WARN | `routectl_providers::gemini` | `gemini: upstream rejected the configured cloud project id`, `gemini: persisting the configured cloud project id failed`, `gemini: cloud project cache clear failed` | Fix `cloud_project_id` on the provider; the project id is stored with the login, so check that `credentials.json` can be read and written. |
| WARN | `routectl_providers::{gemini::sse,openai_compat,openai_responses}` | `gemini: stream ended without a finishReason` (`had_cached_usage` says whether usage had arrived; the stream then ends with an error), `openai-compat stream closed ...` (a text truncation carries `had_output` and the stream then ends with an error), `openai-responses stream: upstream closed before a terminal ...`, `openai-responses non-success terminal event`, `openai-responses: stream broke off after an error event` (`error` is the transport or decode error; the request ends with the upstream's own error instead) | The response may be truncated or failed upstream: check upstream health, quota, and proxy timeouts. |
| WARN | `routectl_providers::withheld_capability` | `freeform tool, choice or past call left out` | The client declared, chose or had called a freeform tool (`type: "custom"`), and an openai-compat, anthropic-api, Bedrock Invoke, Bedrock Converse or Gemini target has no form for it. The fields `tools`, `tool_choice` and `past_items` say which; no name or content is logged. One line per attempt, none for a background probe, and none for a tool the client forbade calling with `none`. Route that client to a provider that speaks its own format. Exception: a Chat client's `tool_choice` in the freeform form logs this line on openai-compat too, with `tool_choice` true, although the tool itself is sent; there is nothing to reroute. |
| WARN | `routectl_providers::gemini::request` | image, file, and document content dropped; tool def or `tool_choice` dropped; `response_format` dropped; `gemini: dropping an unrecognized reasoning effort token`; `gemini: caller schema exceeds the cleaning ceiling; refusing ...`; `gemini: could not recover tool name for functionResponse`; `gemini: payload_extras attempted to override ...` | Client content or intent was lost or the request refused: send base64 media, offer function tools, fix the client's effort or schema, fix the transcript's tool history, or remove the managed key from `payload_extras`. |
| WARN | `routectl_providers::openai_compat::wire_lift` | `openai-compat egress: dropping unrepresentable shape`, `... tool_choice ...`, `... output format ...` | The named content never reaches the model: route to a capable provider or fix the client. |
| WARN | `routectl_providers::openai_compat::request` | `openai-compat egress: assistant reasoning_content stripped ...`, `extras attempted to override routectl-managed key ...` | If the upstream 400s on echo-back, set `history_reasoning = "preserve"` on the model (`[models.<name>]`). Remove the managed key from `payload_extras`. |
| WARN | `routectl_providers::openai_responses::sse` | `openai-responses: stream event does not fit the items the stream opened` (`event=late_content_never_opened`, `text_delta_without_open_item` or `done_event_names_other_call`; fields `provider`, `model`, `event_type`) | The upstream sent a stream routectl does not know. See [Responses stream events that fit no open item](#responses-stream-events-that-fit-no-open-item). |
| WARN | `routectl_providers::openai_responses::{extras,tools}` | `response_format ...; dropping ...`, `... tool_choice ...; dropping ...`, `dropping Chat freeform tools`, `dropping a tool_choice that names a freeform tool or demands a call`, `dropping a tool_choice of a tool this lane is not sent`, `dropping a list of allowed tools that are all left out` | Structured output, tool choice or a freeform tool was lost (a choice that demands a call is dropped only when no tool is sent; the last two mean that routectl left out the tools a Responses client's own choice selects, and after the last one the model may call none): fix the client, or route a client that needs freeform tools to a provider that speaks its own format. |
| WARN | `routectl_providers::openai_responses::messages` | `dropping ... content part on Responses egress`, `dropping image part with unknown source kind ...`, `dropping document part with unknown source kind ...`, `dropping non-text block inside a document ...`, `dropping unsupported tool result part ...`, `tool_result content failed to serialize ...` | The named part never reaches the model: route that content to a capable provider, send images as url or base64, and send documents with a base64, text, content or url source. A serialize failure is a bug: file it. |

### routectl-router

| Level | Target | Message prefix | Why actionable / operator action |
|---|---|---|---|
| WARN | `routectl_router::router::replay_repair` | `reasoning_replay_degraded` (once per repair) | Carried reasoning was stripped for `target_lane`. If frequent, pin the session to one lane or scheme, and on Bedrock Mantle to one account. |
| WARN | `routectl_router::router::dispatch` | `cache_volatile_in_caller_prefix` (once per process per kind) | The client marks volatile content cacheable, so each request writes a cache entry nothing reads: fix the client's breakpoint placement. |
| WARN | `routectl_router::router::dispatch` | `reasoning context/mode dropped ...` (once per request) | The client's `reasoning.context` / `mode` cannot be represented on `provider`: route Responses-dialect clients to an OpenAI Responses target. |
| WARN | `routectl_router::router::credential_park` | `gate blocked` (completions and streams), `count_tokens gate blocked` (token counts); fields `provider`, `model`, `gate_kind`, `error` | `provider` is rate-limited or its breaker is open: check upstream health or raise `rpm_limit`. A refusal by a credential park (`gate_kind = credential_parked`) or by an unusable seat credential (`gate_kind = credential_unusable`) logs at DEBUG instead: the park and the `seat_unusable` transition each already warned once. |
| WARN | `routectl_router::router::seat_transitions` | `seat_unusable` event (once per transition) | A seat's credential became unusable; see "Seat transition lines" for the fields and the fix. |
| WARN | `routectl_router::router::credential_park` | `seat credential rejected; parking the seat` (once per park); fields `account`, `reason`, `parked_for_secs` | The upstream rejected the credential of `account` (the OAuth seat `provider#label`, or `#<provider entry>` for any other credential) for `reason`; every model on that account is skipped for `parked_for_secs`, then each re-tests once and the first success lifts the park for all of them. Re-login or fix the credential. A credentials reload lifts the park of each OAuth seat whose stored record it added, removed or changed, and no other; routectl's own token refresh changes no record, so it lifts nothing. An accepted config reload, including the config half of a SIGHUP, lifts the `#<provider entry>` account of each `[providers]` entry it added, removed or changed, and no OAuth seat; an unchanged entry keeps its park, so a secret rotated behind an unchanged ref (a new env var value or key file content) waits for the park's re-test. A config reload never clears the unusable mark of an account the new build kept as a placeholder seat; a reload whose new router builds any target (a pool seat or a direct model) on an account the previous router held as a placeholder also resets that account at commit, unless the account was marked again since the reload carried its state over; a successful token refresh in between does not count as a mark. A reload changes no park or mark until it commits: a credentials reload that rebuilds the router lifts parks only once the rebuilt router is published, so a failed rebuild keeps every park and placeholder mark; a rejected or failed reload lifts nothing, marks no new placeholder seat, and keeps a park written while it was in flight. A reload that lifts parks logs `reload cleared credential parks; parked seats will be retried` (INFO, fields `source` = `credentials` or `config`, `cleared`). |
| WARN | `routectl_router::router::dispatch_loop` | `upstream error` (one per attempt an upstream refused with status 429, when no later chain entry or account served the request; every surface); fields `provider`, `model`, `state_key`, `status`, `error`, `refused_ms_ago` (milliseconds between the refusal and this line) | The upstream rate-limited `provider`: wait, raise its quota, or add a fallback target. The lines come just before `chain exhausted` when the chain ran out, and are the request's own report of the 429 on every other end. |
| WARN | `routectl_router::router::dispatch_loop` | `fallback to next` (not for a 429, which is an INFO line once a later target served; completions and streams on a fallbackable error or a refusal raised before dialing; token counts only when the attempt's `request_timeout_ms` expired, its reply was refused or its managed login could not be used, when a later chain entry is still to be tried); fields `provider`, `model`, `state_key`, `error` (only the refusal's name, such as `"tool-pairing"`, when the router itself refused; `StoredLogin(..)` with the cause when a managed login could not be renewed or read, for example `oauth refresh still running after 300000ms; the request did not wait for it`. A refused refresh token logs `seat_unusable` instead of this line) | An upstream failed, or cannot carry the request, and the request moved on: investigate `provider` if it persists. |
| WARN | `routectl_router::router::dispatch_loop` | `chain exhausted; no fallback target available; request will fail` (the same surfaces and fields as `fallback to next`, on the last target the request tries: the chain's last entry, or an earlier one when every later entry is skipped, for instance after a context window exceeded on the same upstream model id; plus `returned_class` (a class label such as `context_window`), `returned_status` (`Some(<status>)` or `None`), `returned_from` (`this_attempt` or `earlier_attempt`) and, when a target was refused before dialing, `refusal` (the name of the last such refusal, such as `unrepresentable` or `unknown-provider`). A refusal raised before dialing that ends the request logs this line too when an earlier dialed error is returned instead, on token counts as well. A token count that a breaker, a rate limit or an unusable login ends logs `count_tokens gate blocked` instead. When the returned error is the `credential_unusable` of a login that answered 401 and whose refresh token was refused, `returned_class` is `auth` and `returned_status` is `None`) | The request failed with no fallback left. `error` is that target's error; the request returns the error `returned_*` names, chosen by the ranking in [CONFIGURATION.md](CONFIGURATION.md#same-target-retry-counts-retryclasses), which may be an earlier target's. Every earlier attempt has its own `fallback to next` line, or an `upstream error` line for a 429; a 501 a token count moved past, and a 401 or 400 routectl recovered from, have DEBUG or repair lines only. Check `provider` health, or add a fallback target. |
| WARN | `routectl_router::router::dispatch_loop` | `forwarded-token upstream auth failure surfaced verbatim`, `forwarded target has no captured client bearer; refusing` (every surface) | The client's forwarded credential was rejected or absent: the client must re-authenticate, or fix the forwarded-credential config. The second line has `reason`, `credential_source` and `provider_kind`, and `unusable_login` when the chain passed over a stored login that cannot be used before it: the login's account, as in `seat_unusable`. The client got this refusal in place of that login's answer, so sign that login in. |
| WARN | `routectl_router::router::dispatch` | `unknown failure classification on upstream outcome (fail-closed)` | An upstream `status` / `upstream_type` is unclassified: file a bug. |
| WARN | `routectl_router::router` | `rejecting invalid alias glob pattern; entry ignored`, `refusing resolved model: its runtime state key is ambiguous` (boot / reload) | Fix the `[aliases]` glob, or rename the model or pool member so its state key is unique. |
| WARN | `routectl_router::router::count_tokens` | `alias chain has no count_tokens-capable provider` | Add a token-count-capable provider to the alias, or expect 501s. |
| WARN | `routectl_router::router::{field_preflight,field_repair}` | `envelope_field_preflight` (acted), `envelope_field_repaired` (once per repair) | A learned verdict rewrote a client request, or an upstream rejected a field that was then dropped: review `field_path`, `lane` and provenance, and purge the verdict if it is wrong. |
| WARN | `routectl_router::router::config_value` | `payload_extras setting refused by the provider` (once per provider entry, model, setting and `learned`) | The provider refuses `setting` from your `payload_extras`. Remove or change it; `undone_not_remembered` costs one extra call on every request. See [Refused `payload_extras` setting](#refused-payload_extras-setting-warn). |
| WARN | `routectl_router::router::learn_engine::learn_beta_repair` | `effort of none refused in unknown words; retried without it` (once per provider entry, model and setting) | The provider refused a request that turns thinking off in words routectl does not know, so each such turn costs one extra call. Report the `body_excerpt` of the `upstream error` line before it. See [Effort none refused in unknown words](#effort-none-refused-in-unknown-words-warn). |
| WARN | `routectl_router::wire_check` | `wire check found an unexplained difference` (once per `lane`, `path` and `path_class`), `upstream rejected a request field and it was not repaired` (once per `lane` and `path`), `wire check warning dedup is full; new paths are counted but no longer warned` (once per kind, at 1024 entries) | Unexplained difference: routectl changed a body in a way none of its transforms declared; file a bug with `lane`, `leg`, `path` and `path_class`. Not repaired: the upstream rejected the field at `path`, and the client normally received that error unless a later attempt or another target answered. `provenance` says where the field came from: on `client_unchanged` fix the client or route the alias to a provider that accepts the field; on `client_changed` or `routectl_added` the rejected field is one routectl wrote, so file a bug. Dedup full: later findings of that `kind` are still listed under `wire_check` in `/status/health`. See [Live wire-check WARNs](#live-wire-check-warns-routectl_routerwire_check). |
| WARN | `routectl_router::router::{probe_lifecycle,probe_payload_capture}` | `probe_activation_refused`, `probe_payload_retention_refused` (once per router incarnation) | The probe queue is full (check `queued` / `in_flight` / `backing_off` for a stuck upstream), or a client's beta context breached retention bounds (review `payload_refusals_total`). |
| WARN | `routectl_router::router::window_gate` | `window_gate_skip` (throttled); fields `state_key`, `model`, `estimated_tokens`, `corrected_tokens`, `reserve_tokens`, `window_tokens`, `skips_total` | Requests exceed the target model's context window: add a larger-window target or reduce request size. |
| WARN | `routectl_router::router::{capability_learn,capability_observe,beta_report_learn,feature_filter,capability_purge}` | capability events `learn`, `observe`, `route_away` (tail-only arm), `strip`, `suppression`, `purge_abandoned` | Learned state changed which target serves traffic or what a request carries: review `capability_key` on `state_key` and `routectl capability purge` it if wrong. `suppression`: remove a contradicted `force_supported` override; the `phase=f2` variant needs no action, it records that a rejection was not learned because the same request had already seen that capability refused on an earlier target. `purge_abandoned`: the purge did not persist; check the capability store writer and retry. See [Capability intelligence events](#capability-intelligence-events). |
| WARN | `routectl_router::router::capability_learn` | `bedrock_validation_unmatched` (once per request per target) | A Bedrock validation rejection matched no capability template, which means upstream wording drifted: file a bug with the rejection shape. |
| WARN | `routectl_router::field_verdict_value` | `persisted field-verdict value refused; the verdict carries no value` (`event=field_verdict_value_malformed`, at startup, once per refused row); fields `reason`, `token` | A stored field verdict's value could not be read back from the usage DB. The verdict still loads, without its value, so the pre-flight step does not apply it as a rewrite; the startup summary counts it in `degraded_value`. No action for one line. If it returns on every start, file a bug with `reason`. |
| WARN | `routectl_router::capability_rebuild` | `capability rebuild skipped a field-namespace row no field-repair guard could have written` (`event=rebuild_skip`, at startup, once per row); fields `reason` (`normalized_field_namespace` / `non_live_field_namespace`), `state_key`, `provider_kind` | A stored capability row sits under an envelope-field key, but field repair could not have written it, so it was not loaded. The startup summary counts it in `skipped_namespace`. routectl does not write such rows: file a bug with `reason`, and say whether the usage DB was edited or copied from another install. |
| WARN | `routectl_router::router::feature_filter` | `capability refused on every lane; request excluded before dispatch` | Every target refuses the capability outright, or cannot be sent a web search the request requires, so the request was refused with a 400 before dispatch: purge a wrong negative, add `force_supported` for a lane that does support it, or route the alias to a capable lane. See [`hard_exclusion`](#hard_exclusion-warn). |
| WARN | `routectl_router::router::feature_filter` | `alias chain filtered to empty by unsupported overrides` | No target supports the requested features per the overrides: add a capable target or relax the `unsupported` override. |
| WARN | `routectl_router::router::chain` | `alias resolved to empty chain ...` | The alias has no usable target: fix the alias or re-enable a target. |
| WARN | `routectl_router::learned_capability` | `capability purge lease abandoned without settlement ...` | The purge did not happen: re-issue it if still needed. |
| ERROR | `routectl_router::learned_capability` | `incarnation_exhausted` | Learned-capability mutations are refused: restart, and file a bug. |
| ERROR | `routectl_router::learned_capability` | `purge_incarnation_mismatch` | A purge found the entry changed under its lease and removed nothing: file a bug. |
| WARN | `routectl_router::learned_capability` | `evict` event (`registry_cap` / `beta_lane_cap` / `beta_lane_cap_leased`) | A safety valve fired: raise the registry cap or investigate learn churn or beta-flag churn on `state_key`. |
| WARN | `routectl_router::factory::build` | `invalid codex_version; falling back to the pinned codex identity` | Fix `codex_version` for `provider`. |
| WARN | `routectl_router::factory::build` | `codex_version changed but requires a daemon restart ...` | Restart the daemon to apply the new `codex_version`. |
| WARN | `routectl_router::factory::build` | `skipping Bedrock model (...)`, `skipping provider (build failed)`, `skipping provider (refused by its plan)` | That provider or model is unavailable: fix its credential or config per `error`. |
| WARN | `routectl_router::factory::build` | `[models.X] stream_first_byte_timeout_ms = 0 ...` | Remove the key or set it to a positive value. |
| WARN | `routectl_router::factory::installation_id` | `installation-id file unreadable ...`, `installation-id could not be written ...` | Egress omits the installation header: fix permissions or disk space in the config directory. |
| ERROR | `routectl_router::prices::shipped` | `shipped price table refused; no shipped prices` (once per process); field `error` | The price table built into this release failed validation, so a model with no price in `[models.X.pricing]` or in a refreshed table shows an unknown cost. Routing is not affected. File a bug; until it is fixed, run `routectl prices refresh` or set `[models.X.pricing]`. |
| WARN | `routectl_router::prices::book` | `price table file unreadable; keeping the retained table` (`io_error`), `price table file refused; keeping the retained table` (`error`); both carry `retained_table` and fire once per state of the file | `prices.json` in the config folder could not be read or failed validation. Prices keep coming from the last good table read from that file (`retained_table` is its date, or `none`). Fix the file's permissions, or run `routectl prices refresh` to write it again. |
| WARN | `routectl_router::factory::warnings` | `context_management = true on this anthropic-api provider but history_reasoning is not 'preserve'` | Set `history_reasoning = "preserve"` on that model. |
| WARN | `routectl_router::probe_scheduler::schedule` | `probe_tombstone_capacity_saturated` (once per saturation episode) | Probe activations are refused until the next reload republishes the scheduler; the counter carries the volume. |
| WARN | `routectl_router::quota::store` | `quota_observation_rejected` (throttled, 1 per 300s; `reason`, written as the reason's type name such as `MalformedBody`, plus a running total per reason as `<reason>_total`, for `invalid_utilization`, `expired_reset`, `implausible_reset`, `overflow`, `contradictory`, `unknown_length`, `invalid_started`, `malformed_body`). When the line reports a usage-poll body the reducer refused, it also carries: `body_error`, the refusal as one word (`empty`, `too_large`, `not_json`, `duplicate_key`, `missing_member`, `wrong_type`, `invalid_timestamp`, `invalid_percent`, `non_canonical_scope`, `too_many_windows`, `duplicate_window`, or `window` when the window model refused a reading, whose reason is `reason`); `body_member`, the member being read, as its path from the top level of the body down to that member with each step joined by `.` (e.g. `seven_day_sonnet.resets_at` for Anthropic, `rate_limit.primary_window.used_percent` or `additional_rate_limits.rate_limit.secondary_window.reset_at` for Codex; an `additional_rate_limits` entry is not numbered, so the path does not say which entry), absent when the refusal is not about one member; `body_members`, the body's top-level member names each with its JSON type (`object`, `array`, `string`, `number`, `boolean`, `null`) as `name:type` joined by `,`, in sorted name order, absent when the body is not a JSON object; and `body_members_omitted`, how many names the list left out. Member names are the vendor's text: a name keeps only `A-Z`, `a-z`, `0-9`, `_` and `-`, every other character is written `?`, a name over 64 characters is cut to 64 and followed by `~`, and at most 32 names are listed. No value from the body is ever logged. Other rejections carry none of these fields | An upstream quota observation was rejected (message: "upstream subscription-quota observation rejected; prior accepted state kept"): the seat keeps its earlier accepted reading, which still ages out at its own reset or the age ceiling. A steady rise in one total suggests a format change in the quota headers or the usage body (`malformed_body`, `unknown_length`, `invalid_started`) or disagreeing sources (`contradictory`): file a bug, quoting `body_error`, `body_member` and `body_members` when present. The line is throttled store-wide, so it describes only the refusal that happened to write it. |

### routectl-usage, routectl-auth, routectl-core

| Level | Target | Message prefix | Why actionable / operator action |
|---|---|---|---|
| ERROR | `routectl_usage::writer` | `usage writer thread spawn failed -- running degraded` | Usage accounting is off for this process: check thread and resource limits, restart. |
| ERROR | `routectl_usage::writer` | `usage writer thread panicked during drain` | Queued usage rows were lost at shutdown: file a bug with the panic payload. |
| WARN | `routectl_usage::writer` | `usage writer drain deadline exceeded -- queued rows abandoned` (field `abandoned`, or the `count unknown` variant) | Rows were lost at shutdown: check disk latency on the usage DB and account for the `abandoned` writer messages (queued or in the writer's hands; a batch or an account-readings message counts once). When nothing was queued and the writer held no unwritten message at the deadline the line is INFO, `usage writer drain deadline exceeded -- senders still open, queue empty`: no row was lost, but a request still held a usage handle at shutdown; file a bug if it recurs. |
| ERROR | `routectl_usage::writer` | `usage db open failed -- running degraded` | Usage is not recorded until a later start succeeds. Fix what `error` names, then restart: stop the other routectl that has the database open, free the disk space it states, or fix the path, permissions or corruption. |
| WARN | `routectl_usage::migrate` | `usage schema migration stopped before the current format`; fields `from_version`, `reached_version`, `error` | A usage database upgrade failed partway: the file is at `reached_version`. Fix the fault in `error` (lock, disk, corruption) and restart; the next open resumes from that version. |
| WARN | `routectl_usage::writer` | `usage retention prune failed -- continuing` | The usage DB is growing past retention: inspect `error` (lock, disk, corruption). |
| WARN | `routectl_usage::writer` | `capability ledger retention prune failed -- continuing` | The capability ledger is growing past retention: inspect `error`. |
| WARN | `routectl_usage::writer` | `ledger gap retention prune failed -- continuing` | The ledger gap table is growing past retention: inspect `error`. |
| WARN | `routectl_usage::writer` | `legacy capability purge failed -- continuing without it`; field `error` | A one-time cleanup of old capability rows failed when the usage DB was opened. Those rows are already ignored, and the cleanup runs again on the next start. Inspect `error` (lock, disk, corruption) if the line returns on every start. |
| WARN | `routectl_usage::writer` | `speculative measurement clear stopped -- continuing at the next start`; field `error` | The background clear of old `would_trim_*` values hit an error and stopped for this process; usage recording goes on. Fix the fault in `error` (disk, corruption) and restart. A locked database does not cause this line. |
| ERROR | `routectl_usage::writer` | `usage writer insert affected unexpected row count` | Should never fire: file a bug with `rows`. |
| ERROR | `routectl_usage::writer` | `capability boundary batch failed; no row committed` | A capability boundary was not persisted: inspect `error` (disk full, lock, corruption). |
| ERROR | `routectl_usage::writer` | `usage writer degraded -- dropping rows it cannot persist` (on the healthy-to-degraded edge) | Usage rows are being dropped: fix the DB fault in `error`. Lost request rows are recorded as `write_error` rows in `ledger_gaps` once writing works again. |
| ERROR | `routectl_usage::writer` | `usage writer still degraded` (every 1024 errors) | The same DB fault is still active: fix it. |
| WARN | `routectl_usage::handle` | `usage channel full -- dropping record` (first, then every 1024) | The writer is behind capture: check disk latency. The lost rows are recorded as a `queue_full` row in `ledger_gaps`. |
| WARN | `routectl_usage::handle` | `usage writer channel closed -- dropping record` (first, then every 1024) | The writer is gone and these rows are not recorded anywhere durable: outside shutdown, look for an earlier writer ERROR. |
| WARN | `routectl_usage::handle` | `usage writer channel closed -- dropping capability write` (first, then every 1024) | The writer is gone: outside shutdown, look for an earlier writer ERROR. |
| WARN | `routectl_usage::handle` | `usage channel full -- dropping capability event` (first, then every 1024) | The writer is behind: check disk latency. |
| WARN | `routectl_usage::handle` | `usage channel refused account reading history -- dropping observation` (first, then every 1024 per `channel_state`); fields `channel_state` (`full` / `closed`), `dropped_total` | One account usage reading was not added to the reading history; the account's next reading is sent again. The history is best effort and nothing is rebuilt from it. `full`: the writer is behind, check disk latency. `closed`: the writer is gone; outside shutdown, look for an earlier writer ERROR. |
| WARN | `routectl_usage::account_reading` | `account reading history write failed -- observation dropped` (first, then every 1024); fields `error`, `rows`, `write_errors` | The writer could not store an account usage reading: inspect `error` (lock, disk, corruption). |
| WARN | `routectl_usage::query` | `usage slice thread could not start; reading the slice on the calling thread`; fields `slice`, `error` | A usage query could not start one of its reader threads. The answer is still complete, only slower. Check the process's thread and resource limits. |
| WARN | `routectl_auth::memory_store` | `secret resolution failed` (`reason` names the case) | Set the named env var, make the `file://` path absolute and readable, point it at a regular UTF-8 file, or `chmod 600` it. |
| ERROR | `routectl_auth::oauth::providers::{anthropic,antigravity,codex,xai}` | `<provider> refresh failed` | The seat cannot refresh. Per `error_kind`: `refresh_expired` means the seat needs a fresh login, and the refresh error that follows names the seat (`<provider>#<label>` for a labeled one); re-login that seat (`routectl login <provider> --label <label>`, or `routectl login <provider>` for the default seat). Otherwise wait out the upstream outage; a parse error means the token endpoint changed shape, file a bug. |
| WARN | `routectl_auth::oauth::store::refresh` | `oauth_refresh_cooldown_entered` | A refresh call failed without a refusal, and the seat waits `cooldown_ms` before the next one. Requests use the stored token while it has at least 10 seconds left. `routectl doctor` lists the login with the reason until it is renewed. If `consecutive_failures` keeps climbing, re-login the seat. |
| WARN | `routectl_auth::oauth::store::refresh` | `renewed login is waiting to be saved; the credentials file is locked by another routectl process` (once per renewal); fields `provider`, `seat` | The new token is kept and saved once the file is free. Requests on that login use the stored token while it has at least 10 seconds left, and otherwise, or when the provider rejected it and it has served no request since, wait up to the time limit of an attempt and then go on to the next login or model. A command that renews a login (`routectl test`, `routectl refresh`) waits until the file is free. Look for a `routectl` command that is suspended or hangs, and end it. |
| WARN | `routectl_auth::oauth::store::unsaved` | `renewed login could not be saved; it is used from memory and saved once credentials.json can be written` (when it begins and when `failure_class` changes); fields `provider`, `seat`, `failure_class` (`credentials_file`, `credentials_damaged`, `credentials_unreadable` or `credentials_locked`) | The token endpoint renewed the login, and the credentials file could not be written. Free disk space, make `credentials.json` and its folder writable, make the file readable for the user routectl runs as and no one else (mode 0600 on Unix), or repair it. Requests go on with the renewed login. routectl saves it by itself: at the background check each minute for Anthropic and Codex, and when a request uses the login, after pauses of 5 to 60 seconds. Do not restart routectl before `renewed login saved`: where a refresh token works only once, the one in the file is spent, and the login would need a new sign-in. A sign-in or a logout meanwhile wins. |
| INFO | `routectl_auth::oauth::store::unsaved` | `renewed login saved`; fields `provider`, `seat` | Follows the line above once the credentials file holds the renewed login. |
| WARN | `routectl_auth::oauth::store::unsaved` | `renewed login could not be saved; its new token is dropped`; fields as above | A command such as `routectl test` or `routectl refresh` renewed the login and could not write the credentials file. The command fails, because it ends before a later save, also when `routectl test` got its answer from another login. Make `credentials.json` and its folder writable, then sign in again with `routectl login`. |
| WARN | `routectl_cli::server::serve` | `stopping while a stored login is still being renewed; if its new token is not saved, the login may need a new sign-in` (once per stop); field `logins`, such as `anthropic#work`, several separated by `, ` | routectl was told to stop, and the renewal of these logins was running when the 20 seconds a stop gives it ended. No renewal starts after that moment. If requests on one of them fail after the next start, sign in again with `routectl login`. |
| WARN | `routectl_core::tool_def` | `ToolDef::Other carried a malformed cache_control` | A client sent a built-in tool with an unparseable `cache_control`, which the upstream will likely reject: identify the client. |

### Lines no longer emitted

Historical lookup only. This version cannot log any line in this table. Each
row is kept so a line in a log written by an older version can be
identified. None of them needs action on this version.

| Level | Target | Message prefix | What it meant |
|---|---|---|---|
| ERROR / WARN | `routectl_cli::server::capability_boundary` | `capability replay boundary NOT admitted ...`, `... batch not queued`, `... NOT committed ...` (ERROR); `shutdown during a capability boundary write` (WARN); on `routectl_cli::server::reload`, `config reload failed: capability replay boundary not admitted ...` and `... not durable ...` (WARN) | A config reload that changed the catalog version or overlay revision had to write a replay boundary, and the write was refused, failed, or lost to shutdown; the reload was refused and the previous router kept. Both stamps are now fixed, so no reload writes a boundary. See [Capability replay boundary](#capability-replay-boundary-info--error). |
| WARN | `routectl_router::learned_capability` | `capability boundary rollback ignored ...`, `capability boundary commit ignored ...` | A stale settlement of a reload boundary was ignored. |
| WARN | `routectl_router::learned_capability` | `capability boundary refused: another boundary is admitted ...`, `capability boundary refused: an operator purge holds a key's lease ...` | The reload kept the previous router because another boundary or a purge was in flight. |
| ERROR | `routectl_router::learned_capability` | `capability boundary generation exhausted ...`, `capability boundary receipt counter exhausted`, `pending capability generation did not strictly advance ...` | A reload that needed a boundary was refused because an internal counter ran out or did not advance. |
| WARN | `routectl_router::router` | `invalidation` event (reload) | A catalog or overlay change across a reload evicted the learned capabilities other than the envelope-field verdicts, which were then learned again. See [`invalidation` (WARN)](#invalidation-warn). |
| WARN | `routectl_router::catalog` | `cache-pricing override is degenerate; falling back to the baked row` | A `[cache_pricing]` override was unusable and the built-in row was used. `[cache_pricing]` is now refused when the config loads. |
| WARN | `routectl_router::catalog` | `cache-pricing override provider_kind is not a known baked kind` | A `[cache_pricing]` override named a `provider_kind` that matched no built-in kind. |
| WARN | `routectl_router::catalog` | `baked catalog snapshot is stale ...` | The built-in catalog snapshot was more than 90 days old. No staleness check runs now. |
| WARN | `routectl_router::catalog_state` | `catalog_state.json is corrupt, unreadable, or from a newer routectl build` | The startup drift check rebuilt `catalog_state.json`. The file is no longer read or written. |
| WARN | `routectl_router::catalog_state` | `failed to persist catalog_state.json ...` | `catalog_state.json` could not be written. |
| WARN | `routectl_router::catalog_state` | `catalog baked row changed across a CATALOG_VERSION update` | A built-in catalog row changed for a `selector` in use. No cross-version drift check runs now. |
| WARN | `routectl_router::catalog_import_state` | `catalog_import_state.json is corrupt, unreadable, or from a newer routectl build` | A catalog import's shrink guard fell back to the built-in baseline. routectl no longer imports a catalog. |
| WARN | `routectl_router::catalog_import_state` | `failed to persist catalog_import_state.json ...` | `catalog_import_state.json` could not be written. |
| WARN | `routectl_router::catalog_overlay` | `catalog overlay cell has a below-sentinel write multiplier` | An overlay cell on `selector` had a low write multiplier. `catalog_overlay.json` is no longer read. |
| DEBUG | `routectl_router::router::dispatch` | `would_trim_shadow_misfire: trimmed cacheable prefix shifted turn-to-turn` | The part of a long conversation a trim would have kept differed from the previous turn's. `session_key_hash` was a per-process salted hash of the session key. The request was sent unchanged. |
| DEBUG | `routectl_router::router::dispatch` | `near_lossless_candidate priced (log-only, not persisted)` | A long request held repeated or superseded tool content, priced as if it had been dropped. The request was sent unchanged. |
| WARN | `routectl_cli::server::k_rebuild` | `usage ledger read failed during K-estimator startup warm; leaving store cold` | The usage DB could not be read at startup, so the in-memory record of each session's cache reuse started empty. routectl no longer keeps that record. |
| INFO / DEBUG | `routectl_cli::server::k_rebuild` | `warmed K-estimator session store from usage ledger` (INFO); `K-estimator warm rebuild hit the row cap; warm state may be truncated` (DEBUG) | At startup the record of each session's cache reuse was refilled from the usage DB; the DEBUG line meant only the newest 5000 rows were read. |

## Responses stream events that fit no open item

A Responses upstream opens each output item before it streams into it. A
streamed reply that breaks this logs one WARN per `event` on
`routectl_providers::openai_responses::sse`, however often it happens in that
reply, and names the kind on the usage row once per request. The reply itself is
not changed. Fields: `event`, `provider`, `model` (the model id sent upstream,
the `upstream` of the `request finished` line) and `event_type` (the upstream
event). Never text, arguments, tool names or ids.

| `event` | What the stream did | On the usage row |
|---|---|---|
| `late_content_never_opened` | A closing event (`response.output_item.done`, or the output of `response.completed` or `response.incomplete`) shows more function calls, or more messages with text, than the stream opened. The client did not receive the extra ones. | `translation_kinds.dropped`, counted in `translation_drops` |
| `text_delta_without_open_item` | A text delta named no open message. That delta did not reach the client. | `translation_kinds.dropped`, counted in `translation_drops` |
| `done_event_names_other_call` | A done event carried another `call_id` than the call open at its index. The open call was still finished with that event's arguments when it had none, so nothing is known to be lost, but the arguments may belong to the other call. | `translation_kinds.odd_events`, not counted |

`late_content_never_opened` says that there were more items than were opened,
not that content was certainly lost: an upstream that repeats one item in its
closing events under a new id (and, in done events, a new index) each time looks
the same. So does an upstream that finishes an item before it opens it, when its
stream ends in between.

Done events are counted against the opened items when the upstream's stream ends,
however it ends: completed, incomplete, failed, cancelled, on an `error` event,
on a line that is not JSON, at `[DONE]`, or cut off. The line is logged and the
row names the kind also when that reply failed and another target answered. The
final output is read only of a completed or incomplete reply.

No line is no proof that a reply was whole:

- A reply the client did not ask to be streamed is read from the closing events
  alone, not by this parser. It delivers late content and never logs these.
- Items are counted, not compared, and the done events and the final output are
  each counted on their own. A late item stays silent when, in that count,
  another item of its type that did open is missing (or, for a message, holds
  no text), when ids or indexes are missing or used again, and when an item
  opened without a type.
- Late text in a reply that also had a `text_delta_without_open_item` is recorded
  as that one kind.
- When the client leaves, or the reply is dropped for another reason before the
  upstream's stream ended, no `late_content_never_opened` is logged: the item
  might still have opened.
- A late refusal is delivered. Late reasoning is lost without a record.
- After the item cap (`output_item.added beyond cap`), text deltas that name no
  open message are part of that record.

## Visibility moved to DEBUG

These lines were WARN, per-poll INFO or per-attempt INFO and now log at DEBUG
because they describe routectl working as designed, or one step of a request
whose result the [`request finished`](#request-finished-info) line already
reports. Each entry names what still shows the
condition at the default level, or the filter that brings the line back. The
translation counters ride the DEBUG metrics snapshot on target
`routectl_router::router::metrics` (`rc_translation_drop_counts` /
`rc_translation_policy_action_counts`), so reading them also needs
`ROUTECTL_LOG=info,aws_config=warn,routectl_router::router::metrics=debug`.
Inside a request's observation scope, a drop count and a lane's request count
(`lane_seen`) advance once per client request, however many times retries,
repairs or fallback hops normalize it again; policy-action counts advance once
per normalize call that took the action, so they also count retries. A request
with no observation scope counts every counter once per normalize call.
Gemini, which several rows name, is under development, not ready to use.

| What moved | Still visible via |
|---|---|
| The provider's own line for a 429 on a client request: `upstream error`, and `bedrock upstream error` on Bedrock | The router's one INFO line `fallback to next` with `status=429` per rate-limited target when a later one served, else its WARN line `upstream error` per refused attempt (see [Level policy](#level-policy), rule 7). `ROUTECTL_LOG=info,aws_config=warn,routectl_providers::upstream_log=debug,routectl_providers::bedrock=debug` brings the provider's lines back as each 429 arrives, with their `body_excerpt`. The background re-check of a learned capability, and a program that uses the provider crates without the router, still get the WARN. |
| Sampling-parameter strips: `stripped sampling params the OAuth seat rejects ...` and `sampling fields dropped: not translated onto this egress's wire` | `routectl_providers=debug` only. No counter carries them yet. |
| Unsigned-thinking strip (`stripping unsigned thinking blocks ...`) and the drop of an assistant turn left with nothing (`dropping assistant turn(s) from outgoing request`), whether that strip emptied it or it held only reasoning this format does not send | `routectl_providers::anthropic_api=debug` only. No counter carries them yet. |
| Other Anthropic-egress expected transforms: adaptive-thinking budget discard, legacy thinking drop on probe-sized requests, legacy budget clamp, text-after-`tool_use` strip, `tool_choice="none"` mapping, flat-text block omission, forward-compat opaque block open, foreign reasoning-envelope omission (one `reasoning_envelope_omitted` line per request with `provider` and `omitted_count`), `output_config.format` key omission, Claude Code billing/attribution strip, omission of a forwarded mid-conversation system turn that is empty or blank-text-only, context-management cache-miss thinking strip | `routectl_providers::anthropic_api=debug`. The cache-miss thinking strip is counted as the `context_management_thinking_withheld` drop class (see its own row below). The opaque block open is still summarized by the DEBUG `opaque block closed` line; the billing strip is counted as the `client_fingerprint_stripped` policy action. Billing strips and empty-turn omissions share one per-request line, `forwarded Role::System turns screened`, with `system_blocks_stripped` / `system_turns_dropped` for the billing screen and `system_turns_dropped_empty` for empty turns; `system_turn_breakpoints_moved` / `system_turn_breakpoints_dropped` count a dropped turn's `cache_control` breakpoint re-anchored on the preceding message's last block, or lost because no preceding block can bear one; `system_turn_merges_skipped` counts same-role neighbors of a dropped turn left as two adjacent messages because merging them would need a block reorder (a `tool_result` after non-`tool_result` content, or thinking after assistant content). One more per-request DEBUG line, `placing mid-conversation system turns ...`, gives `system_turns_forwarded` (sent in place as a system turn), `system_turns_carried_into_user_turn` (sent as content of the adjacent user message because a system turn cannot stand directly before a user turn) and `system_turns_lifted_into_system` (lifted into `system` because that user message cannot hold the whole turn). No content is logged and these counts have no counter. |
| What the Claude login cloak changes in a client's request, for a client other than Claude Code: system cache breakpoints reduced to the last one, and the tool list left in the client's order because it holds a tool the sort cannot place safely | `routectl_providers::anthropic_api=debug`: `cloak system relocation: collapsing client system cache breakpoints to the last` and `cloak tool canonicalization: standing down the whole tool sort, the request carries a tool this pass cannot order safely`. Counters: the policy-action classes `cloak_client_cache_breakpoints_collapsed` and `cloak_tool_sort_stood_down`, on lane `anthropic-api`. A third class, `cloak_unrepresentable_system_block_dropped`, counts system content no user message can carry, a later system turn that no user message can hold included; it is a loss, so its line `cloak system relocation: dropping client system blocks a user turn cannot carry` stays at WARN. With `cloak_strict_mode = true` the client's system content is dropped by configuration, so neither relocation class counts and neither relocation line is written. Each class counts at most once per normalize call, and a background re-check counts none. |
| Bedrock expected transforms: billing/attribution withhold, reserved dummy `toolSpec` injection, Converse reasoning skips, foreign-dialect client extras withhold, Converse bag members withheld from a non-Claude model (one line naming the member keys) | `routectl_providers::bedrock=debug`. Counters: `client_fingerprint_stripped` (Converse, only when the client's `metadata` differs from the operator's own value, which ships in its place on both lanes), the drop classes `reasoning_signature_missing`, `reasoning_summary_unsupported`, `reasoning_foreign_format_unsupported` and `anthropic_format_unrepresentable` (Converse), and `anthropic_beta_rejected_by_bedrock`, `foreign_dialect_extra` and `response_format_keys_unrepresentable` (Converse and Invoke, each on its own lane). The Invoke billing/attribution withhold has no counter yet. The named-beta repair is the router's (`routectl_router::router=debug`). |
| Anthropic-egress dialect and format losses: foreign-dialect client extras withhold, a converted `response_format`'s `name` / `strict`, a Responses client's hosted web search tool (`web_search`, `web_search_2025_08_26`, `web_search_preview`, `web_search_preview_2025_03_11`; an Anthropic client's own dated `web_search_<date>` tool still ships, and off Bedrock Mantle the anthropic-api egress converts a Responses client's tool to it instead) withheld with any `tool_choice` naming it (which becomes `auto`; when no tool remains the body carries `"tools": []` and no `tool_choice`) | `routectl_providers::anthropic_api=debug`, naming keys only. The `foreign_dialect_extra`, `response_format_keys_unrepresentable` and `hosted_web_search_unrepresentable` drop classes on the `anthropic` lane, each counted once per request; `hosted_web_search_unrepresentable` is also counted on the `bedrock-invoke`, `bedrock-converse` and `gemini` lanes (Gemini is sent no hosted search tool, dated ones included) (Converse also counts `hosted_mcp_tool_withheld` as a policy action), and the web search withhold logs the WARN above. A freeform tool, a `tool_choice` naming one, and a Responses client's past `custom_tool_call` or its output are left out as the `freeform_tool_unrepresentable` drop class, once per request, on these three lanes and on `openai-compat` and `gemini`. A Chat or Responses client's other tools that are no functions, and a `tool_choice` selecting one, are left out as `builtin_tool_unrepresentable`, once per request, on the `anthropic`, `bedrock-invoke` and `bedrock-converse` lanes. A background probe request is withheld the same way but not counted or reported. |
| A Responses client's namespaced tool whose name a flat tool or another namespace's tool also declares, left unflattened so the other dialects do not see it (a Responses upstream still gets the container as written) | The `namespace_tool_name_collision` drop class on the `openai-responses` lane, counted once per request when the ingress parses it; `namespaced tools whose name is declared more than once were not flattened` at WARN on `routectl_cli::ingress::openai_responses::tools`, naming each `namespace/tool` pair. |
| A Claude reply's thinking not served to a Responses client as `reasoning` items: none of a reply's Claude items when it carries a redacted thinking block, or, in a stream, a redacted block arriving after Claude items already streamed (the client's next turn replays them without it) | `routectl_cli::ingress::openai_responses=debug`: `openai-responses ingress: reply carries redacted thinking; none of its Claude thinking renders as a reasoning item` (`event=claude_reasoning_withheld`, once per reply) and `openai-responses ingress: redacted thinking arrived after Claude reasoning items were streamed; their replay will lack it` (`event=claude_redacted_after_streamed_reasoning`, once per stream). No counter carries them. |
| Claude's thinking that a Responses client sends back and that stands after a web search of its turn, left out of the request whatever the target, because no Claude target is sent the search | The `thinking_after_search_unsupported` drop class on the `openai-responses` lane, counted once per request when the ingress parses it; `openai-responses ingress: Claude thinking after a web search left out of the request` (`event=claude_thinking_after_search_left_out`, once per request) at DEBUG on `routectl_cli::ingress::openai_responses`. Neither carries content. |
| Claude's thinking after a web search that has no text (a redacted block, or an empty one), in a reply to a Chat client that sent `web_search_options`. Thinking with text goes to the client as plain `reasoning` and is not a loss of the reply | The `thinking_after_search_unsupported` drop class on the `anthropic` lane, counted once per reply; `anthropic-api: dropping thinking without text that follows a search` at DEBUG on `routectl_providers::anthropic_api`. Neither carries content. |
| `cache_control` drops on lanes with no breakpoint surface (openai-responses, gemini, openai-compat) | The `cache_control_unsupported` drop class, counted once per request on each lane. |
| A client `stream_options.include_usage` other than `true` (or a non-object `stream_options`) on an openai-compat streaming request, replaced with `include_usage: true` | `routectl_providers::openai_compat=debug` (`client stream_options value overridden to request usage`, naming the path, never the value). Counted once per request as the openai-compat `client_stream_include_usage_overridden` policy action. An operator `payload_extras` value for the flag is sent as configured and not counted. |
| Fingerprint and metadata withholds on openai-compat, openai-responses, and gemini; gemini ingress-extras withhold; openai-compat foreign-dialect extras, `mcp_servers` and `anthropic_beta` flag drops | `client_fingerprint_stripped` and `ingress_extra_withheld` policy actions; on openai-compat a non-Chat client's `metadata` counts as `client_fingerprint_stripped`. The billing/attribution withhold covers a `developer` turn forwarded in place as well as a `system` one; openai-responses names it at `routectl_providers::openai_responses=debug` as `billing/attribution block dropped from a system or developer turn kept in place`, and on the Bedrock Mantle Responses lane a client's `client_metadata` withhold as `client client_metadata dropped from the Bedrock Mantle body` (same counter, once per request), while openai-compat logs it on its existing system-role-message line. A later system turn whose text Bedrock Converse or gemini carries into the adjacent user message logs the same withhold at DEBUG on the lane's module as `bedrock-converse egress: Claude Code billing/attribution block dropped from a later system-role turn` and `gemini egress: Claude Code billing/attribution block dropped from a later system-role turn`, under the same counter. Any other client extra from a non-Chat ingress is the openai-compat `foreign_dialect_extra` drop class; `mcp_servers`, removed from every openai-compat body whoever wrote it, is the `credential_bearing_field_withheld` policy action (`routectl_providers::openai_compat=debug`, naming the field only); the `anthropic_beta` drop is the `anthropic_beta_unsupported` drop class. |
| The images, documents and forward-compat parts of a system or developer turn that is lifted into a system field carrying text only: a leading turn on anthropic-api, Bedrock Mantle Anthropic and Bedrock Invoke when no top-level system ships (a leading turn beside a top-level system, or a later turn, keeps its parts when it rides in place or in a user message), on Bedrock Converse and on gemini, and a later turn on any of these lanes that falls back to the lift (on the Anthropic-shaped lanes: a turn whose next turn is a user turn and that the user message cannot hold whole, for example one carrying a tool block or a field the lane sends; the same holds there for a leading turn beside a top-level system that stays in the messages, except on a request the non-Claude-Code OAuth cloak relocates, where the cloak lands the turn). The Chat and Responses ingresses keep such a turn in place unlifted | The `system_part_unrepresentable` drop class, counted once per request on each lane; `non-text parts of a system-role turn dropped` at DEBUG on the lane's module. openai-compat and openai-responses forward the turn in place and count no `system_part_unrepresentable`; openai-responses still drops a forward-compat part it cannot forward, as the `content_part_unrepresentable` row below describes. |
| A forward-compat content part openai-responses does not model: one from a non-Responses client, or any one bound for bedrock-mantle except an `input_file`, which bedrock-mantle rebuilds from its file fields. A Responses client's part on api-key or chatgpt-oauth is forwarded as written, and its `refusal` part with text in a past assistant turn goes to bedrock-mantle as text and does not count | The `content_part_unrepresentable` drop class, counted once per request however many parts it dropped; `dropping forward-compat content part on Responses egress` at WARN on `routectl_providers::openai_responses`, naming the part type. |
| An upstream output item openai-responses does not model (for example `custom_tool_call`; a web search is converted for a Messages client instead) in a complete response to a client that does not speak Responses: Anthropic, Chat Completions, or a library caller. A Responses client keeps the item; a `refusal` always stays | The `output_item_unrepresentable` drop class, counted once per request however many items it dropped, and reaching the request's `translation_drops`; `dropping unmodeled output items the client dialect cannot carry` at WARN on `routectl_providers::openai_responses`, naming the item types only, never the item body. The finish reason is unchanged. |
| What a web search loses between a Responses client, or a Chat client that sent `web_search_options`, and anthropic-api: a search setting Claude's tool has none for (`search_context_size`, `return_token_budget`, `indexed_web_access`; `external_web_access` is not counted); in a reply that searched, the blocks of another server tool, a search result with no search, and a query or addresses past the size limit of 256 KiB per search and 4 MiB per reply; in any reply, a citation of anything but a page found, one on empty text, or one past 256 KiB per text block or that same limit per reply | On the `anthropic` lane, the `search_setting_unsupported` drop class, once per request, at DEBUG as `dropping a web search setting Claude's search tool has none for`, and `output_item_unrepresentable`, once per reply, at WARN on `routectl_providers::anthropic_api` as `dropping reply blocks the client dialect cannot carry` with the block types. The citations are `citation_unrepresentable`, once per reply, at DEBUG as `dropping citations the client dialect cannot carry`. None names a query, an address or a title. |
| What a web search loses between a Messages client, or a Chat client that sent `web_search_options`, and openai-responses: a search setting that is not sent (`max_uses` on the ChatGPT login or beside another built-in tool, or a setting OpenAI has none for); for a Messages client the citations of a reply, and a query or sources past the size limit of 256 KiB per search and 4 MiB per reply; for a Chat client a citation of anything but a page, one of a text that differs from the text it was sent or went out in pieces, one of a text part after the first 4096, and sources past 256 KiB per text part or 4 MiB per reply | The `search_setting_unsupported` drop class, counted once per request, `citation_unrepresentable`, once per reply, and `output_item_unrepresentable`, once per reply. The first two log `dropping a web search setting this request cannot carry` and `dropping citations with no encrypted index` (for a Chat client `dropping citations the client dialect cannot carry`) at DEBUG on `routectl_providers::openai_responses`; the third is the WARN of the row above, naming `web_search_call past the size limit`. None names a query, an address or a title. |
| The citations of a Bedrock Converse reply that the client is not sent: for a Messages client one of a web page, one without a member the Messages format requires, one with a position that is not an integer of 0 or more, one on a block with no text, and one that waits for its block's text past the size limit; for a Chat or Responses client all of them. The cited text itself always arrives | The `citation_unrepresentable` drop class on the `bedrock-converse` lane, counted once per request; `bedrock-converse: dropping citations the client dialect cannot carry` at DEBUG on `routectl_providers::bedrock::converse::citations`, once per reply with the number left out (`citations`). A background probe counts and logs none. The line names no title, source or cited text. |
| The `citations` on a text part of the history when a request from another wire goes to an openai-compat target: Chat has no slot for them, and the text goes out unchanged. A Chat client's or a library caller's own part keeps them, and text inside a tool result is not covered | The `citation_unrepresentable` drop class on the `openai-compat` lane, counted once per request; `openai-compat egress: dropping the citations of text parts; this format has none` at DEBUG on `routectl_providers::openai_compat::wire_lift::content`, once per request, naming no title, source or text. Each removal is declared as a `dialect_field_strip` Remove of `/messages/<n>/content/<n>/citations`. An empty or null list is removed without a count. |
| Search blocks converted from an OpenAI reply that a client sends back in its history to a Claude-format target | The `foreign_search_result` drop class on the `anthropic`, `bedrock-invoke` and `bedrock-converse` lanes, counted once per request; `dropping search blocks converted from another provider's reply` at DEBUG on the lane's module. Each block is a declared edit. |
| An argument the chatgpt-oauth model returned as exactly `""` in a function call, at the top level, named in the called tool's `properties` and not in its `required` (complete and streamed responses). Tools whose schema has no `properties` are never filtered; api-key and bedrock-mantle are never filtered | The `codex_empty_optional_dropped` drop class, counted once per request however many arguments and calls it touched, and reaching the request's `translation_drops`; `dropping empty optional function call arguments` at DEBUG on `routectl_providers::openai_responses`, naming each call's tool and removed-argument count (`read_file:1`), never an argument name or value. For a Responses client the rewrite of `output[*].arguments` is a declared response edit. |
| The same unmodeled output item in a streamed response to a client that does not speak Responses, and any output item past the stream parser's per-stream cap of distinct output items, whatever the client, and any refusal part past the same cap, for every client format. A Responses client receives each unmodeled item once, when the upstream finishes it; the `custom_tool_call_input.delta` preview is not forwarded | The `output_item_unrepresentable` drop class, counted once per stream however many items it lost, and reaching the request's `translation_drops`. `dropping unmodeled output item the client dialect cannot carry` at WARN for the dialect loss; `output_item.added beyond cap; skipping` at WARN for the first item past the cap and at DEBUG after that. Both name the item type only, never the item body. `refusal part beyond cap; skipping` at WARN, once per stream, naming only the cap. All on `routectl_providers::openai_responses`. The finish reason is unchanged. |
| What of an Anthropic-shape document openai-responses cannot carry: a source kind outside base64, text, content and url; the non-text blocks inside a content source; a citations request (`citations` other than absent, null or `{"enabled": false}`) | The `document_source_unrepresentable`, `document_content_block_unsupported` and `document_citations_unsupported` drop classes, each counted once per request; the first two WARN on `routectl_providers::openai_responses`, the citations drop logs `dropping document citations request on Responses egress` at DEBUG. The document itself still ships as an `input_file`. |
| A client `temperature` or `top_p` reaching openai-responses, which sends neither on any auth surface | The `sampling_param_unsupported` drop class, counted once per request however many of the two the request carried. |
| A Responses client's `prompt_cache_options` or `prompt_cache_retention` withheld by openai-responses on an auth surface that does not accept it: `prompt_cache_retention` on chatgpt-oauth, and on bedrock-mantle any value other than a captured shape (`prompt_cache_retention` `"in_memory"` or `"24h"`; `prompt_cache_options` `{"mode": "explicit"}` with an optional `"ttl": "30m"`), withheld whole (api-key forwards both). A per-block `prompt_cache_breakpoint` openai-responses cannot put back: every one on chatgpt-oauth and bedrock-mantle, and on api-key one whose block was lifted into `instructions`, moved, or rewritten. A breakpoint on a forward-compat part rides inside that part: kept on api-key, taken off it on chatgpt-oauth, and taken off an `input_file` bedrock-mantle rebuilds | The `prompt_cache_field_withheld` drop class, counted once per request however many prompt-cache fields and breakpoints the request withheld, also when translation then fails; the text-block breakpoint drop is named at `routectl_providers::openai_responses=debug`, and so is each bedrock-mantle shape withhold (`prompt-cache value withheld, not a captured shape`, `reason=shape_rejected` and the `field` name, never the value). The fields from any other ingress are not forwarded and not counted. bedrock-mantle also gets no `prompt_cache_key` derived from the session key (a client or operator key still forwards); nothing is counted for that, since the client sent no field. |
| A top-level member of a Responses client request (or a library caller's `provider_extras`) outside the openai-responses allowlist, withheld by `chatgpt-oauth` and `bedrock-mantle`; on `api-key` only one naming a field routectl writes itself is withheld, every other one forwards | The `unknown_member_withheld` drop class, counted once per request however many members it withheld; each member is declared as a top-level Remove, and the count of withheld members is at `routectl_providers::openai_responses=debug`. A key from another ingress dialect is not forwarded and not counted here. |
| Members of a `cache_control` marker other than `type` and `ttl` (for example `scope`) that a lane cannot send: on anthropic-api, Bedrock Mantle Anthropic and Bedrock Invoke, a member whose beta routectl withholds from that lane for the request (`scope` needs a `prompt-caching-scope-*` flag; a flag the operator pins, and a request on the forwarded credential, keep it), or every member when the request comes from another client dialect; on Bedrock Converse, every member, since a `cachePoint` carries a TTL only | The `cache_control_members_dropped` drop class, counted once per request on the `anthropic`, `bedrock-invoke` and `bedrock-converse` lanes; each removed member is declared at its client path. Logged at DEBUG on the lane's module as `cache_control members dropped`, naming member names only, never values. The marker itself, its `type` and `ttl`, and every member the lane can send still ship. On Bedrock Converse the class also counts a whole marker on a later system turn that falls back to the lift into the `system` array (a later turn placed in a user message keeps its marker as a `cachePoint`); each such marker is declared removed at its client path and logged at DEBUG as `cache_control dropped from a later system-role turn lifted into the system array` with a `markers` count. |
| Members a client carried below the top level (on a message, a content part, a custom tool or a system block, or on a Responses `function_call` or `reasoning` input item) reaching an egress of another dialect: anthropic-api, Bedrock Invoke, Bedrock Converse, openai-compat, openai-responses, gemini. On openai-compat also, from any client, the `defer_loading` and unmodeled members of a custom tool in the Anthropic form (`name` at the top level), which is sent as a Chat function | The `foreign_dialect_extra` drop class on that lane, counted once per request (on every lane but gemini, one count with any foreign top-level key, which also counts on its own; gemini counts those keys as the `ingress_extra_withheld` policy action); each member and each foreign top-level key is declared as a Remove. Logged at DEBUG on the lane's module, naming `pattern/key` pairs and top-level key names only, never values: `client extras from another ingress dialect dropped` (anthropic-api, bedrock-invoke, bedrock-converse, openai-responses), `client extras this wire has no slot for dropped` (openai-compat), `carried members from another ingress dialect dropped` (gemini). |
| A tool or unmodeled input item openai-responses withholds on `bedrock-mantle`, which forwards only function tools and reviewed input item kinds: every other tool (hosted tools such as `web_search`, freeform `type:"custom"` tools, MCP and unknown tool types), every namespace container (its functions still forward flat), every member of a function tool beyond its typed ones, and every unmodeled input item whose kind or members are not on the reviewed list (for example `custom_tool_call`, `custom_tool_call_output`, `web_search_call`, `additional_tools`). The API-key and ChatGPT-OAuth lanes forward them as sent (a non-function tool's `cache_control` aside), except a Chat freeform tool (`{"type":"custom","custom":{...}}`) from any client but a Responses one, which they withhold under the same class with the WARN `dropping Chat freeform tools` unless the client forbade tool calls. A `tool_choice` naming a freeform tool the lane is not sent, or demanding a call when none of the client's tools is sent, is withheld too, under the same class | The `unknown_member_withheld` drop class, counted once per request with the lane's other withholds; each withheld tool and item is declared as a Remove at its client index. At `routectl_providers::openai_responses=debug`, counts only: `omitting unmodeled tools, namespace containers and tool members on bedrock-mantle` (`unmodeled`, `containers`, `tool_members`) and `omitting unreviewed passthrough input items on bedrock-mantle` (`items`). |
| Carried message, part and item members of a Responses client withheld by openai-responses on `bedrock-mantle`, which forwards none; on any auth surface, the members of a `function_call` or `reasoning` input item that does not ship with the identity the client gave it | The `unknown_member_withheld` drop class, counted once per request with the lane's other withholds; each member is declared as a Remove. On bedrock-mantle the count of withheld members is at `routectl_providers::openai_responses=debug` (`omitting carried item and part members on bedrock-mantle`). |
| An Anthropic `thinking.type` canonical reasoning cannot represent, reaching openai-compat, openai-responses, or gemini | The `thinking_type_unrepresentable` drop class, counted once per request on each lane; the WARN is the ingress `unrecognized thinking.type` line. |
| A Chat Completions assistant turn carrying both `reasoning` and `reasoning_content` with different non-null values: the ingress keeps the `reasoning` value and discards the other, reaching openai-compat | The `history_reasoning_value_conflict` drop class, counted once per request on the `openai-compat` lane however many turns conflict; each such turn is declared as a `history_reasoning_rename` Rewrite of `/messages/<i>/reasoning_content` at the client index. Equal values count and declare nothing. No log line. |
| Prior-turn assistant reasoning removed from openai-compat history with nothing sent in its place: `history_reasoning = "strip"`, the `auto` default on the `deepseek` and `vllm` dialects, the `auto` default on the `openai` dialect for a turn of a Messages or Responses client whose reasoning is all plain and unsigned, reasoning on a non-assistant turn under a preserving dialect, and plain text on an `openrouter` turn whose `reasoning_details` array does not hold it | The `history_reasoning_stripped` drop class, counted once per request on the `openai-compat` lane however many turns lose reasoning; each removal is declared as a `history_reasoning_strip` Remove of every reasoning key of that message, at the client index. A null or empty slot removed does not count. The strip also logs the existing WARN `assistant reasoning_content stripped from outgoing history` when the request carried reasoning, except on the `openai` dialect under `auto`, which logs no line. |
| Prior-turn assistant reasoning sent as plain text (a Chat client's `reasoning` or `reasoning_content`, or a library caller's `Message.reasoning`) reaching an egress that replays reasoning only as signed or encrypted blocks: anthropic-api, Bedrock Mantle Anthropic, Bedrock Invoke, Bedrock Converse, openai-responses (Bedrock Mantle included), gemini. A turn whose reasoning details or thinking parts already hold the same text loses nothing; its signed blocks replay as before | The `reasoning_plaintext_unsupported` drop class, counted once per request on each lane however many turns carry it (Bedrock Mantle Anthropic counts on `anthropic`, openai-responses Mantle on `openai-responses`); `plain-text history reasoning dropped` at DEBUG on the lane's module. Each removed slot is declared as a `history_reasoning_strip` Remove at `/messages/<client index>/<key>` for every key the Chat client wrote; a library caller's is declared at `/messages/<index>/reasoning`. A Chat request whose key the ingress did not record, or whose message index record no longer matches, is counted and not declared. |
| `thinking` withheld because the anthropic-api context-management emulation found no cached thinking for the history's tool calls (cold start, TTL eviction, or an entry over the size cap): the turn runs without thinking | The `context_management_thinking_withheld` drop class, counted once per request on the `anthropic` lane; `context_management: cache miss for tool_use ids` at DEBUG on `routectl_providers::anthropic_api`. The removal is declared as a `context_management_emulation` Remove of `/thinking`. A cache hit counts nothing. The emulated `context_management` key is declared removed only when every edit in it is `clear_thinking_20251015`; any other edit type is still removed with the key, and the wire check reports it. |
| A Responses client's `reasoning` sub-keys other than `effort` (`context`, `mode`, an unknown sub-key, or a `summary` with no active thinking to summarize) reaching anthropic-api, Bedrock Mantle Anthropic, Bedrock Invoke or Bedrock Converse, which have no slot for them. A `summary` of `auto`, `concise` or `detailed` ships as `thinking.display = "summarized"` beside active thinking and is not a loss; Anthropic has one summary setting, so the three values arrive alike | The `reasoning_controls_unrepresentable` drop class, counted once per request on each lane however many sub-keys are lost (Bedrock Mantle Anthropic counts on `anthropic`); `Responses reasoning controls dropped` at DEBUG on the lane's module. The remainder is declared as a `managed_extras_strip` Remove of `/reasoning` whether or not it counts. The router's `reasoning context/mode dropped` WARN still fires once per request for `context` or `mode`. |
| A client's request for one tool call at a time (`parallel_tool_calls: false`, or `disable_parallel_tool_use: true` in `tool_choice`) reaching Bedrock Converse or gemini, which routectl does not carry it to. The request still goes out and the reply may hold several calls | The `one_tool_call_not_carried` drop class, counted once per request on that lane, only when the request offers a tool the model may call; each form the client sent is declared as a `parallel_tool_calls_projection` Remove. `routectl_providers=debug` (`the client's one-tool-call-at-a-time setting was not sent; the reply may hold several calls`). |
| Gemini schema-keyword lowering and redacted-thinking drop; openai-compat non-text reasoning-detail drop | Gemini: their drop classes. openai-compat: `routectl_providers::openai_compat=debug`. |
| Feature-naming rejection with no matching template (`feature_naming_unmatched`) | `rc_feature_naming_unmatched_total` on the metrics snapshot. |
| Per-row capability warm-rebuild skips (`rebuild_skip`) | The `skipped_*` tallies on the INFO `warmed learned-capability registry from usage ledger` line; `routectl_router::capability_rebuild=debug` for the per-row reasons. |
| Calibration warm row-cap note | `rows_loaded` equal to `row_cap` on its INFO warm line. |
| Span close lines (`... close time.busy=... time.idle=...`), one per request and per inner span | `outcome` and `latency_ms` on the INFO `request finished` line, or `status` and `latency_ms` on the INFO [`request refused`](#request-refused-info) line of a request that failed before it was recorded. A successful request with no usage row, such as `GET /v1/models`, has neither. Any directive that lets some target log at DEBUG or finer, for example `routectl_cli::server::request_id=debug`, brings the lines back, at their span's own level, for every enabled span and not only for the named target. |
| Read-only polling access lines (`/health`, `/status`, the declared `/status/*` routes) | `routectl_cli::server::request_id=debug`. Unchanged snapshots from those polls are folded by the field-verdict gate (on change plus an hourly heartbeat). |
| Per-request cache breadcrumb (`cache=READ/PROMPT (PCT%)`) | `cache_read` and `input_tokens` on the INFO `request finished` line; `routectl_cli::handlers::usage_capture=debug` for the line. |
| A single unread cache write (`cache_auto_outcome` with `cache_read=0`) | `cache_write_tokens` and `cache_read` on the usage row; `routectl_cli::handlers::usage_capture=debug` for the line. 20 within an hour for one provider and model raise the `cache_auto_outcome` WARN, at most once per 24 hours. |
| Capability tail demotion with a supported alternative left (`route_away`, `capability negative de-prioritized this target to the tail`) | `routectl_router::router::feature_filter=debug`. The tail-only arm (the request survives only on the demoted target) stays WARN. |
| Upstream-reported unsupported capability (`upstream reported an unsupported capability`, target `routectl::feature_unsupported`) | `rc_feature_unsupported_total` on the metrics snapshot; `routectl::feature_unsupported=debug` for the line. A capability that is learned from it logs the `learn` WARN; the request's result is on `request finished`. |
| Token-count seat failure (`count_tokens seat failed; resilience class policy applied`) | `outcome` / `http_status` on the `count_tokens` operation's `request finished` line; `routectl_router::router::count_tokens=debug` for the class and debit. |
| anthropic-api cloak decision (`anthropic-api cloak applied to outgoing body`) | `routectl_providers::anthropic_api=debug`. Client content the cloak refuses or loses still logs its WARN. |
| Gemini content-filter finish on a 200 response (`gemini: prompt blocked on 200 surface`, `gemini: candidate blocked on 200 surface`) | The client receives `finish_reason` `content_filter`; `routectl_providers::gemini=debug` for the block reason. |
| Opaque SSE block stop summary (`anthropic SSE: opaque block closed`) | `routectl_providers::anthropic_api::sse_opaque=debug`. Cap and index-mismatch WARNs are unchanged. |
| Per-request drop of an auth-reserved `[models.X] header_extras` key (`ignoring auth-reserved header from [models.X] header_extras`) | The `auth-reserved header warning` advisory on `routectl_cli::server::router_build`, once at startup and once per accepted config reload; `routectl_router::router::overlays=debug` for the per-request line. |
| Boot and shutdown housekeeping: `watch target canonicalize failed (file may not exist yet) ...`, `config reload abandoned at shutdown ...`, the DST spring-forward note in `routectl usage` | `routectl_cli=debug`. `config reload abandoned at shutdown ...` belonged to the reload boundary write and is not logged by this version (see [Lines no longer emitted](#lines-no-longer-emitted)). |
