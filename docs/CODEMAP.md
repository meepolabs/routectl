# Codemap

File-tree map of every Rust source file under `crates/`, plus the
`scripts/` shell surfaces listed in the last section. Use this when you
know the kind of code you're looking for ("eventstream decoding",
"Anthropic content-block translation", "SigV4 signing") but not the
file path. For module-level architecture and dataflow, see
[ARCHITECTURE.md](ARCHITECTURE.md).

Each line is one file: path, then a one-line description of what the
file does. Test sidecars (`*_tests.rs` paired with a source file) are
omitted; cross-crate integration tests live under `tests/` and are
listed at the bottom of each crate.

## Ownership split: rows navigate, module docs explain

A row here answers exactly one question: which file do I open for X. Its
budget is 1-3 lines -- the path, the principal types or entry points, and
one responsibility clause. Behavior lives in the code: policy statements,
invariants, cross-helper relationships, and any claim about what the code
DOES belong in the module's `//!` doc (or the item's own doc comment),
where they are co-located with the code and reviewed with the diff that
changes them. Field lists are never enumerated here: name the category
and point at the struct.

A row longer than about three lines, or one making a behavioral claim, is
a defect -- it has no compiler, test, or reviewer pulling it along, so it
goes stale silently. Migration is opportunistic: rows narrow to this
budget as their files get touched, so longer rows below are legacy, not
license.

## routectl-core

- `src/lib.rs` -- crate root: module declarations and the crate's public
  re-exports (wire schema, `Error`, `Provider`, log and upstream-scrub helpers)
- `src/schema.rs` -- canonical wire types: `ChatRequest`, `ChatResponse`,
  `ChatChunk`, `Message`, `leading_system_turn_count` (length of the leading
  `Role::System` run), `MessageContent` (`has_non_text_part`),
  `ReasoningDetail`, `ReasoningConfig` (`OFF_EFFORT`, `is_off`,
  `is_off_effort`, `requests_reasoning`: the one "asks for reasoning" predicate
  the detectors and the egress withheld-control report share), `Usage`,
  `CacheCreation` (per-lifetime cache-write map: lifetime seconds -> tokens,
  capped at `MAX_CACHE_LIFETIME_ENTRIES`; wire serde in `cache_lifetime.rs`),
  `RequestProvenance`, the Anthropic-ingress native `thinking` carrier
  (`AnthropicThinking`, `ThinkingObject`), and the
  node-local `extras` carriers for unmodeled members on `Message`
  (`forwardable_extras`, `stays_in_place`; never serialized canonically), the
  `RoutectlInternal` carrier (resolved per-model knobs plus the
  transport-internal capture fields, never serialized to the wire -- see the
  struct's own docs for the field-by-field contract), incl. the Chat
  ingress's per-message record of the client's reasoning key
  (`chat_reasoning_keys`, by client index; `ChatReasoningKey::keys` names the
  wire key or keys) and client message indices, and
  `responses_cache_breakpoints`: the `ResponsesCacheBreakpoint` records
  (text-block ordinal, text digest, verbatim value, client pointer) the
  Responses ingress takes off client content blocks, and
  `responses_namespaces` (`ResponsesNamespaces`: the flattened Responses
  namespace members, containers and collisions), `responses_item_members`
  (`ResponsesInputItemMembers`: unmodeled `function_call` / `reasoning` input
  item members by `call_id` / `id`), `responses_item_order`
  (`ResponsesTurnItems`: which client `input[]` items each message holds, in
  the client's order) and `responses_developer_turns`
- `src/beta_assembly_report.rs` -- `BetaAssemblyReport`: clone-shared
  per-attempt slot where an anthropic-vocabulary egress records the
  `BetaAssembly` it computed at header / bag assembly (the beta floor it never
  withholds and the body-implied set it re-adds); last record wins; the
  router installs a fresh one on every complete, stream and count_tokens call
- `src/provider_kind.rs` -- the two provider-kind vocabularies: `config::*`
  (the family token a `[providers.X]` entry's `format` derives, which the
  usage ledger persists) and `trace::*` (the
  `provider_kind=` token providers log), plus `trace_kind` mapping each
  `EgressKind` to its trace token
- `src/translation_report.rs` -- `TranslationReport`: clone-shared per-attempt
  slot where an egress records a tool it withheld or could not translate, as a
  closed `TranslationReason` (`HostedToolWithheld`, `TranslationRejected`)
  carrying only the date-stripped `TranslationKey`, never a label, URL or
  header; deduped, first-seen order; skipped for background probes. A second
  slot (`record_withheld_capability` / `take_withheld_capabilities`, keyed by
  `TranslationKey::from_capability_key`) carries the request controls a
  finished body went out without
- `src/request_observation.rs` -- `RequestObservation`, the content-free
  per-request observation slot shared across fallback hops: `begin_attempt`
  (called by the dispatch walk before each provider call: keeps that call's wire
  surface, adds its model to `TriedModel`), `TriedModel` (none, one or several
  models were called; a skipped target does not count), `note_unreadable_reply`
  (counts a reply under the wire surface of the call that got it),
  `note_wire_changes`, `ServedIdentity`,
  `SkipCounts` (`add_skip`), `WalkCounts` (`set_walk_counts`), the lost content
  kinds, `note_odd_event` (an upstream event that contradicted its stream with
  no loss to show), `snapshot`
- `src/config_dir.rs` -- the shared routectl config-folder rule: pure
  `config_dir_from` (absolute `XDG_CONFIG_HOME`, else absolute home +
  `.config`, joined with `routectl`; empty or relative counts as unset; on
  Windows the home is `HOME` when absolute, else `USERPROFILE`) and the env
  binding `config_dir`; both return `None` when nothing resolves (no relative
  fallback). The cli, router, auth and the providers cookie jar resolve
  through it
- `src/config_dir_census_tests.rs` -- the config-folder census: fails when a
  source other than the two owners `routectl-core/src/config_dir.rs` and
  `routectl-cli/src/config_folder.rs` and the one test fixture
  `routectl-testkit/src/child_process.rs` (each matched by exact path under
  `crates/`, so a nested lookalike is still scanned) names
  `XDG_CONFIG_HOME`, `APPDATA`, `USERPROFILE`, a
  `.config` literal (followed by `"`, `/` or `\\`) or `dirs::`, skipping test
  files and inline test modules. A small lexer finds each module's closing
  line, ignoring braces in comments (nested too) and string, raw-string and
  char literals, and panics on a module that never closes
- `src/upstream_scrub.rs` -- `scrub_upstream_text`, `scrub_upstream_value`,
  `upstream_text_for_log`, `names_aws_principal`, crate-internal
  `ends_every_span`: credential redaction of upstream-authored text; one
  blank class every rule skips (`blank_run_len` / `blank_len` /
  `escaped_blank_len` / `is_blank_char`: whitespace, every
  `is_hidden_or_control` character, and their JSON escapes, surrogate pairs
  included); the user part of an address may run past a `?` or `#`
  (`AddressRun`, one shared scan per run of address characters)
- `src/warn_dedup.rs` -- `CappedWarnSet<K>::admit`: the bounded warn-once
  dedup decision shared by the cli's `proxy::metrics::WarnOnce` and
  `server::cc_pin_drift` and the router's wire-check WARN. Decides only --
  it emits nothing itself
- `src/wire_check/mod.rs` -- wire-check contract root: content-free types for
  comparing a client's request body with the body routectl sent upstream on
  the same attempt; module-scope deny of indexing/unwrap/expect/panic
- `src/wire_check/path.rs` -- `WirePath`: sanitized RFC 6901 pointer
  (non-token segment -> `*`, depth 8, 256 bytes, coarsened on overflow;
  remembers index / masked-key segments for wildcard matching; `pattern`
  renders them as `*`; `KeyScope` holds the rule which keys a client, its
  user or a tool chose, also for `outline`; `keyword_scope`, the scope of a
  schema keyword's value, also for `log_safe`)
- `src/wire_check/edits.rs` -- `DeclaredEdit` (site, pointer pattern,
  `EditKind`) with the blanket-container refusal, RFC 6901 segment
  validation and one-segment `*` matching (index or masked key only, never
  a coarsened path); `DeclaredEdit::scalar_rewrite` (a Rewrite that explains
  only a changed scalar, so it may name a container) and
  `DeclaredEdit::text_to_user_message` (one that explains only a text sent as a
  Responses list of one user message holding it);
  `DeclaredEdit::relocate_element` (a Relocate that names the index its array
  element is sent at); closed `EditSite`
  (request- and response-side sites, incl. `ResponsesNamespaceStamp`),
  `PathClass`,
  `RejectionProvenance` label sets
- `src/wire_check/lane.rs` -- `IngressDialect` (with `of_provenance`),
  `EgressKind`, `Lane::of`
  (FIDELITY iff same wire dialect), `LaneClass`, `Leg`; static labels;
  `forwards_unknowns` (does this request's carried unknown members ride this
  egress), the request-leg same-dialect decision; `captures_stream_unknowns`
  (does a stream parser keep unmodeled reply members: FIDELITY lanes only)
- `src/wire_check/diff.rs` -- `diff`: total structural compare of two
  `serde_json::Value` bodies into content-free `Finding`s (`WirePath` +
  `PathClass`); FIDELITY order-aware array alignment with declared-edit
  suppression (scalar-only rewrites matched against changed scalars only, and
  one that names a form only when the value was sent in it; an
  array sent where the client sent nothing is walked element by element when
  an Add names one of its elements by index; an array whose Relocates name
  destinations that together reorder it is put in that order first, tests in
  `diff_moves_tests.rs`) and Relocate pairing, TRANSLATION top-level unconsumed
  extras (a key carried in the Converse field bag, `CONVERSE_FIELD_BAG`,
  counts as consumed); depth 64 / 200k-node budget sets `DiffOutcome.truncated`
  and keeps the differences already found
- `src/wire_check/outline.rs` -- `outline`: a client body and its
  `IngressDialect` to an opaque `RequestOutline` (versioned text of at most
  4 KB) or a closed `OutlineError`; size, depth and node limits checked before
  the parse, depth and nodes again on the parsed value. The text holds listed words, counts, size ranges and top-level
  setting names that pass the `path.rs` key rule. Called by the cli's
  `handlers/problem_report.rs`. `outline_bodies_tests.rs`,
  `outline_planting_tests.rs` and `outline_reader_tests.rs` are the helpers
  (sample bodies, planted markers, a request written from an outline) other
  crates' tests share under `test-utils`
- `src/wire_check/outline/words.rs` -- the fixed word lists (roles, kinds,
  members) an outline may show; any other word is `other` or counted
- `src/wire_check/outline/shape.rs` -- one message, tool or setting as kinds,
  known members and size ranges, with `KeyScope` deciding which keys are open
- `src/wire_check/outline/layout.rs` -- sections, numbered shapes and their
  compressed order; cuts whole lines to the limit (order, tools, the rest)
- `src/wire_check/change.rs` -- `WireChange`: the undeclared differences of one
  lane, leg and class, with up to eight masked `WirePattern`s, kept per request
  beside the wire-loss count
- `src/wire_check/carriage.rs` -- `IngressWire`, clone-shared per-attempt
  `WireTap` with per-direction slots (request `deposit` / `declare` drained by
  `take_request`; response `deposit_response` / `push_response_frame` /
  `finish_response_stream` / `declare_response` drained by `take_response`;
  test-utils drop-on-deposit hook on the request leg); admission, the
  response check and the response fold are fixed at creation and ride the tap
  (`admitted` / `checking_response` constructors, `folding_response` builder;
  `is_admitted`, `checks_response`, `folds_response`); opaque `TapContents` and borrowed
  `AttemptRecord` read per `Leg`; no Debug renders body bytes
- `src/wire_check/assemble.rs` -- `StreamAssembler`: folds one streamed
  response, per `SseFrame` (SSE `event:` name + `data:` text), into the
  dialect's non-streamed body; `finish(StreamExit)` returns `Complete` only
  after the terminal frame, else `Incomplete(IncompleteReason)`
  (disconnect, cancelled, render_failure, upstream_error, budget); byte cap
  and a retained-node cap charged before each store; a failure frame after
  the terminal still fails; no Debug renders content
- `src/wire_check/assemble/anthropic.rs` -- Messages fold: blocks by index,
  `input_json_delta` joined and parsed, `message_delta` stop fields + usage
- `src/wire_check/assemble/chat.rs` -- Chat Completions fold: per-choice
  message, tool-call arguments joined by index, last usage; terminal once
  every choice finished or at `[DONE]`; error chunk fails the stream
- `src/wire_check/assemble/responses.rs` -- Responses fold: response
  snapshot envelope, `output` rebuilt from item / part / delta events by
  index; `response.incomplete` (a cutoff) closes like `response.completed`;
  failed, cancelled and error fail the stream
- `src/schema_opaque.rs` -- transport-internal `OpaqueSseEvent` carrier for
  upstream stream events the canonical chunk does not model: Anthropic-API
  `ContentBlock*` raw bytes and whole Responses `OutputItem` JSON values;
  carriage variants `UnknownEvent`, `UnknownBlockDelta` and `KnownEventExtras`
  for same-dialect stream events and members
- `src/upstream_meta.rs` -- transport-internal `UpstreamMeta` carrier
  (skip-serialized on `ChatResponse`/`ChatChunk`) for non-canonical upstream
  metadata; today the provider-namespaced `AnthropicUnifiedQuota` (the
  `anthropic-ratelimit-unified-*` quota/overage family, raw strings + `extras`
  forward-compat + `is_overage()`) and `CodexQuota` (the `x-codex-*` family:
  `active_limit`, `primary_used_percent`, `primary_reset_at` + `extras`),
  `OpenAiChatEnvelope` (`openai_chat`: fingerprint plus unmodeled chunk and
  per-choice members), `ResponsesEnvelope`
  (`openai_responses`: the upstream `message` item id and `created_at` a
  Responses ingress echoes, the `message_part` a streamed text or refusal
  belongs to (read via
  `responses_message_part`), a whole reply's `message_items`
  (`ResponsesMessageItem`, `ResponsesMessagePart`), its unmodeled top-level
  `extras` and `ResponsesItemMembers` by item id / call_id, or
  `message_by_ordinal` for a message item not keyed by its id
  (`insert_message`, `message_members`), plus `output_text` part members,
  field-wise `merge`), the mark that the parser put a reply's searches and
  citations in the client dialect's form (`converted_search`),
  `MessageItemKey` / `MessageItemKeys` (the parser's per-response message item
  identity),
  `wire_dialect` (the dialect a parser read the body in) with
  `renders_unknowns` (may a render emit response members so stamped: the
  response-leg same-dialect decision), the upstream refusal mark
  (`refusal`, `refused`, `without_refusal`), plus
  `OpeningUsage` (an Anthropic-shape stream's first-event input + disjoint
  cache fields, exact, with `OpeningUsageOrigin` wire label, `observed_at` and
  `from_vendor_endpoint` (first-party host or InvokeModel vs any compatible
  endpoint);
  never rides canonical `ChatChunk.usage`), and `UsageInputSource` (per-chunk
  provenance of the canonical usage's prompt count: `ExplicitFinal`,
  `VendorOpening`, `ProxyOpening`, `InterimCarry`, `PartialFinal`;
  `is_terminal_evidence`
  holds for the first two; absence means unknown) with
  `usage_from_vendor_endpoint` beside it (the parser read the usage from the
  first-party host or AWS Bedrock; `None` means not established). `merge` combines a
  response-head quota carrier with a stream-body carrier; `has_quota_family`
  is the quota consumers' test (opening usage or a usage source alone is not
  a quota reading)
- `src/upstream_reason.rs` -- `#[non_exhaustive] UpstreamReason`
  (`CredentialExpired` / `CredentialInvalid`): the typed reason an upstream
  gave for a rejection, carried on `Error::Upstream` beside the failure class
  (never changes it: both still classify `Auth`); `as_str` is the single
  kebab-case token source (`credential-expired` / `credential-invalid`) and
  `from_token` matches exactly, `None` for an unknown token. Additive only;
  an absent reason means unclassified
- `src/failure_scope.rs` -- `#[non_exhaustive] FailureScope` (`Target` /
  `Account` / `Endpoint` / `Model`: how far an upstream failure reaches) and
  the closed recognizer `ScopeRow` (`anthropic-bare-rate-limit`), each row
  with `const fn scope()` / `retryable()`; carried on `Error::Upstream` via
  `with_scope_row` / `scope_row()`, a separate axis from `UpstreamReason`.
  `as_str` / exact `from_token`; both re-exported at the crate root; additive
  only; an absent row means target scope
- `src/eligibility.rs` -- closed `EligibilityReason` (`credential_unusable`,
  `account_parked`, `breaker_open`, `rate_limited`, `capability`,
  `context_window`): why a target was locally ineligible, carried on
  `Error::LocallyUnavailable`; `ALL`, frozen client-facing tokens via `as_str` /
  `from_token`, `is_request_only` (the last two), and an explicit `priority`
  (credential unusable highest, context window lowest)
- `src/finish_reason.rs` -- `nearest_openai_finish_reason`: the OpenAI finish
  reason nearest to a Claude or Bedrock stop reason the parsers pass through,
  shared by the Chat and Responses renders;
  `finish_reason_word`, its fixed word for a log line, and `is_refused_or_cut`,
  whether it ends a reply that needs no content
- `src/refusal_reason.rs` -- `#[non_exhaustive] RefusalReason`: the closed
  register of local-refusal reasons, with `as_str` / `from_token` tokens,
  `ALL` (a fixed-size array of every variant), and the per-reason
  `failure_class`; each variant's doc names the sites that raise it, by symbol
- `src/reply_defect.rs` -- why a reply could not be read, holding no value of
  it: `ReplyDefect` (member path plus missing or found / expected type, or the
  place JSON text broke), found by a second read through a deserializer whose
  error type is the defect; `read_reply`; `ReplyFault`, the text of
  `Error::Streaming` / `NormalizeResponse` with its known cause, whose Debug
  shows the defect in place of the text; `StreamFailureKind`, the `kind` of the
  stream-error log line. Read through `Error::reply_defect`,
  `Error::is_refused_reply` and `Error::stream_failure_kind`
- `src/source_walk_tests.rs` -- (test-only) the shared production source
  walk: `production_files` (every file a non-test build of a shipped crate
  compiles, from its roots and kept `mod` declarations) and `is_test_only`
- `src/refusal_reason_census_tests.rs` -- the census weld over the shared
  source walk: fails when a `RefusalReason` variant has no production
  reference outside the defining file
- `src/doc_link.rs` -- `doc_link!(file, anchor)`: the `#[macro_export]`
  macro every printed pointer at a docs page uses; expands to a literal blob
  URL at the `v<version>` tag of the calling crate; its test sidecar resolves
  each call's anchor to one heading and fails on any other production
  literal naming a `.md` file
- `src/content_part.rs` -- typed `ContentPart` enum
  (text/image/image_url/file/document/tool_use/tool_result/thinking/redacted_thinking
  (plus the `Other` catchall)) for `MessageContent::Parts`;
  `is_known_part_tag` names the typed shapes' wire tags; `image_file_id` reads
  the id of an image named by an uploaded file
- `src/carrier_projection.rs` -- extras-inclusive identity of canonical nodes
  (`projection_bytes`, `write_projection`, `RequestPrefix`): canonical JSON
  with each node's carried members merged, typed and managed names reserved
  (a lifted Chat function's own members under their own namespaces);
  for fingerprints and comparisons only, never a wire form
- `src/content_part_de.rs` -- the single-pass `Deserialize` for
  `ContentPart` (and `KnownContentPart`): a known shape takes its typed
  members and keeps every other member in the variant's `extras`; anything
  else falls to `Other`
- `src/member_slots.rs` -- one-pass split of a JSON object's members into
  named typed slots and a leftover map, for the extras-capturing deserializers
- `src/message_extras.rs` -- `split_message_extras`: the ingress pre-pass
  that moves members `Message` does not model out of each raw message,
  one map per message
- `src/system_content.rs` -- typed top-level `system` field (flat string OR
  array of `SystemBlock` with per-block cache_control); `is_blank` is the
  shared egress screen that keeps a meaningless `system: ""` off every wire
- `src/tool_def.rs` -- typed `ToolDef::Custom(CustomTool)` +
  `ToolDef::Other(Value)`; the `ToolDef` deserializer lifts an OpenAI Chat
  function into `Custom`, keeping its unmodeled members (`ChatFunctionForm`,
  `chat_function_value`); `from_responses_function` lifts a flat Responses
  function, and `responses_namespace_members` reads a namespace container;
  `is_chat_freeform_tool` recognizes a Chat freeform tool (kept in `Other`)
  and `holds_freeform_tool` one in either form, or a namespace container
  holding one; `FreeformLoss` says what an egress without a form for them
  leaves out of a request (tools, a choice, past items), and
  `choice_names_left_out_freeform` / `demands_a_call_without_tools` whether a
  `tool_choice` goes with them; `left_out_selection` is the non-function tool a
  choice selects and the body leaves out; `is_hosted_search_type` /
  `is_hosted_search_tool` recognize a provider-run web search tool;
  `offer_chat_search` / `chat_search_option` / `offered_chat_search` are the one
  a Chat request's `web_search_options` offers; `choice_names_search` /
  `choice_leaves_only_search` say whether a `tool_choice` or its allowed-tools
  list demands that search, for routing and for every body; `AllowedTools` reads
  that list in either client shape (its mode, the declared tools it allows, the
  entries that allow one), `choice_selects` says whether a choice means a given
  declared tool of its own format, and `choice_without_entries` takes entries
  out of a list
- `src/tool_def_search_choice_tests.rs` -- what each shape of `tool_choice` says
  of the hosted web search, and which tools a list allows
- `src/tool_pairing.rs` -- `validate_tool_pairing`: pure, read-only check
  that every tool call has exactly one result (keyed on correlation id across
  `tool_calls`, typed / passthrough tool parts, and `tool_call_id`;
  chronological, segment-local); reports the first defect as
  `ToolPairingError` (a `ToolPairingDefect` class plus bounded message / item
  indexes, no ids or content) and leaves the consequence to the caller. An
  empty or absent id names nothing: such a call awaits no result, and such a
  result inside an open call segment is `EmptyResultId`
- `src/cache_control.rs` -- Anthropic `CacheControl` type (unmodeled marker
  members ride `members`, never read by the validator), STRUCTURE-ONLY
  breakpoint validator (4-cap, 1h-before-5m TTL ordering; unrecognized `type`
  / `ttl` values forward verbatim -- marker vocabulary is upstream's to
  define); `CacheBreakpointSource` trait
  (single source of truth for the tools->system->messages->top-level
  breakpoint walk) with the `ChatRequest` impl, `validate_source` (validate
  any source), `FrozenFloor` + `compute_frozen_floor` (count + positions of
  caller-supplied breakpoints, reusing the same walk; consumed by the
  dispatch-path auto-emitter); `mutable_suffix_start` (the cache-safe
  mutable-tail boundary -- the message index strictly after the last caller
  breakpoint; `None` when the whole request is frozen; consumed by the context
  reducer); `front_breakpoint_slot` -> `Option<FrontSlot>`
  (`LastSystemBlock{block_index} | LastCustomTool{tool_index}`, carrying the
  resolved index so the injector never re-derives the rule; prefers System
  because a tools-slot marker can be dropped during assembly; the System
  anchor is the last WIRE-ELIGIBLE block per `system_block_is_wire_eligible` /
  `eligible_system_block_index`, falling back to tools when every block is
  blank; `None` for a flat-string system with no custom tool -- never lifts
  `Text -> Blocks`), whose slot is never a message-part position
- `src/context_reduction.rs` -- lossless, cache-safe JSON-whitespace minifier
  over a request's mutable message tail: `minify_json_whitespace` (custom byte
  lexer dropping insignificant whitespace outside string literals; lossless,
  never a serde reparse), `apply_json_minify` (drives the minify over
  `tool_result.content` / `tool_use.input` JSON-valued strings at or after
  `mutable_suffix_start`), `ReductionOutcome` (`NoMutableTail` /
  `NothingToStrip` / `Applied`) + `ReductionDelta` (`strings_minified` /
  `bytes_saved` / `est_tokens_saved`)
- `src/volatile.rs` -- structural volatile-content detector over a request's
  stable cacheable prefix (system text + tool name/description):
  `scan_volatile` (pure, non-mutating) returns a `VolatileReport` with
  `VolatileConfidence` (None/Low/High) + matched `VolatileKind`s
  (Uuid/Timestamp/Jwt/HexBlob); HIGH (`is_high_confidence_veto`) is the
  non-mutating veto for auto-cache emission, LOW is warn-only.
  `scan_caller_prefix_advisory` (pure, non-mutating) is a separate WARN-tier
  pass over the CALLER-cached region (tools/system/leading messages up to the
  caller's final breakpoint), returning a `CallerPrefixAdvisory` of
  `CallerPrefixFinding`s (HIGH kinds only) for the dispatch-path advisory WARN
- `src/reasoning_dialect.rs` -- crate-neutral `ReasoningDialect` +
  `HistoryReasoning` enums carried on `RoutectlInternal`
- `src/reasoning_envelope.rs` -- std-only string codec making a reasoning
  artifact self-describing when it crosses a dialect with no slot for its id
  and scheme: `wrap` (closed `rctl1` version prefix + `.`-separated scheme/id,
  blob copied verbatim) and `unwrap` (TOTAL parse -- malformed, truncated,
  unknown-version, non-token-field, or empty-blob input returns `None`, never
  errors, never panics). Stateless, so continuity survives restart, unbounded
  sessions, and multiple router instances. The unwrapped `(scheme, id)` is
  CLIENT-CONTROLLED and is a HINT, never an authorization -- carry-vs-strip
  policy lives in the callers. `SEPARATOR_ABSENT_FROM_PROBED_BLOBS` pins the
  observed blob prefixes the `.` separator choice rests on
- `src/replayed_reasoning.rs` -- which reasoning of a message a Responses lane
  is sent (`is_replayed_format`, `replayed_envelope`, `sent_signature`,
  `sends_encrypted_reasoning`) and its removal (`remove_replayed_reasoning`),
  read by the Responses egress and by the router's replay repair
- `src/reasoning_format.rs` -- forever `ReasoningDetail.format` tag vocabulary
  (`OPENAI_RESPONSES_V1` recognized-but-never-emitted, plus lane-faithful
  `CODEX_OAUTH`/`OPENAI_APIKEY`/`BEDROCK_MANTLE`) + the pure predicates every
  consumer shares: `is_responses_family` (family test, never `==`),
  `scheme_of` -> `ReplayScheme` (Codex/Mantle/Gray validator family), and
  `is_replayable(detail, lane)` -> `Replayability` (Carry/Strip/Gray). Also
  `ANTHROPIC_CLAUDE_V1`, `DEEPSEEK_V1`, `VLLM_REASONING_V1` and which text
  of a detail a client is shown, one answer for the renders and the Chat lifts:
  `shown_reasoning_text`, over
  `renders_reasoning_format`, `signed_claude_thinking` and
  `is_redacted_claude_thinking`
- `src/reasoning_ingest.rs` -- `normalize_reasoning_detail_payloads`, the
  inbound reasoning-vocabulary normalization BOTH ingresses run after
  deserialization. `ReasoningDetailKind` serde-aliases the Anthropic block
  names (`thinking` -> `Text`, `redacted_thinking` -> `Encrypted`) so a
  client echoing an assistant turn in Anthropic vocabulary is not rejected;
  this moves the Anthropic `thinking` payload key onto canonical `text`,
  which the aliases alone cannot do. Shared, not duplicated per ingress:
  the defect it closes was the two dialects drifting apart on which
  vocabulary they accept. Read-only scan first, `Arc::make_mut` only when a
  rewrite is due, so the common request pays no message-buffer copy
- `src/reserved.rs` -- `is_canonical_request_key` allowlist guarding
  extras-merge from clobbering `ChatRequest` fields
- `src/capability.rs` -- shared capability-key vocabulary (`WEB_SEARCH`,
  `COMPUTER_USE`, `STRUCTURED_OUTPUT`, `PROMPT_CACHING`, `THINKING`,
  `REASONING_REPLAY`, `FORCED_TOOL_CHOICE`, `WELL_KNOWN_CAPABILITY_KEYS`, and
  `MODEL_ACCESS`, which only the router adds) so the router's `feature_keys.rs` pre-filter
  and the learned-capability registry key off identical strings; open-ended,
  documents only the well-known subset. Also the versioned, internal
  evidence-class tokens
  written verbatim to the capability ledger and read back open-set-tolerant on
  replay (`SCHEMA_PARSE`/`SCHEMA_MISMATCH`,
  `SEARCH_BLOCKS`/`SEARCH_ABSENT_FORCED`, `CACHE_HIT`, `THINKING_BLOCKS`,
  `BETA_ACCEPTED`),
  collected in `EVIDENCE_CLASSES` with the `is_known_evidence_class`
  membership predicate the warm rebuild uses to fail closed on an unrecognized
  class, and outside that set `RECHECK_REFUSED`, the class of a `broken` row
  for a refused re-probe. Also `normalize_capability_key` (the learned-capability storage
  canonicalizer: strips the bedrock bag prefix then takes the first segment,
  else passes the key through unchanged, raw string as the final fallback) and
  `SignalTier` (`as_str` -> `"self-identifying"` / `"inferred"`, `parse` ->
  `Option`, the persisted signal-tier contract mirrored by the usage
  learn-event row's CHECK set and read back open-set-tolerant on warm
  rebuild). Also the durable read-model contract enums, each with a
  versioned, internal `as_str` token and an open-set-tolerant parse that never panics on an
  unknown token: `FailurePhase` (`"f1"`/`"f2"`/`"f3"`, `parse` -> `Option`),
  `EvidenceSource` (`"live"`/`"probe"`, `parse` -> `Option`), and `Verdict`
  (`Assumed(bool)`->`"assumed"`, minted by nothing and kept so older ledger
  rows read back, `VerifiedWorking`->`"verified"`,
  `LearnedBroken(FailurePhase)`->`"broken"`, `SuspectIgnored`->`"suspect"`,
  `Cleared`->`"cleared"` (a probe-settled negative removed on warm rebuild),
  `Unknown`->`"unknown"`; `broken_phase` exposes the phase of a learned
  negative; reconstructed for ledger replay via `from_parts(token, phase,
  prior)` which reads the sibling columns -- unknown token or a data-carrying
  token missing its sibling column yields `Unknown`, never a fabricated
  phase/prior). The bool and phase carried by the data variants live in
  sibling ledger fields, not in the verdict token. Also
  `requests_structured_output(tools, provider_extras, response_format)`, the
  one constrained-decoding predicate the router's feature keys and every
  egress's withheld-control report read
- `src/cache_lifetime.rs` -- the cache-write lifetime grammar
  (`parse_cache_lifetime`, `parse_cache_lifetime_member`,
  `format_cache_lifetime`) and `CacheCreation`'s wire serde
- `src/cache_decision.rs` -- the frozen cache-injection decision vocabulary:
  the ten tokens the usage ledger's `cache_front_decision` /
  `cache_terminal_decision` columns hold
  (`AUTO_EMITTED`, `CALLER_SUPPLIED`, `VOLATILE_VETOED` and the seven
  `AUTO_SKIPPED_*` decline reasons). The `cache_auto_decision` log emits all but
  `AUTO_SKIPPED_K_BELOW_BREAK_EVEN`, which is only in rows older versions wrote.
  Production code names the individual
  consts (the router's emitter, the cli capture's thrash signal); the
  exhaustive `CACHE_DECISION_TOKENS` list compiles only under `test` or the
  `test-utils` feature, for tests that check another surface covers every
  token. Single source for the spelling: the
  router's `CacheInjection::strategy_str` maps its variants onto these consts
  instead of holding literals, so the emitted token and a reader's expectation
  cannot drift. CLOSED vocabulary (the emitting enum is exhaustive) and a
  forever contract -- each token is written verbatim to a ledger column, so a
  rename silently re-classifies every historical row. routectl-usage's read
  side keeps a deliberate leaf-preserving MIRROR of the suppression token
  rather than importing this crate; agreement is pinned behaviorally in
  routectl-cli
- `src/provider.rs` -- `Provider` trait every backend implements
  (normalize_request/response/chunk + complete + stream + the 401 recovery
  hooks `on_auth_failure` and `on_credential_rejected`, the latter for a
  credential the upstream named invalid);
  `async fn probe(&self) -> ProbeOutcome` is the free reachability check the
  diagnostics surfaces call (defaults to
  `UnsupportedFreeProbe`, so a backend opts in by overriding it).
  `ProbeOutcome` (`#[non_exhaustive]`: `Reachable` / `AuthFailed(String)` /
  `Unreachable(String)` / `UnsupportedFreeProbe` / `Skipped(String)`) is the
  display-safe result enum -- every payload is an operator-facing message,
  never a token/path/env value -- consumed by `routectl-router`'s doctor types
  and re-exported from there
- `src/token_source.rs` -- `TokenSource` async trait (`Arc<dyn TokenSource>`
  per-provider) + `StaticToken` default impl; lets OAuth refresh rotate
  without daemon restart. `credential` returns a `Credential` (token plus an
  optional `CredentialIdentity`: the stored login's account and session ids);
  `on_credential_rejected` answers an `AuthRecovery` (`Renewed` /
  `NotRenewable`)
- `src/cloud_project.rs` -- `CloudProjectCache` async trait (`Arc<dyn
  CloudProjectCache>` held by a provider so the Cloud Code project id resolves
  lazily instead of being baked in at construction): `get` / `put` /
  `clear_if_matches` (compare-and-clear, race-safe -- a late stale-id failure
  never wipes a fresh id a concurrent request already re-resolved);
  `InMemoryProjectCache` default impl; lives in core so `routectl-providers`
  avoids the `SecretRef`/`SecretStore` surface (the auth-crate
  `OAuthStoreProjectCache` is the persistent adapter)
- `src/converse_errors.rs` -- `strip_converse_errors_prefix`: removes at
  most one Bedrock Converse `The model returned the following errors: `
  wrapper, untrimmed; the single definition of that literal
- `src/safe_token.rs` -- `is_safe_token`: shape gate for one token lifted
  from an upstream error message
- `src/log_safe.rs` -- `sanitize_for_log`, the `trace_*` body helpers,
  `redact_error_body_text`, `redact_parsed_error_body` (the same for a body
  already parsed), `sanitize_upstream_body*`, `upstream_excerpt_for_log`
  and the env-only log knob resolvers and boot status lines: log-safe
  rendering of untrusted text; also `render_operator_name` /
  `render_operator_text` (terminal-safe operator-written names, every
  `is_hidden_or_control` character removed), `is_hidden_or_control` (the
  one control / format / separator / default-ignorable character table, also
  the cli log sink's escape set), `bound_for_scrub` (the
  `MAX_ERROR_BODY_BYTES` cut stepped back so no scrub span is split) and
  `MAX_PROVIDER_NAME_BYTES`; `redact_prompts_in` is the prompt-redaction
  walker, which also redacts tool-call payloads and text on typed items
  (Responses, Chat, Anthropic and Gemini item kinds), the pages a web search
  found or a fetch opened, the place and options a client gives a search, cited
  text and its index, and a bare-string top-level Responses `input`; `Place`
  tells where a body holds a JSON schema, whose property names stay readable.
  A block is known by its `type` or by the member that holds it; file names are
  hidden by block kind and in `file_search_call` results. The encoded request
  of a Bedrock token count shows its length alone, whatever the setting.
  `redact_error_body_text` and `redact_parsed_error_body` are the form of an
  error body that is carried and sent to a client, and never read the setting;
  `hidden_error_text` is the log form under it, `ErrorPart` says where an
  error's labels stay readable, and `upstream_words_for_log`,
  `upstream_label_for_log` and `failed_read_for_log` apply it to one text, one
  label and one failed typed read
- `src/parsed_error_body.rs` -- `ParsedErrorBody`: the single capped parse
  of an upstream error body carried on `Error::Upstream` (read via
  `Error::parsed_body`), plus its envelope / `error.*` accessors and
  `upstream_message_or_excerpt`; `UpstreamBody` pairs the text with the parse
  of exactly that text, built by `new` (parses it), `from_parse` (keeps a
  parse the caller already made, under the same cap and shape rule) or
  `error_envelope` (a synthesized `{"error":{"message":..}}` with its parse)
- `src/test_utils.rs` -- single source of truth for the cross-crate
  contract-test fixture builders (`scenarios::*`, `user_msg`,
  `get_weather_tool`); gated behind `#[cfg(any(test, feature =
  "test-utils"))]` so it never ships in a release build; re-exported by both
  `routectl-providers/tests/common/mod.rs` and
  `routectl-cli/tests/common/mod.rs`
- `src/identity/mod.rs` -- provider identity-header module root; one canonical
  home for the compiled HTTP-fingerprint constants and default-header builders
  (`pub mod codex; pub mod anthropic; pub mod antigravity;`), plus
  `is_exact_https_host_in(base_url, hosts)`, the https / no-userinfo /
  no-explicit-port / exact-host test the provider descriptor's vendor host
  rows read
- `src/jwt.rs` -- `decode_payload`: unverified JWT payload decode, hints only
- `src/identity/codex.rs` -- shared codex CLI HTTP fingerprint (UA,
  originator) + `default_identity_headers()` (originator and version);
  consumed by the openai-responses egress client, the routectl-auth OAuth
  refresh client and the usage poll, so their requests do not drift from real
  codex traffic. `login_residency` is the region header's one value: the region
  the login's access token names, or none, and then the header is not sent. The
  version is threaded
  through one typed `CodexIdentity` (`version` + derived `user_agent()` +
  `identity_headers()`; `Default` = `PINNED_CODEX_VERSION`), resolved
  PROCESS-GLOBALLY once by the factory (`set_resolved` / `resolved_identity`,
  a set-once `OnceLock`); `codex_user_agent()` and
  `default_identity_headers()` are thin wrappers over the resolved identity,
  so the operator `codex_version` knob (restart-required) reaches the UA, the
  `version` header, and the refresh fingerprint from a single derivation point
  (unset = the pinned default, byte-identical to before the knob)
- `src/identity/anthropic.rs` -- compiled Claude Code SDK (Stainless)
  identity-header defaults (`default_claude_code_identity_headers`,
  `default_claude_code_user_agent`); sent by the anthropic-api egress only
  when its config sets `client_identity` (decided by the router's provider
  descriptor: a managed `oauth://anthropic` login on the Anthropic API host)
  and the request is off the forwarded leg.
  Also `is_anthropic_api_host(base_url) -> bool`, the shared
  exact-host predicate (`api.anthropic.com` only,
  credentials/path/query/fragment-smuggle-proof) read by the anthropic-api
  egress (own-OAuth lane, terminal-host and vendor-opening decisions) and the
  router's cache defaults, and its stricter twin
  `is_anthropic_api_https_base` (over `is_exact_https_host_in`) gating the
  forwarded-bearer path in `anthropic_api/client.rs`, the beta-floor
  forwarded leg, and the `/v1/models` forwarded-lane proxy-through decision
  (`handlers::models::forwarded_proxy_target`). Also the Claude Code
  anthropic-beta floor: `default_claude_code_anthropic_betas()` (the 9-flag
  model-agnostic CC beta base) plus the shared single-source-of-truth const
  literals `OAUTH_ANTHROPIC_BETA` (`oauth-2025-04-20`), `CONTEXT_1M_BETA`
  (`context-1m-2025-08-07`, NOT in the floor -- model-gated, reaches upstream
  as client pass-through), `EFFORT_BETA` (`effort-2025-11-24`, also NOT in the
  floor -- model-gated, and unioned by the egress on the own-OAuth lane
  whenever the assembled body carries `output_config.effort`), and
  `STRUCTURED_OUTPUTS_BETA`
  (`structured-outputs-2025-12-15`, also unioned by the egress whenever the
  assembled body carries `output_config.format`), and the three remaining
  removed-from-floor pass-through literals `MID_CONVERSATION_SYSTEM_BETA`,
  `ADVISOR_TOOL_BETA`, `THINKING_TOKEN_COUNT_BETA` (model-gated, client
  pass-through only; named so the egress 4xx diagnostics match on them without
  re-typing the wire strings), consumed by the
  anthropic-api provider's header composition (`build_headers`) and the
  beta-decision 4xx observability. Also the Claude-CLI User-Agent readers both
  version checks share: `compiled_claude_cli_version`, strict
  `parse_claude_cli_version`, loose `claude_cli_ua_token`,
  `parse_claude_cli_ua_surface`
- `src/identity/antigravity.rs` -- compiled Antigravity IDE identity for the
  gemini cloud-code lane: `PINNED_IDE_VERSION` (the client's `ideVersion`, a
  compiled pin with no live fetcher), `IDE_NAME`, a private pure
  `compose(os, arch)` mapping Rust's `OS`/`ARCH` into the reference client's
  wire vocabulary (macos -> darwin, x86_64 -> amd64, aarch64 -> arm64,
  x86 -> 386, else passthrough), and `antigravity_user_agent()` -- a
  `OnceLock`-memoized `antigravity/{version} {os}/{arch}` composed from the
  REAL host platform. Single source of the three wire values consumed by
  `gemini/cloudcode.rs` (UA on all three calls + the `onboardUser`
  `ide_version`/`ide_name` metadata) and seeded into
  `GeminiConfig.user_agent` by `new_cloud_code`
- `src/error.rs` -- `Error` enum
  (Upstream/NormalizeRequest/Validation/LocalRefusal/Streaming/UnknownAlias/ModelNotLoaded/Auth/Credential/LocallyUnavailable/Config/NotImplemented/CapabilityUnsupportedEverywhere/...)
  and `Result` alias; `Error::ModelNotLoaded` (the requested name only) is a
  configured model whose provider could not be built;
  `Error::Credential{detail, reason, parked_until_ms}` is a local
  credential-unusable error (a terminal OAuth refresh);
  `Error::LocallyUnavailable{reason, retry_after}` is the local no-eligible-target
  refusal carrying an `EligibilityReason`; `Error::LocalRefusal{provider, detail, reason}`,
  `Error::Validation` and `Error::NormalizeRequest` each carry a
  `RefusalReason`, read through `Error::refusal_reason()` (which also maps
  `Error::Json`, built explicitly at an ingress parse, to `Unparseable`);
  `Error::Upstream` carries a structural `retry_after:
  Option<Duration>` (populated only on a rate-limit/overload reset hint) plus
  `upstream_type`/`upstream_code`/`upstream_request_id` diagnostic fields
  (all `Option<Box<str>>` -- kept small so a `const _` assert holds
  `size_of::<Error>() <= 128`, the `Result` success-slot size) and the
  `upstream_with_retry_after` / `with_upstream_request_id` ctors and
  `attempt_deadline` (the status-0 error the router records when its own
  per-attempt deadline fires, marked so only the classifier tells it apart), plus
  `with_upstream_reason` / `upstream_reason()` for the typed
  `UpstreamReason` and `with_scope_row` / `scope_row()` for the recognized
  `ScopeRow`, and `with_client_detail` / `client_detail()` for a lane-recognized
  rejection text, raw and for the client message only (the request id, parse,
  reason, scope row, client detail and deadline marker
  share the boxed `UpstreamExtras`, unallocated when all are absent, and each
  `with_*` rebuild keeps the others); `Debug` is
  hand-written (not derived)
  so `Error::Upstream`'s `body` renders as a bounded `body_excerpt` (capped at
  `MAX_LOG_BODY_EXCERPT` chars) + `body_len` marker -- every `?e` log sink is
  bounded from one place even where the request-fault body runs to
  `MAX_ERROR_BODY_BYTES`; the upstream-authored text of `Upstream`,
  `Streaming`, `Auth` and `NormalizeResponse` renders through the upstream
  scrub in Display and Debug (the fields stay raw), and Debug shows a carried
  `ReplyDefect` in place of the text; `upstream_cut` /
  `upstream_cut_after_refusal` / `upstream_rejected` / `stream_cut` / `stream_rejected` build an error that knows its cause;
  `is_unreadable_reply` says whether the provider sent something routectl could
  not accept, a stream cut after a refused last frame included
- `src/failure_class.rs` -- coarse, stable failure-classification leaf:
  `#[non_exhaustive] FailureClass`
  (RateLimited/Auth/BadRequest/ContentPolicy/ContextWindow/ServerError/Timeout/NetworkError/Overloaded/RefusedReply/`FeatureUnsupported{capability}`/Unknown)
  + `ClassifiedFailure{class, matched_by}` (`MatchedBy`
  Variant/Status/UpstreamType); total `classify(&Error, provider_kind:
  Option<&str>)` is status-driven -- the numeric upstream status picks the
  policy row, and an `upstream_type`/`upstream_code` token may only lift a
  classification BETWEEN classes in the SAME policy row (a lift never changes
  retry / fallback / debit); per-provider-family token tables (`anthropic-api`
  / `openai-compat` / `bedrock` + a `UNION` fallback for an absent or
  unrecognized kind) keyed by the config family token; reads only the
  structured `Error::Upstream` fields, zero config / router / provider
  coupling; returns `Timeout` only for a status-0 error built by
  `Error::attempt_deadline` (by variant) and `RefusedReply` only for
  `Error::is_refused_reply`, every other status 0 being
  `NetworkError`. Other non-`Upstream` variants classify by
  variant alone (`Streaming` / `NormalizeResponse` -> `NetworkError`, `Auth` / `Credential` -> `Auth`), a
  reason-bearing error by `RefusalReason::failure_class`, anything else ->
  `Unknown`. `FailureClass::class_token(&self) -> Option<&'static
  str>` is THE single kebab-token vocabulary source
  (`rate-limited`/`auth`/`bad-request`/`content-policy`/`context-window`/`server-error`/`timeout`/`network-error`/`overloaded`/`refused-reply`/`feature-unsupported`;
  `Unknown` -> `None` = "unclassified") shared by the ledger `resolved_class`
  column, the `/status` `errors_by_class` JSON keys, and the `[retry.classes]`
  config tokens -- the config handler (`handlers/status/config.rs`) delegates
  to it, and a tripwire test in `class_policy.rs`
  pins it to `ConfigFailureClass`'s serde kebab output (`refused-reply` has no
  config key). `LastOutcome` (serde
  snake_case
  `ok`/`rate_limited`/`timeout`/`transport_error`/`http_4xx`/`http_5xx`/`circuit_open`)
  is the thin derived per-target outcome wrapper co-located to prevent a
  second drifting taxonomy, and `wire_token` is the one `const fn` spelling
  of those tokens for hand-built wire fields: `from_failure_class(&FailureClass)` collapses the
  taxonomy into HTTP families (client-error classes -> `Http4xx`,
  `ServerError`/`Overloaded`/`RefusedReply`/`Unknown` -> `Http5xx`,
  `RateLimited`/`Timeout`/`NetworkError` direct), never producing `Ok`
  (success) or `CircuitOpen` (both DTO-derived at the health panel).
  `classify_with_attempt(&Error, provider_kind, ReplayAttempt)` is the
  reasoning-replay-aware entry point (`classify` = the same call with
  `ReplayAttempt::none()`, so every existing caller is unchanged): a private
  `replay` submodule holds the CLOSED, fixture-backed matcher that lifts a
  proven reasoning-replay rejection to `FeatureUnsupported{capability:
  "reasoning_replay"}` -- no new variant, `class_token()` vocabulary
  unchanged. Four conjunctive gates: status 400/422, the caller-supplied
  `ReplayAttempt` reports reasoning that could have drawn the rejection (the
  dispatcher's own record of what went on the wire -- unrecoverable from the
  rejection itself), the provider `kind` is one the matcher has a captured
  envelope for, and the type/code tokens plus an anchored prefix of the
  normalized
  `/error/message` match a proven signature (`PROVEN_REJECTIONS`: a blob
  missing a recognized prefix, and one minted for a different account or
  provider; `replay_rejection_of` -> `ReplayRejection` tells which). The
  tokens are taken from the canonical `upstream_type`/`upstream_code` when set,
  falling back to the
  body envelope's own `error.type`/`error.code` -- a provider that
  recognizes a first-party `{"error":{...}}` body carries it RAW and leaves
  the canonical fields empty, so a canonical-only match would be inert on
  exactly the family this matcher serves. Body parsing is the LAST gate,
  bounded by `MAX_ERROR_BODY_BYTES`, and only a rejection that would
  otherwise be a plain `BadRequest` is eligible -- an upstream that named
  its own cause (content-policy / context-window / feature token) keeps
  that class

### Tests

- `tests/schema_roundtrip.rs` -- serde round-trip for
  `ChatRequest`/`ChatResponse`/`ChatChunk` against real wire fixtures
- `tests/codex_identity_resolved.rs` -- single-test binary pinning the
  resolved-identity wrapper coherence: `set_resolved` installs a custom
  `CodexIdentity` and the free-function wrappers (`codex_user_agent`,
  `default_identity_headers`) serve that identity's derived values; isolated
  binary because the resolved slot is a set-once process-global
- `tests/body_trace_redacts_credentials.rs` -- emit-path coverage that the
  ingress / outgoing body traces drop a connector credential while keeping the
  body structure; isolated binary so prompt redaction stays pinned OFF
- `tests/body_trace_redacts_search_members.rs` -- emit-path coverage that the
  four body traces hide a search's place, cited text and encrypted index in each
  client format; isolated binary so prompt redaction stays pinned ON
- `tests/header_trace_emit_disabled.rs` -- emit-path coverage for the four
  header-trace emitters with tracing OFF; isolated test binary so
  `header_trace_enabled()` freezes to false in its own process
- `tests/header_trace_emit_enabled.rs` -- emit-path coverage for
  `trace_ingress_headers` / `trace_outgoing_headers` /
  `trace_upstream_response_headers` / `trace_egress_headers` with tracing
  ENABLED; pairs with the disabled-path test
- `tests/header_trace_outgoing_redacts.rs` -- end-to-end coverage that
  `trace_outgoing_headers` collapses a live `authorization` Bearer JWT and
  `x-api-key` value to `Bearer [REDACTED]` / `[REDACTED]` before emit;
  isolated binary so the `ROUTECTL_TRACE_HEADERS` OnceLock freezes ON
- `tests/header_trace_upstream_redacts.rs` -- end-to-end coverage that
  `trace_upstream_response_headers` (direction 3) collapses a `set-cookie`
  session credential and the SigV4 `x-amz-security-token` STS credential to
  `[REDACTED]` before emit, while a non-secret rate-limit header round-trips
  verbatim, and a credential echoed under any other header name is scrubbed;
  isolated binary so the `ROUTECTL_TRACE_HEADERS` OnceLock freezes ON

## routectl-providers

### Top-level

- `src/lib.rs` -- feature-gated module exports for `openai_compat`,
  `anthropic_api`, `bedrock`, `openai_responses`, `gemini`; also declares
  crate-internal feature-gated helper modules `system_filter`,
  `claude_signing`, `tool_id`, `upstream_log`, `anthropic_error`,
  `retry_after`, `sampling_drop_guard`, `bounded_diagnostics`,
  `model_profile`, `skipped_format`, `stream_completion`, `upstream_error`,
  `aws_error`; re-exports
  `system_filter::is_billing_attribution_block` for the ingress system lift,
  `aws_error::is_client_safe_token` for the cli error-envelope sinks,
  `http_client::is_valid_user_agent` for config validation,
  `withheld_capability::egress_carries_tool` for the router's per-target tool
  check, `beta_withhold::THINKING_DISPLAY_UPDATES_BETA` for the router's
  withheld-flag check,
  `search_results::converse_can_send_search_results_as_json` for the router's
  repair of a refused search result block (always false without `bedrock`), and
  `retry_after::parse_retry_after` for callers that read a vendor's rate-limit
  reply themselves
- `src/alloc_probe.rs` -- test-only thread-local allocation counter for
  OpenAI Responses request tests; absent from other feature combinations
- `src/bounded_diagnostics.rs` -- `MAX_LOGGED_DIAGNOSTIC_ITEMS` (8) and
  `BoundedLogSample<T>`, the collection-time bound for the diagnostic samples
  attached to aggregated WARN records (`push`, `push_distinct` for
  dedup-by-equality via a linear scan over the at-most-8 stored values, and
  `push_distinct_lazily` / `is_full` for a value that costs real work to
  materialize, so a full sample renders nothing).
  `truncated` is set only when an item is dropped at capacity, never derived
  from an offered-vs-stored count. Dependency-free, gated on the lanes that
  collect samples (`anthropic-api` / `bedrock` / `openai-responses`) so all of
  them share one cap while a gemini-only build carries none of it;
  `push_distinct_lazily` / `is_full` are narrowed further to `anthropic-api`,
  their only caller. The per-request tally types stay per translator
- `src/skipped_format.rs` -- the reasoning-format vocabulary
  (`ANTHROPIC_FORMAT`, re-exported by `anthropic_api`) and
  `render_skipped_format`, the one renderer both the Anthropic and the
  OpenAI Responses egresses use for a skipped detail's format tag: a known
  tag echoes, an unrecognized one becomes `<unrecognized>` under
  `ROUTECTL_LOG_REDACT_PROMPTS`; the module compiles under `anthropic-api` /
  `openai-compat` / `openai-responses` (the constant is read by every lane that
  stamps it), the renderer only under `anthropic-api` / `openai-responses`
- `src/model_profile.rs` -- `uses_modern_chat_shape`, the OpenAI chat-lane
  shape rule (sampling params dropped, `max_tokens` sent as
  `max_completion_tokens`); read only by the openai and deepseek dialects
- `src/conversation_identity.rs` -- the closed `ROWS` table deciding whether and
  where (header or body field) a conversation id goes to an upstream (`row_for`
  on exact https host and `EgressKind`), the id value rule (`conversation_id`),
  `add_body_field`, `mint_fallback_id` and `sha256_hex`
- `src/wire_declare.rs` -- egress-side wire-tap reporting for openai-compat,
  openai-responses, gemini and the anthropic-api / Bedrock egresses:
  `serialize_and_deposit` (serialize the body once, deposit those bytes into
  the request's `WireTap`, return them for `.body()`), `declare` (a refused
  pattern is dropped at DEBUG, never sent), `member_pointer` and
  `declare_stream_flag`; `client_message_index` (the one owner of the Chat
  client-index mapping for a canonical message) and `client_reasoning_key`
  (the reasoning key the client wrote a canonical message under); response
  side
  `deposit_response`, `response_tap`,
  `push_frame` and `declare_response`; every entry point is a no-op when the
  request carries no tap, and each is cfg-gated to the egress features that
  call it
- `src/http_client.rs` -- shared `reqwest::Client` factory with TLS-1.2 pin,
  User-Agent override, and the host-keyed proxy policy (every builder takes
  the client's base URL; a loopback host gets `no_proxy()`); public
  `is_valid_user_agent` (the builder's own header-value parse, re-exported at
  the crate root for config validation); `resolved_client_for_tests` (behind
  `test-utils`) builds the openai lanes' host-pinned test client; tests in
  `src/http_client_tests.rs`; also owns the response-body cap cluster shared by
  all five provider egresses: `read_body_capped` (two-guard buffered read --
  fast-reject on an honest over-cap `Content-Length` plus a mid-transfer
  running-total abort for chunked/understated bodies, returns `(bytes,
  hit_cap)`), the `MAX_RESPONSE_BODY_BYTES` 16 MB egress-side buffering cap
  (sibling to the streaming `MAX_FRAME_BYTES` frame cap; hardcoded, not a
  config knob), `body_cap_exceeded_message` (fixed client-safe string, never
  echoes upstream bytes), and `warn_body_cap` (one-WARN emitter with a fixed,
  drift-proof field set). Module docs carry the workspace-wide per-lane
  redirect-policy table (every client pins `Policy::none()`, including the
  `routectl-cli` `prices refresh` fetch client), plus
  `redirect_not_followed_error` / `REDIRECT_NOT_FOLLOWED_MESSAGE`, the shared
  3xx -> upstream-502 mapping every lane's status gate calls before its
  success path; `in_band_error_status` / `IN_BAND_ERROR_DEFAULT_STATUS`
  derive the status of an error object inside an HTTP-200 body (only
  `400..=599` trusted, else 502), shared by the gemini and openai-compat
  stream parsers; `local_build_error` (over the `LocalBuildFailure` trait,
  implemented for `reqwest::Error` and `serde_json::Error`) maps a local
  request-build or body-serialize failure at its call sites (every egress
  except Bedrock complete/stream, which map body serialization to
  `Error::Internal` directly) to `Error::Internal` (classifies `Unknown`: no retry, no fallback, no breaker
  debit; the URL is dropped from the detail); `send_error` maps a request that
  could not be sent to `Error::unreachable`, and public `unreachable_text` /
  `loggable_url` render the one address rule for log lines (scheme, host, port,
  path, entry, fixed reason; the configured base path masked; no user info or
  query), used by every egress and by `routectl-cli`'s proxy
- `src/effort.rs` -- shared effort helpers: `VALID_EFFORT_TOKENS`,
  `openai_effort` (the effort a Responses body, or a Chat body on the default
  dialect, states: `none` for a client that turned reasoning off),
  `wire_effort` (`none` = omit, for the other bodies that translate the
  effort), the one effort/budget table (`budget_from_level`,
  `level_from_budget`), (cfg `anthropic-api`) public
  `anthropic_effort_level`, a canonical level in Anthropic's effort range, and
  public `egress_effort`: the effort an egress's body carries, answered before
  the body exists by the code that writes it there
- `src/later_turn_placement.rs` -- `LaterTurnPlacement` over a lane's
  `TurnShape`: places a later system turn in the adjacent user message
  (Bedrock Converse, gemini), else leaves it for the lane to lift
- `src/managed_keys.rs` -- `is_managed_key`, `client_extras_for` /
  `ClientExtras` (keyed by `MatchingIngress`: `Http(provenance)`, or
  `LibraryOnly` for the gemini egress), `readable_extra`,
  `forwardable_extra` (one entry of the same answer),
  `retained_operator_value` (an operator value cut to what a request still
  carries),
  `ForeignDialectExtraTally`: which extras keys an egress merge may forward,
  by egress and ingress dialect; `carried_members` /
  `withhold_carried_members` (a translation egress declares and counts once
  every member a request's carriers hold, sidecars included)
- `src/header_trace.rs` -- lazily-gated header-trace helpers shared by every
  egress provider; centralizes the `ROUTECTL_TRACE_HEADERS` gate plus the
  redaction layer for dir-2 (routectl -> upstream) and dir-3 (upstream ->
  routectl) emit sites
- `src/retry_after.rs` -- parser for the upstream reset hint: the standard HTTP
  `Retry-After` header (RFC 9110 delta-seconds or HTTP-date) plus the
  non-standard `retry-after-ms` header (integer milliseconds, preferred when
  present so a sub-second hint survives), plus `is_rate_limit_status`; the
  HTTP-date form is read by an in-module RFC 2822 parser
  (`http_date_unix_ms`) and its delay computed in integer milliseconds;
  every egress lifts the hint on a 429/503/529 and carries it on
  `Error::Upstream.retry_after` for the router to honor (the Codex
  `usage_limit_reached` `resets_at` / `resets_in_seconds` reset is parsed in
  `openai_responses/response.rs` and preferred over the header hint)
- `src/tool_calls.rs` -- shared parse step for OpenAI-shape
  `Message.tool_calls` entries (`{id, function:{name, arguments}}`) with
  missing-id synthesis (`call_<index>`): `normalize_tool_calls` (cfg
  `bedrock`; arguments parsed to a `Value`, `{"_arguments": ...}` fallback)
  for the bedrock-converse egress, and `string_arguments_tool_calls` (cfg
  `openai-responses`; arguments kept as a string) for the openai-responses
  egress (the anthropic-api egress keeps its own inline parse);
  `refuse_past_freeform_calls` refuses, for every egress but openai-compat, a
  request whose history holds a freeform call
- `src/operator_extras.rs` -- `operator_value`
  (the operator's own `payload_extras` value of a top-level key, cut by
  `managed_keys::retained_operator_value` to what
  the merged extras still carry), `client_value_differs` and
  `declare_client_value_strip`: the client-identity withhold the Bedrock
  `metadata` seams and the Bedrock Mantle Responses `client_metadata`
  share
- `src/parallel_tools.rs` -- `operator_value`: the `payload_extras` value still
  standing, sent as written; `parallel_calls_allowed`: the client's choice
  about parallel tool calls, read from `parallel_tool_calls` or the Anthropic
  `tool_choice` member, for the Chat and Responses egresses; `carried_choice`
  reads the first form alone, for the Anthropic body and for the router's
  `config_value::asks_one_call`; `account_uncarried_choice`
  declares the choice removed and reports the loss Bedrock Converse and gemini
  count as `one_tool_call_not_carried`. For the direct Chat body, one rule the
  egress writes by and the router repairs by: `chat_states_one_call`,
  `chat_carries_parallel_choice` (the operator's `payload_extras` value
  included) and `take_parallel_choice` (clears both forms), re-exported from
  `openai_compat` with `carried_choice` and `PARALLEL_TOOL_CALLS_KEY`
- `src/plaintext_reasoning.rs` -- `strip_plaintext_reasoning`: declares the
  plain-text prior-turn reasoning (`Message.reasoning`) removed at each client
  key and index, and reports the loss that anthropic-api, Bedrock Invoke,
  Bedrock Converse, openai-responses and gemini count as
  `reasoning_plaintext_unsupported`
- `src/history_refusal.rs` -- the refusals of past assistant turns as text, for
  an egress whose wire has no place for them. `refusals_as_text`: a
  `Message.refusal` after the turn's text and before its first tool call, and a
  Responses client's `refusal` part with text in its place; a request from the Messages
  ingress is left as it came. `refusal_parts_as_text` (openai-compat): the parts
  only. `refusals_as_text_for_responses`: a Responses client's parts stay as
  written on a native provider, and their conversion on Bedrock Mantle is
  declared
- `src/responses_reasoning.rs` -- `account_reasoning_remainder`: declares a
  Responses client's `provider_extras["reasoning"]` remainder removed from the
  anthropic-api, Bedrock Invoke and Bedrock Converse bodies and reports the
  loss they count as `reasoning_controls_unrepresentable` (a summary shipped
  as `thinking.display = "summarized"` is not a loss)
- `src/allowed_tools.rs` -- a `tool_choice` that limits a turn to some of its
  tools, per egress format: `convert_list` puts an ordinary choice in place of
  the list where the format has none, and OpenAI's flat list for a client of
  another format on openai-responses, with whether that is a loss the lane
  counts; `without_allowed_list` is the same request for a caller that must know
  before a body exists. Gemini reads the list itself
- `src/allowed_tools_tests.rs` -- the body, count and report of such a list on
  every egress, against the ordinary choice it stands for
- `src/withheld_capability.rs` -- `report_withheld` / `ShippedControls`:
  each egress records on the attempt's translation report the thinking,
  structured-output and forced-choice controls the request asked for that its
  finished body went out without, so the router reads no evidence about them
  from the reply;
  `egress_carries_tool` answers, before a body exists, whether an egress's
  body carries a given tool, by that egress's own `carries_tool`, and
  `egress_withholds_choice` whether it leaves out the `tool_choice`, by its
  own `withholds_choice`; `egress_can_forbid_calls` whether its format can say
  that no tool may be called; `egress_states_one_call` whether it asks for one tool
  call per reply with a tool to call; `warn_freeform_loss` is the one content-free WARN
  for a lost freeform tool
- `src/system_filter.rs` -- predicate + strip helpers for the Claude Code
  billing/attribution system block, shared by every egress
  (`is_billing_attribution_block`, `is_billing_attribution_part`,
  `system_message_carries_billing_block`, `without_billing_attribution`,
  `carries_non_text_system_part`)
- `src/sampling_drop_guard.rs` -- shared leak-guard
  (`log_dropped_sampling_fields`): one DEBUG event per
  request naming which of the canonical sampling knobs (`n`, `seed`,
  `logprobs`, `top_logprobs`, `logit_bias`, `presence_penalty`,
  `frequency_penalty`) an egress received but cannot translate -- names
  only, never values. Each caller passes the canonical names it DOES honor
  and the guard reports the remainder. Called by anthropic-api (which covers
  bedrock-invoke via delegation), bedrock-converse, gemini and
  openai-responses; the gemini egress honors `seed` / `presence_penalty` /
  `frequency_penalty` on `generationConfig` and the other three callers
  honor none. openai-compat forwards all seven under their canonical names
  and never calls in
- `src/claude_signing.rs` -- byte-level re-signer for the billing-header
  checksum; re-signs an existing billing block in place after egress body
  mutations
- `src/tool_id.rs` -- shared tool-call id charset sanitizer: maps an id into
  `[a-zA-Z0-9_-]` within the 64-byte `toolUseId` ceiling (wire-safe ids at or
  under the ceiling pass through, anything else is hex-escaped under a reserved
  prefix, any form over the ceiling folds to a digest) -- injective on the
  escape path, collision-resistant on the digest fold -- and deterministic, so
  a `tool_use` id still equals its `tool_result` correlator on every lane
- `src/search_results.rs` -- `SearchResultForm`: which of a client's
  `search_result` blocks go to Converse as `searchResult`, decided block by block
  in request order; `converse_can_send_search_results_as_json`, the router's
  question over the same decision
- `src/tool_result_blocks.rs` -- readings of Anthropic-shape tool result
  blocks shared by the egresses that rebuild them: `carries_inline_media`
  (base64 sources, `data:` URIs, `inlineData`, at any depth), the
  `tool_reference` text form, the placeholder a lane leaves where it
  drops tool-result media its wire cannot carry, and the `Error: ` mark
  (`FAILED_RESULT_MARK`) of a failed result; `refuse_images_by_file_id`
  refuses an image named by an uploaded file's id, in a message or a tool
  result, on an egress that cannot use the id
- `src/upstream_log.rs` -- `warn_upstream_failure`: the shared upstream-failure
  WARN emitter (DEBUG for a 429 whose caller logs it, tested per lane in
  `rate_limit_line_tests.rs`); its `pub` `#[cfg(test)]` `tests` module holds the
  planted-credential fixtures and checks other lanes' tests share
- `src/error_text_log_tests.rs` -- what a refusal leaves in the log on every
  lane with prompt redaction on and off
- `src/stream_completion.rs` -- `StreamCompletion`: shared end-of-stream
  verdict for lanes whose wire closes each turn with a terminal event
  (anthropic-api, openai-responses, bedrock invoke and converse, gemini); each
  lane injects its own predicate, and a stream that ends before it yields a
  status-0 `Upstream` error instead of a clean close; `missing_terminal`
  builds that error, also used directly by the openai-compat stream
- `src/event_stream.rs` -- `events`: the one reader of text event streams, for
  the anthropic-api, openai-compat, openai-responses and gemini lanes; the only
  file that names the `sse-stream` library. Gives each event that carried data,
  and a `ReadError` when the bytes stopped (an end inside a character
  included) or are not UTF-8. Tests: `event_stream_tests.rs`
- `src/reply_read.rs` -- `event_stream_error`: the error a reply ends in when
  its text event stream breaks, a cut for bytes that stopped and a refused reply
  for bytes that are not UTF-8. Also `ToleratedDefects`: the WARN for a wrong member the reply goes on without,
  once per event type and defect of a reply, at most 16; held by the
  anthropic-api (Bedrock Invoke too) and openai-responses stream states. Tests:
  `reply_read_failure_tests.rs`, `reply_read_tests.rs`
- `src/stream_terminal_metrics.rs` -- process-wide missing-stream-terminal
  total (`missing_terminal_total`, read by the router metrics snapshot as
  `rc_missing_terminal_total`) and the crate-internal
  `record_missing_terminal` that bumps it with the request's slot; per-thread
  under `cfg(test)`
- `src/stream_terminal_observation_tests.rs` -- cross-lane guard: a cut
  stream counts once on slot and total per terminal-checked lane
  (anthropic-api, openai-responses, bedrock invoke and converse,
  openai-compat, gemini); a
  terminated stream, a consumer drop before the end, and an openai-compat
  mid-tool-call cut, with or without `[DONE]`, count nothing
- `src/carried_excerpt_scrub_tests.rs` -- cross-lane upstream-error excerpt
  rendering regression tests
- `src/upstream_error.rs` -- `UpstreamErrorRead` (+ `CarriedBody`): the one
  read of a non-success upstream response every lane's error mapper takes
  (all five lanes); capped body + parse, gated `Retry-After`, request id,
  `x-amzn-errortype` lift, and `tokens()`. Also `map_success_body`,
  `recognize_upstream_reason` (the credential `UpstreamReason` table), and
  `lift_nested_error_tokens` / `lift_nested_status_tokens` for the in-band
  and SSE error readers; `from_parts` parses a raw body, `from_body` takes an
  `UpstreamBody` that already carries its parse; `flat_rejection_message`
  reads the message of a flat `{"code","message","type"}` rejection for the
  openai-compat lane; `upstream_log_text` /
  `non_envelope_log_text` are the uncut text the upstream-failure WARN renders
- `src/upstream_scope.rs` -- the closed `ScopeRow` table read by
  `UpstreamErrorRead::into_error_with_tokens`: `ScopeLane` (set by the
  anthropic-api lane on its own OAuth bearer credential only), the
  presence-only `Retry-After` / `anthropic-ratelimit-*` header facts, and a
  strict envelope parse that rejects unknown and repeated keys
- `src/upstream_scope_tests.rs` -- `#[path]` sidecar: the recorded bare 429
  recognized through the shared upstream read on the Anthropic OAuth lane,
  plus the table clauses no wire row isolates
- `src/upstream_request_id.rs` -- `parse_upstream_request_id(&HeaderMap)`:
  lifts the upstream provider's correlation id (first of `x-request-id` /
  `x-oai-request-id` / `cf-ray`) off an error response so the ingress can
  echo it on a client-facing `x-upstream-request-id` header
- `src/anthropic_error.rs` -- shared Anthropic `error.type` ->
  synthetic-status mapping (`anthropic_error_type_to_status`; unknown tokens
  -> 502) consumed by `anthropic_api/sse.rs` and `bedrock/eventstream.rs` so
  an in-stream error event classifies identically to the sync error path
- `src/beta_withhold.rs` -- `split_withheld`, `merge_unique`, `BetaLane`,
  `body_implied_betas`, `deposit_beta_assembly`, `withheld_marker_members`
  (the cache-marker members whose gating beta a lane withholds): beta-set
  rules shared by the anthropic-api and Bedrock beta carriers
- `src/cache_marker_members.rs` -- `MemberStrip`, `marker_members`,
  `strip_and_record`, `CacheMarkerMemberTally`: the unmodeled members of
  cache markers, which the Anthropic-shaped and Converse egresses remove,
  declare (a tool's at the client's index, `anthropic_api::client_places`) and
  count
- `src/aws_error.rs` -- shared redaction + token lift for AWS/Bedrock upstream
  error envelopes: single `classify_bedrock_error` source drives both
  `classify_client_error_message` (client-facing) and `sanitized_debug_body`
  (DEBUG log), so a 403 AccessDenied body surfaces only the IAM action and
  never the caller principal ARN / account id / resource ARN, an action kept
  only when `is_iam_action_shape` accepts its canonical layout
  (`is_iam_service` / `is_iam_action_name` under `MAX_IAM_SERVICE_LEN` /
  `MAX_IAM_ACTION_LEN`, no account-id digit run); also owns
  `lift_aws_error_tokens` (flat `__type` namespace-stripped + top-level `code`
  -> `upstream_type`/`upstream_code`, inert on native nested `{"error":{...}}`
  bodies; each token is bounded at the lift boundary via
  `is_bounded_aws_token` -- token-shaped charset + 128-char cap -- so an
  ARN/account/body-text blob smuggled through `__type`/`code` lifts as `None`
  instead of reaching a client-facing error field past the 403 scrub), read
  by the four AWS-capable lanes through `UpstreamErrorRead::tokens`; gated
  `any(anthropic-api, bedrock, openai-compat, openai-responses)` (no AWS SDK)
  so every lane that can front a mantle upstream shares one classifier and
  cannot drift; also owns `is_carryable_flat_envelope(body, max_bytes)` -- the
  request-fault (400/422) carry gate the native Bedrock `map_error_message`
  uses to retain a body RAW (byte-capped) only for the flat AWS shape the
  capability matcher re-parses (top-level `message` and/or `__type`, within
  the byte ceiling), so any other 400/422 shape (nested
  `{"error":{"message":...}}` from a proxy, HTML, plain text) keeps the short
  512-char excerpt and cannot reflect a large body to the caller; also owns
  `classify_aws_error_type_header` -- the `x-amzn-errortype` response-header
  lift (a single unambiguous value, split at the first `:` to drop the coral
  URL tail, validated through the same bounded-token path) that
  `UpstreamErrorRead` takes when the body carries no `__type`; a duplicate / conflicting / malformed /
  missing header fails closed with a bounded reason label
  (`missing|invalid|ambiguous|conflict`) and the URL tail never reaches an
  `Error` field or a log line. The crate root re-exports the discriminator
  vocabulary -- `VALIDATION_EXCEPTION_TYPE` (the bare `ValidationException`
  token) and `aws_exception_type_is(raw, expected)` (namespace-stripping
  comparison, normalizing BOTH operands) -- so every downstream
  `__type` / `x-amzn-errortype` consumer
  (the router's `is_bedrock_validation_exception`) gates through one
  reduction and a
  still-namespaced discriminator is never silently missed by an exact match
  against the bare name; `strip_aws_namespace` itself stays crate-private.
  Also `AccessDeniedDetail` (the 403 scrub input),
  `aws_stream_exception_status` (in-stream exception member -> HTTP status),
  `is_client_safe_token` (root re-export; the client-facing token bound), and
  `names_aws_principal`, which delegates to `routectl_core::names_aws_principal`
- `src/translation_drop_metrics.rs` -- process-wide `(lane, class)` translation
  drop and policy-action counters with their snapshot readers; inside a lane's
  `ObservationScope` (a `!Send` guard; `enter_slot` reopens the request's
  slot for a response-path drop) the drop and lane-seen counters advance once
  per client request (first sighting on the request's observation slot),
  plus the
  crate-internal `ClientFingerprintStripTally` and
  `carries_unmodeled_thinking_type` (the cross-dialect
  `thinking_type_unrepresentable` predicate); under `cfg(test)` the registry
  is per-thread, so this crate's unit tests assert counters without serial
  guards (integration tests share the process-global one), and
  `assert_lane_ran_uncounted` asserts a class stayed at zero only alongside a
  `lane_seen` delta of exactly one
- `src/translation_drop_observation_tests.rs` -- cross-lane guard: every
  lane's request entry counts a client request once however often it is
  normalized when it carries an observation slot, once per call otherwise
- `src/hosted_mcp_tool_egress_tests.rs` -- cross-lane guard: a Responses
  hosted-MCP tool's credentials reach no anthropic-api, Bedrock Invoke, or
  Converse body, still ship unchanged to a Responses upstream, and count one
  anthropic-lane policy action per client request
- `src/hosted_web_search_tool_egress_tests.rs` -- cross-lane guard: a
  Responses hosted web search tool reaches no anthropic-api or Bedrock
  Invoke body while Anthropic's dated web search tool still ships unchanged,
  each withhold is declared, counted once per client request and reported,
  and a fidelity-lane withhold leaves no undeclared tools difference
- `src/hosted_search.rs` -- a provider-run web search between Claude's format
  and OpenAI Responses, as pure functions. `convert_request`: a Messages
  client's `web_search_<date>` tools and the choice that names one, in OpenAI's
  form, with what has no match reported. `ConvertedReply`: a `web_search_call`
  item as a `server_tool_use` and a `web_search_tool_result` block with own ids
  (`srvtoolu_routectl_`), inside the capture limits. `counts_as_search`: which
  item is one search in usage. `is_own_block` / `declare_own_blocks_left_out`:
  the blocks made here, which no Claude-format body carries.
  `convert_chat_option`: the search a Chat client's `web_search_options` offers,
  in OpenAI's form; `convert_for_claude` sends it to Claude. `ChatSources`: the
  `url_citation` entries of an OpenAI reply in the Chat form, placed in the one
  text of that format; `ClaudeSearches::for_chat` does it for Claude, and
  `take_unsigned_thinking` / `unsigns_thinking` take the signature off its thinking
  after a search. `take_thinking_after_search` (whole) and `has_searched`
  (stream) say which thinking that is, also for what the thinking cache is not
  given for a converted client. The other way,
  for a Responses client on Claude's own API: `convert_for_claude` /
  `sends_claude_search`: its hosted search and the choice that forces it, in
  Claude's form. `ClaudeSearches`: the two blocks of each search of a reply as
  one `web_search_call` item (`ws_routectl_`), and the pages its text cites as
  `url_citation` entries, whole or event by event. `thinking_places`: where the
  thinking of a whole reply stood.
  `converted_search_ran`: whether the search behind such an item ran
- `src/hosted_search_claude_tests.rs` -- that direction's settings, choice, name
  clash, losses, ids, citations, limits and logs, and the clients and surfaces
  it leaves alone
- `src/hosted_search_tests.rs` -- its settings, choice, losses, ids, limits and
  logs, and which clients, surfaces and history blocks it leaves alone
- `src/carried_tool_egress_tests.rs` -- cross-lane guard:
  `egress_carries_tool` agrees with the tools in the real body of every egress
  kind, and which tool types count as hosted web search
- `src/foreign_tool_kind_egress_tests.rs` -- tools that are no functions on the
  Anthropic-format bodies: which clients' are sent, how the loss is counted,
  reported and declared, and what becomes of a choice that needs one
- `src/effort_egress_tests.rs` -- cross-lane guard: `egress_effort` equals the
  effort in the real body of every egress but gemini, and thinking turned off
  is `none` in a Responses body and in a Chat body on the default dialect
- `src/chat_function_tool_egress_tests.rs` -- cross-lane guard: a Chat
  client's function tool reaches every egress in that egress's own function
  shape, its unmodeled members reach only the openai-compat wire (declared
  and counted once elsewhere, any provenance), and the chat->compat lane
  leaves no undeclared tools difference; a freeform tool in either form, and a
  choice naming it, reach no translating body
- `src/anthropic_reply_order_tests.rs` -- a Messages reply's thinking blocks and
  tool calls keep their order, whole and streamed, on anthropic-api and Bedrock
  Invoke; a streamed stop sequence is reported only when it ended the turn
- `src/aws_region.rs` -- crate-private canonical AWS region parser behind
  every region-derived endpoint builder and signer; exports only
  `validate_aws_region` / `InvalidAwsRegion` for the router's config-load check
- `src/anthropic_family.rs` -- `anthropic_family(&str) -> AnthropicFamily
  {Yes, No, Unknown}`: lexical Bedrock model-id vendor classifier (routing
  prefix, `foundation-model/` ARN); ungated, shared by router and egress
- `src/mantle.rs` -- shared helpers for the Bedrock mantle lanes: fallible
  region-to-URL builders (`mantle_host` ->
  `https://bedrock-mantle.<region>.api.aws`, `mantle_anthropic_base` ->
  `.../anthropic`, `mantle_openai_base` -> `.../openai/v1`, all
  trailing-slash-free) plus the `MANTLE_SERVICE` = `bedrock-mantle` SigV4
  scope; builders and const are unconditional (region-derived base URLs need
  no AWS SDK), the `sign` wrapper (delegates to
  `bedrock::signing::apply_with_service`) is gated on `bedrock`, and `probe`
  (also `bedrock`-gated) is a credential-resolve reachability check for a
  mantle lane -- `Bearer` is trivially reachable, `Sigv4` re-provides its
  chain bounded by `probe::PROBE_TIMEOUT`, so `doctor` never dials the mantle
  inference host. Also the shared home (cfg `bedrock`) for `MantleAuth`
  (`region` + resolved `ResolvedCreds`, redacting Debug, `auth_mode` ->
  `bearer`|`sigv4`), reused by the anthropic-api and both OpenAI mantle lanes;
  `anthropic_api::MantleAuth` re-exports it so downstream paths are unchanged.
  Also (cfg `bedrock`) `is_forwardable_media_url` and the lane-neutral
  forwarded-media walker `refuse_unforwardable_media_urls`, called by all
  three mantle lanes on the finished body

### anthropic_api

- `src/anthropic_api/mod.rs` -- request/response/stream orchestration: `impl
  Provider for AnthropicApiProvider`
  (`normalize_request`/`normalize_response`, `complete`, `stream` + SSE drain,
  `count_tokens`, `on_auth_failure`, `probe`; `stream` captures unmodeled
  reply members by `captures_stream_unknowns`), the public
  `DEFAULT_MAX_OUTPUT_TOKENS`, `resolve_max_tokens`, `egress_fills_max_tokens`,
  `emitted_thinking_type`,
  `is_active_thinking_type` and `legacy_thinking_budget` re-exports from
  `extras.rs`, the `is_hosted_search_type`, `place_of_sent_tool` and
  `SentToolPlace` re-exports from `tools.rs`, the
  `anthropic_effort_level` re-export from `effort.rs`, plus
  `read_anthropic_error` / `anthropic_error_from_read` (the error mapper all
  three HTTP paths share, built from an `upstream_error::UpstreamErrorRead`,
  mantle 403 scrubbed through `aws_error`) and `build_count_tokens_body` (the
  count_tokens field allowlist). Re-exports the public construction surface
  (`AnthropicApiProvider`, `AnthropicApiConfig`, `AuthKind`, plus `MantleAuth`
  under cfg `bedrock`, re-exported from `crate::mantle`) from `client.rs` so
  downstream `anthropic_api::` paths are unchanged. All three HTTP paths
  (`complete`, `stream`, `count_tokens`) serialize the body to bytes once and
  deposit exactly those bytes on the attempt's wire tap; on the mantle lane
  (cfg `bedrock`) they `sign_mantle` the built request over the same bytes
  BEFORE the header trace and execute, and each records the
  lane span fields; `probe` on a mantle provider routes to `mantle::probe`
  (credential-resolve, no inference-host dial) instead of the `x-api-key`
  `/v1/models` GET
- `src/anthropic_api/client.rs` -- `AnthropicApiConfig`, `AuthKind`,
  `AnthropicApiProvider` (`build_headers`, `cloak_body`, the lane predicates
  `is_cloak_lane` (config `client_identity`, off the forwarded leg),
  `is_own_oauth_lane`, `resigns_cch` and `cloak_relocates_system`, read from
  the same gate as `cloak_body`),
  `BetaDecision`: provider construction, auth and header composition;
  `with_host_resolved_to_for_tests` / `with_host_resolved_to_and_root_ca_for_tests`
  (behind `test-utils`) pin the host to a stub, the latter trusting an extra
  PEM root
- `src/anthropic_api/context_management.rs` -- LRU+TTL thinking-block store
  for context-management beta emulation; exports `ThinkingCache`,
  `ThinkingCacheKey`, `ThinkingCacheEntry`, `CONTEXT_MANAGEMENT_BETA` (also
  re-exported from `anthropic_api` for the router's beta-override advisory),
  `CLEAR_THINKING_EDIT_TYPE`, `THINKING_CACHE_CAP`, `THINKING_CACHE_TTL`,
  `snapshot_to_cache`, `lookup_thinking`, `extract_tool_thinking`,
  `apply_clear_thinking_edit` (the reinjection path asks the shared
  `ForeignEnvelopeTally` before building a `redacted_thinking` block)
- `src/anthropic_api/envelope_policy.rs` -- host-gated reasoning-envelope
  policy for the `redacted_thinking` egress: `ForeignEnvelopeTally` owns the
  resolved terminal-host bool, `omits` / `omit` (a block carrying a routectl
  envelope is omitted on the genuine Anthropic host and kept verbatim
  everywhere else; any other data ships unchanged), and one aggregated DEBUG
  line per request carrying only a constant event name, the provider id, and a
  count. Owned by `request::normalize_deferring_format_key_warn` and threaded
  into every construction site of a `redacted_thinking` block (content parts,
  the `reasoning_details` replay channel, context-management reinjection)
- `src/anthropic_api/carriers.rs` -- `Carriers`: whether a request's carried
  unknown members ride the Anthropic-shaped body (the core same-dialect
  predicate), and the member set per message, block, custom tool and system
  block (the core carrier rule); the tool-run union, earlier turn winning
- `src/anthropic_api/types.rs` -- Anthropic Messages wire types
  (`AnthropicRequest`, content blocks, system, thinking config, usage)
- `src/anthropic_api/request.rs` -- orchestrator: builds the Anthropic wire
  body from `ChatRequest` via the system/messages/tools/extras submodules;
  owns `normalize_for_lane` (entry point), top-level body assembly,
  `resolve_system_turn_policy` (the `SystemTurnPolicy` threaded into message
  translation), `build_wire_system` (the wire `system` from the canonical
  system plus the `LiftedTurns`: the leading run when no canonical system
  ships, and any later or kept leading turn the walk could not place), the
  per-request
  `ForeignEnvelopeTally` (threaded into the replay-invariant pass and cache
  reinjection, flushed once after both), and cache_control
  breakpoint validation (`validate_breakpoints`); re-exports
  `translate_system`, `lift_legacy_system_stripped`,
  `build_output_config`, `is_active_thinking_type` and (cfg `bedrock`)
  `compose_thinking`, `client_sent_output_config_effort` for the Bedrock
  egress; on the Bedrock Mantle lane withholds the client `metadata` and
  ships the operator `payload_extras` value in its place;
  also owns
  `drop_unrepresentable_output_format_keys`, the assembled-body scrub of the
  `output_config.format` keys Anthropic rejects (`name`, `strict`) -- that
  scrub is shared by all three Claude seams -- and wires the `output_schema`
  mandatory-key repair on the same assembled body, which covers the
  anthropic-api and bedrock-invoke seams only (Converse is uncovered by
  design); also owns this lane's TELEMETRY lifetime -- `normalize_for_lane` is
  the single `record_translation_lane_seen` denominator site for the lane (the
  one point `complete`, `stream` and `count_tokens` all pass through), and it
  flushes the per-request `ClientFingerprintStripTally` on both the Ok and the
  Err arm, shared by the three surfaces that can withhold the fingerprint --
  the canonical `system`, the legacy lift, and a forwarded or carried
  `Role::System` turn screened in `messages.rs` -- so one request counts one policy action however
  many of them stripped; on the mantle lane `normalize_for_lane` ends with
  `withhold_mantle_credential_fields` (drops `mcp_servers`) and (cfg
  `bedrock`) `refuse_unforwardable_mantle_media` over `system` / `messages`;
  `ToolResultMediaTally` records a tool turn's inline file bytes replaced by
  the media placeholder (the assembly is shared with Bedrock Invoke, and each
  lane flushes its own `tool_result_media_unrepresentable` count)
- `src/anthropic_api/request_drop_counter_tests.rs` -- the lane's telemetry
  pinning set: the denominator counts a failed assembly as well as a clean
  one, and one single-source test per fingerprint-strip site (plus the
  collapsed-system, strip-then-fail, and no-strip controls)
- `src/anthropic_api/system.rs` -- system-prompt translation:
  `translate_system` (typed `SystemContent` -> wire) +
  `lift_legacy_system_stripped` (Role::System fallback for direct callers
  that drops the Claude Code fingerprint block per part before joining) +
  `append_system` (the canonical system, then the lifted text);
  `translate_system` and `lift_legacy_system_stripped` are
  re-exported `pub(crate)` via `request.rs` for Bedrock reuse
- `src/anthropic_api/tools.rs` -- tool + tool_choice translation:
  `translate_tools` (`ToolDef` -> `AnthropicTool`; a `ToolDef::Other` passes as
  a builtin only for an Anthropic client or a library caller
  (`speaks_builtins`), or as the search routectl converted; withholds the others,
  the OpenAI Responses hosted MCP and hosted web search tools and any freeform
  tool into `ToolWithholdTally`) +
  `translate_tool_choice` (OpenAI/Anthropic shape mapping;
  `translate_tool_choice_withholding_tools` turns a choice that needs a withheld
  tool into `auto`, or leaves it out when no tool is sent) +
  `client_places` (the client's index of each tool of the request),
  `client_places_of_sent` (that of each tool the body carries) and
  `place_of_sent_tool` -> `SentToolPlace` (the request's and the client's index
  of the tool at one index of the body) +
  `forced_tool_choice_type` (the forcing type, `any` or `tool`, of the
  shipped choice); `is_hosted_search_type` (re-exported from
  `routectl_core::tool_def`), `carries_tool` and `withholds_choice` (whether an Anthropic-shaped
  body carries a tool, and leaves out the choice)
- `src/anthropic_api/messages.rs` -- per-role content-block translation:
  `translate_messages`, `build_assistant_content`, `emit_reasoning_blocks`,
  `build_tool_message`, `normalize_replay_invariants` (strips unsigned
  thinking and omits foreign reasoning envelopes, dropping a turn left
  empty, and an assistant turn that held only reasoning this wire does not
  send; exceptions in its doc); owns `SystemTurnPolicy` / `LaterSystemTurns`
  (which `Role::System` turns the lift consumed and where each later turn, and a
  leading turn kept beside a canonical system, goes: in place as sent, or
  position-checked and carried into the adjacent user turn, or left in place for
  the non-Claude-Code cloak; resolved by `request.rs`), the
  billing/attribution and empty-turn screen on the forwarded path (also
  applied to a `developer` turn via `emit_other_role_turn`), and the
  accounted-identity ledger that turns an unaccounted message drop into a
  normalize error; a tool turn's file part with no document form that holds
  inline bytes becomes the shared media placeholder text
  (`tool_result_part_value`) rather than an opaque `file` block. Sidecar
  `request_body_beta_tests.rs` pins that the shared normalizer leaves the
  body `anthropic_beta` carrier to each egress
- `src/anthropic_api/extras.rs` -- `compose_thinking`, `build_output_config`,
  `merge_provider_extras`, `normalize_claude_sampling`: Anthropic-shape
  thinking, effort and post-merge body passes; `translate_thinking` maps
  canonical reasoning to the thinking shape (see its doc), the legacy
  `enabled` budget derived by `legacy_enabled_budget` and fitted by
  `clamp_budget_to_legacy_window` (`build_thinking` is a `cfg(test)` wrapper);
  public `legacy_thinking_budget`
  (the `budget_tokens` the legacy shape composes, read by the router's
  `thinking.type` and output limit repairs); `emitted_effort`, the Messages
  arm of `effort::egress_effort`;
  owns the `max_tokens` fill rule: public
  `egress_fills_max_tokens(EgressKind)` (true for `AnthropicApi`,
  `AnthropicApiMantle`, `BedrockInvoke`; the router stamps it into
  `routectl_internal.fills_max_tokens`) and public `resolve_max_tokens` (the
  client's value, else the nonzero ceiling slot, else
  `DEFAULT_MAX_OUTPUT_TOKENS`; also read by the router's `max_tokens` repair)
- `src/anthropic_api/extras_max_tokens_tests.rs` -- `#[path]` sidecar pinning
  `egress_fills_max_tokens` per `EgressKind`, each kind's answer spelled
  explicitly
- `src/anthropic_api/output_schema.rs` -- surgical repair of the ONE field
  Anthropic requires on every object in `output_config.format.schema`:
  `inject_additional_properties_false` walks the ASSEMBLED body (after the
  converter and the provider-extras merge, the only point that sees a
  caller-supplied format) and inserts `additionalProperties: false` where the
  key is ABSENT; a present `false` is preserved and a present non-`false`
  value is forwarded VERBATIM with one bounded paths-only WARN, never dropped.
  Object detection is by shape; descent is a fixed schema-position set, so
  instance-valued keywords (`const`, `enum`, `examples`, `default`) stay
  opaque and `$ref` is never dereferenced. Iterative and bounded
  (`MAX_SCHEMA_DEPTH`, plus `MAX_SCHEMA_NODES` spent at PUSH time so the work
  stack and the path arena are bounded by the node limit rather than by the
  body size limit), a breach erroring cleanly; WARN paths are rendered only
  for the entries the bounded sample can keep and capped at
  `RENDERED_PATH_CHARS` while rendering, so caller-chosen segment names bound
  neither the walk's cost nor the log record's size
- `src/anthropic_api/response.rs` -- Anthropic response -> canonical
  `ChatResponse` (content-block walk, stop_reason map, usage cache stats;
  `cache_creation` deserializes straight into the core `CacheCreation`)
- `src/anthropic_api/sse.rs` -- Anthropic SSE event state machine
  (`message_start`, `content_block_*`, `message_delta`, `message_stop`); the
  content-free `message_start` role chunk carries the captured input usage as
  `UpstreamMeta::opening_usage` (none when the event had no usage), and
  `with_opening_origin` relabels it for a wrapping transport. The closing
  `message_delta` chunk stamps `UpstreamMeta::usage_input_source`
  (`ExplicitFinal`, `PartialFinal`, or a backfill from the opener:
  `VendorOpening` under `with_vendor_opening`, else `ProxyOpening`) and
  `usage_from_vendor_endpoint` from the same flag, with or without an
  opening carrier; `mod.rs` `stream_state_for` sets the vendor flag only for
  the first-party host.
  `stream()` in `mod.rs` MERGES the unified-quota head carrier into that first
  chunk rather than replacing it. The closing delta's cache-write split: a delta
  stating its own write total keeps its non-empty split, else the opener's when
  it sums to at most that total (the uncovered rest stays unknown lifetime),
  else none; a delta stating no total falls back per lifetime to the opener's.
  Text in a `content_block_start` goes out at once; a tool input there
  (`start_input`) is held until the block's stop and dropped at the first
  `input_json_delta` with content. `is_terminal_event` (`message_stop` only) is
  the lane's `StreamCompletion` predicate
- `src/anthropic_api/sse_carriage.rs` -- on a capturing stream, carries
  unmodeled `message_start` (incl. its `usage`) / `message_delta.delta` /
  known block-start members, unknown top-level events and unknown deltas on
  known blocks on the chunk of the event that carried them, and each thinking
  block's folded `thinking_delta` members (`ThinkingDeltaMembers`) at its
  stop; an event over the opaque caps ends the stream and counts
  (`oversize_event_total`)
- `src/anthropic_api/sse_opaque.rs` -- bounded opaque-event capture per
  unknown content block (per-block caps: 256 KB / 10000 deltas; per-stream
  ceiling: 4 MB / 40000 events), each degrading to sink-drain on overflow with
  one WARN; records bytes for the matching ingress to re-emit verbatim
- `src/anthropic_api/sse_unknown.rs` -- forward-compat handling for SSE
  content blocks that are unknown, or known and do not read, plus the
  per-block-index invariant; opens `OpenBlockKind::Unknown`, drops misattributed
  deltas; once the per-stream opaque cap trips, open/delta capture
  short-circuits to sink-drain (post-trip blocks emit neither start nor stop;
  pre-trip starts still get their paired stop)
- `src/anthropic_api/types_sse.rs` -- forward-compat catchalls (`Other(Value)`
  arms) on the three type-tagged Anthropic SSE enums (`SseEvent`,
  `SseContentBlockStart`, `SseDelta`, whose `ThinkingDelta` keeps its other
  members), and their `Malformed` arms for a known type that does not read,
  whose `ReplyDefect` `SseEvent::defect` hands to the stream state; extracted
  from `types.rs` for the 800-LOC ceiling
- `src/anthropic_api/parts.rs` -- image-source translation (data-URI ->
  base64) and trailing-Text-after-tool_use stripping; also OpenAI file-part ->
  Anthropic document-source translation (`parse_file_document_source`; PDF
  base64 data URI only) and url-source image translation
- `src/anthropic_api/ratelimit_unified.rs` -- tolerant parser for the
  `anthropic-ratelimit-unified-*` quota/overage response-header family
  (`parse_unified_quota` -> `AnthropicUnifiedQuota`; None when absent,
  non-UTF8 values skipped, unknown suffixes captured in `extras`) plus the
  once-per-flip overage state machine (`classify_overage_transition`); wired
  into the egress complete/stream dir-3 sites
- `src/anthropic_api/cloak.rs` -- OauthBearer-egress cloak root: shared
  config/types (`CloakMode`, `CloakConfig`, `CloakResult`,
  `ClaudeCodeIdentity`), the `cloak_oauth_egress` orchestrator, `CloakPolicyTally`
- `src/anthropic_api/cloak_policy_counter_tests.rs` -- the cloak's telemetry
  pinning set: one counter-delta-plus-log test per policy class, with the
  lossless, genuine-CC, refusal, and operator-switch controls
- `src/anthropic_api/cloak_relocation_wire_tests.rs` -- serialized-wire
  contract of the client-system relocation: synthetic user turn, local
  refusals, carried image/document blocks, breakpoint cap/ordering
- `src/anthropic_api/mod_cloak_refusal_tests.rs` -- a relocation refusal halts
  complete, stream, and count_tokens before token resolution
- `src/anthropic_api/mod_identity_line_tests.rs` -- the identity line in
  `system` on the login lane: the bytes complete, stream and count_tokens send
  with and without one, and what the wire check reports beside it
- `src/anthropic_api/mod_scope_lane_tests.rs` -- the scope lane reaches the
  recognizer only from the provider's own OAuth bearer: the recorded bare 429
  (`tests/fixtures/anthropic_api/bare_429_capture.json`) is recognized on
  complete, stream and count_tokens there, every other lane or near-miss
  response stays target scope
- `src/anthropic_api/cloak/billing.rs` -- strips the Claude Code
  billing/attribution system block unconditionally (`strip_billing_block`)
- `src/anthropic_api/cloak/identity.rs` -- transactional non-CC client system
  relocation: `<system-reminder>` text plus carried image/document blocks, the
  system prompt into the first (or a synthetic leading) user turn and each later
  system turn into the user turn beside it; identity-only system, minted
  `metadata.user_id` (`relocate_client_system` -> `Relocated` (the
  `RelocationOutcome` plus each `Landed` message) / `RelocationRefusal`,
  `mint_metadata_user_id`); also the recognized identity lines and the line put
  ahead of a Claude Code client's `system` unless its first block, or the whole
  string, is exactly one (`add_missing_identity_line`)
- `src/anthropic_api/cloak/tool_rename.rs` -- tool-name `mcp__` normalization
  over every tool-name path, recording the per-request reverse map
  (`normalize_tool_names_to_mcp`); `NamePlan` decides each name once, numbers
  a taken form and cuts one over the length limit
- `src/anthropic_api/cloak/tool_sort.rs` -- all-or-nothing stable sort of
  `tools[]` by name on the non-CC egress, gated on
  `is_non_cc && CloakConfig::normalize_tools` (`sort_custom_tools_by_name` -> `ToolSortOutcome`)
- `src/anthropic_api/wire_edits.rs` -- content-free declarations of the
  request-body edits the anthropic-api and Bedrock Invoke egresses make,
  onto the attempt's `WireTap` (`declare`, `declare_scalar_rewrite` for the
  `/system` rewrites of the system-turn lift and the cloak,
  `declare_cloak_tool_sort` for each tool the sort moved and the index it is
  sent at, the cloak
  `CloakView` / `ToolNames` snapshots taken only when a tap is present)

### openai_compat

- `src/openai_compat/mod.rs` -- `OpenAiCompatProvider` impl; reads the
  first-party bearer from `OpenAiCompatConfig::auth` (a `TokenSource`) once per
  upstream request and forwards `on_auth_failure` and
  `on_credential_rejected` to it (`new` wraps a static
  key in a `StaticToken`, `new_with_auth` takes any source); owns
  `ThinkTagAccumulator` for cross-chunk `<think>` state (`take_think_flush`
  emits held bytes before `[DONE]`, EOF, a transport error or an unusable
  event) and each stream's `StreamedReasoning` for the other dialects' lifts;
  `reply_dialect_for` picks the dialect a reply is read with; stream tail via
  `classify_stream_tail` and `missing_terminal`, and `ChoiceTail::has_cut_call`,
  which ends `[DONE]` in an error while an unfinished choice holds call
  arguments that are not whole JSON; the 2xx inline-error check
  (`detect_inline_error_2xx`) reuses the success body's parse through
  `UpstreamBody::from_parse` instead of parsing again;
  `map_openai_compat_upstream_error` builds the client error from an
  `upstream_error::UpstreamErrorRead` (tokens, gated `Retry-After`, request id)
  and routes a non-envelope (flat AWS mantle) 403 through the `aws_error` scrub;
  the optional `OpenAiCompatConfig::mantle` selects the Bedrock mantle lane
  (SigV4/bearer-signed body bytes via `mantle::sign`, no first-party Bearer,
  no-redirect client, `mantle::probe` credential check; cfg `bedrock`
  `refuse_unforwardable_mantle_media` walks the finished `messages`); resolves
  its `conversation_identity` row once in `new` and places the id as a header
  (`insert_conversation_header`, before `header_extras`) or a body field
  (`add_conversation_body_field`); `with_host_resolved_to_and_root_ca_for_tests`
  (behind `test-utils`) pins the host to a stub trusting an extra PEM root;
  `stream` captures unmodeled chunk, choice and usage members by
  `captures_stream_unknowns`; re-exports the Chat owned-key lists
  (`CHAT_CHUNK_KEYS`, `CHAT_CHUNK_MANAGED_KEYS`, `CHUNK_CHOICE_KEYS`,
  `COMPLETE_CHOICE_KEYS`) the Chat render reserves
- `src/openai_compat/carriers.rs` -- merges message and content-part
  carriers back onto the serialized `messages` when the request speaks the
  Chat dialect (`forwards_unknowns`); typed, managed and dialect-written
  names reserved; `withhold_unsent_tool_members` counts and declares the tool
  members the Chat function shape has no slot for
- `src/openai_compat/dialect.rs` -- public `ReasoningDialect` enum +
  format-tag accessors; `for_reply` (the default dialect lifts reasoning for a
  Messages or Responses client alone) and `keeps_back_plain_reasoning` (whether
  such a client's plain reasoning stays out of the next request)
- `src/openai_compat/request.rs` -- `normalize`, `select_client_extras`,
  `force_stream_include_usage`: `ChatRequest` -> OpenAI-compat wire body;
  `normalize_for_upstream` takes an `Upstream` (`Aws` on the mantle lane,
  else `OutsideAws`), and `withholds_client_user` drops an Anthropic-ingress
  client's `user` for an AWS upstream (declared and counted as a fingerprint
  withhold); `emitted_effort`, the Chat arm of `effort::egress_effort`; runs
  the history-reasoning step after the wire lifts
- `src/openai_compat/mantle_identity_tests.rs` -- (cfg `bedrock`) pins that
  the mantle lane withholds an Anthropic-ingress `user` (declared at `/user`,
  counted once) while a first-party upstream or a Chat client's own `user`
  keeps it
- `src/openai_compat/request_system_tests.rs` -- `include!`d into
  `request.rs`'s `tests` module: system-content wire and count pins
- `src/openai_compat/request_drop_level_tests.rs` -- `include!`d into
  `request.rs`'s `tests` module: log-level pin for the Anthropic-only
  field drops (cache_control, anthropic_beta, metadata)
- `src/openai_compat/reply_fidelity_tests.rs` -- a Chat upstream's parallel calls
  and reasoning arrive in order, whole and streamed; streamed usage and finish
  reason arrive once each, and an in-band error ends the stream
- `src/openai_compat/flat_rejection_tests.rs` -- `#[path]` sidecar of `mod.rs`:
  which flat rejection bodies yield a client detail, and that a credential in
  it reaches no log event or error rendering
- `src/openai_compat/response.rs` -- response normalization
  (`normalize_for_client`); lifts plain reasoning into `reasoning_details` as
  the dialect does for that client, lifts usage detail counts
  (`lift_usage_extras`, the detail objects stay on `Usage.extras`), strips
  OpenAI envelope keys after moving a non-empty upstream `system_fingerprint`
  onto `upstream_meta` (`carry_system_fingerprint`) for an OpenAI-shape
  ingress to echo, and carries unmodeled choice members on the Chat envelope
  (`COMPLETE_CHOICE_KEYS` reserved)
- `src/openai_compat/sse.rs` -- per-chunk parsing
  (`parse_event_capturing` keeps unmodeled chunk / choice / usage members on
  the Chat envelope; `CHAT_CHUNK_KEYS`, `CHAT_CHUNK_MANAGED_KEYS`,
  `CHUNK_CHOICE_KEYS` name what is never carried) +
  `ThinkTagAccumulator` for the `<think>` cross-chunk path +
  `StreamedToolCallIds` (per-stream synthesis of missing tool-call ids) +
  `StreamedFingerprint` (per-stream dedup of the upstream
  `system_fingerprint` carried on chunk `upstream_meta`) +
  `take_leading_reasoning` (reasoning that shares a chunk with a part of the
  answer goes out in a chunk before it, on the dialects that lift
  `reasoning_content`, for a Messages or Responses client);
  `mark_reported_usage` stamps `usage_input_source = ExplicitFinal` on any
  chunk whose usage carries a prompt count, and lifts
  `prompt_tokens_details.cache_write_tokens` into `cache_creation_input_tokens`
  (a total with no lifetime split; `response.rs` does the same on the complete
  path); `detect_error_envelope` maps an
  in-band `error` object to `Error::Upstream` with its status clamped via
  `http_client::in_band_error_status`
- `src/openai_compat/util.rs` -- shared `build_reasoning_detail` /
  `reasoning_detail_with_id` helpers for request/response/SSE normalizers

### openai_compat/dialects

- `src/openai_compat/dialects/mod.rs` -- `Dialect` trait (`emitted_effort`: the
  `reasoning_effort` a dialect writes) + `ReasoningDialect::as_dyn` dispatch
  table; `HistoryReplay`, the
  history-reasoning step's context (`client_key`: the Chat client's
  reasoning key per message, edit declarations by client message index,
  whether reasoning was stripped, which turns' reasoning moved to a later one)
- `src/openai_compat/dialects/openai.rs` -- the default dialect:
  `reasoning_effort` param (`none` for a client that turned reasoning off),
  lifts `reasoning_content` / `reasoning` for a Messages or Responses client,
  drops sampling params for ids `uses_modern_chat_shape` matches
- `src/openai_compat/dialects/deepseek.rs` -- DeepSeek: lift
  `reasoning_content`, strip echo-back; in preserve mode, empty
  `reasoning_content` on reasoning-less tool-call turns; effort from budget
- `src/openai_compat/dialects/vllm.rs` -- vLLM thinking models (Qwen3, MiMo):
  `chat_template_kwargs.enable_thinking`, lift reasoning_content
- `src/openai_compat/dialects/openrouter.rs` -- OpenRouter: pass-through with
  prior-turn reasoning replayed as `reasoning_details`
- `src/openai_compat/dialects/raw_think_tag.rs` -- response-side regex-strip
  of `<think>...</think>` blocks
- `src/openai_compat/dialects/passthrough.rs` -- no-op dialect for unknown
  OpenAI-compat hosts
- `src/openai_compat/dialects/streamed_reasoning.rs` -- `StreamedReasoning`:
  the per-choice state the reasoning lifts of one stream share: for a Messages
  or Responses client, the open run its deltas join, what was shown already and
  which Claude entries are withheld; `unshown_plain` leaves the same repeats
  out of a whole message
- `src/openai_compat/dialects/util.rs` -- helpers shared between dialect impls
  (strip, preserve, `join_split_reasoning` (reasoning a Responses client sent
  back as a turn of its own goes onto the answer after it),
  `replay_under_client_keys` (each turn's prior-turn reasoning under the key
  the Chat client wrote on it; a turn that carried
  both goes out under `reasoning_content` alone), drop_sampling_params,
  think-tag regex, `lift_unshown_reasoning` / `lift_reasoning_runs` (the
  whole and streamed lift of the openai, deepseek and vllm dialects),
  `strip_plain_history_reasoning`
  (assistant turns whose `reasoning_details` are all unsigned text),
  `reasoning_enabled_for_wire` reasoning-signal predicate,
  `insert_reasoning_effort`, the `reasoning_effort` emitter shared by the
  openai, deepseek and vllm dialects)

### openai_compat/wire_lift

- `src/openai_compat/wire_lift/mod.rs` -- ordered dispatch table rewriting
  Anthropic-shape body fields to OpenAI-compat wire shape. Every drop arm in
  this directory carries a `TRANSLATION-DROP:` verdict marker (see
  `src/translation_drop_metrics.rs`, and `tests/translation_drop_census.rs` for
  the grammar those markers are parsed against). Every lossy seam warns
  through `drop_unrepresentable`, drops the shape and counts it; none
  refuses the request. `content.rs` and `tool_result.rs` each own a
  per-request drop tally flushed once per lift. The lane's single
  request-volume denominator is bumped in
  `openai_compat/request.rs::normalize`, ahead of its first fallible step
- `src/openai_compat/wire_lift/content.rs` -- image content blocks (Anthropic
  base64 source and url source shapes -> `image_url`), drops documents,
  unrepresentable image sources and unmodeled blocks from other-dialect
  requests (counted via `ContentDropTally`), removes a system turn left
  empty (`assistant_turns` / `remove_emptied_turns` do the same, after the
  reasoning step, for an assistant turn from another dialect with nothing
  left to read), and strips Anthropic-only per-block `cache_control` and, from
  another dialect's text parts, `citations` (`strip_citations`, counted); on a
  `role: "tool"` turn a block holding inline media outside a media slot
  becomes the shared media placeholder text (`omit_tool_turn_media`, counted)
- `src/openai_compat/wire_lift/thinking.rs` -- assistant
  `thinking`/`redacted_thinking` blocks -> message-envelope
  `reasoning_details`
- `src/openai_compat/wire_lift/tools.rs` -- canonical `ToolDef::Custom` ->
  `{type:"function",function:{...}}` wire shape (a Chat client's own tool
  value sent back when its carried members may ride); a Chat freeform tool
  sent as written for a Chat or library request; any other `ToolDef::Other`
  dropped and counted, a freeform one as `freeform_tool_unrepresentable`;
  `carries_tool` is that rule as a predicate and `withholds_choice` the one
  for `tool_choice`
- `src/openai_compat/wire_lift/tool_use.rs` -- assistant `tool_use` content
  blocks -> top-level `tool_calls` array
- `src/openai_compat/wire_lift/tool_result.rs` -- user-message `tool_result`
  blocks -> `role:"tool"` messages, inner images hoisted into one user message
  per run; drops inner documents and unknown image sources (`ToolResultDropTally`);
  a kept element still holding inline media (a `file` block, an untagged
  block, a bare data URI string) becomes the media placeholder text block
  (`omit_inline_media`, `holds_unsent_media`, counted), and an object holding
  media is lifted as a one-block array rather than stringified
- `src/openai_compat/wire_lift/tool_choice.rs` -- Anthropic tool_choice tagged
  objects -> OpenAI bare-string / function-object form
- `src/openai_compat/wire_lift/response_format.rs` -- `output_config.format`
  -> top-level `response_format`; strips Anthropic-only field

### openai_responses

- `src/openai_responses/mod.rs` -- `impl Provider` orchestration:
  force-streams `complete()`, drains to `response.completed`; upstream-error
  mapping helpers (`map_responses_upstream_error` builds the client error
  from an `upstream_error::UpstreamErrorRead`, letting the Codex usage-limit
  body hint outrank the header `Retry-After`, and routes a non-envelope 403
  body through the `aws_error` scrub). On the mantle lane (cfg
  `bedrock`) both dispatch paths (`complete`, `stream`) serialize the body to
  bytes and `sign_mantle` the built request BEFORE the header trace and
  execute (the first-party lane is byte-unchanged: same bytes + one
  deterministic content-type), and each records the lane span fields; `probe`
  on a mantle provider routes to `mantle::probe` (credential-resolve, no
  `/models` dial) instead of the api-key GET. Also owns the lane-mapping
  helpers bridging `AuthKind` to the core tag vocabulary: `lane_format_tag`
  -> the lane-faithful tag this lane EMITS (an observation), `lane_scheme`
  -> the `ReplayScheme` this lane ACCEPTS (a revisable judgment; both
  first-party lanes share `Codex`, mantle is `Mantle`), and the crate-internal
  `AuthKind::is_codex_lane` (true only for the ChatGPT-subscription OAuth
  lane), the one predicate request and extras read for the codex wire
  dialect (no `max_output_tokens`); the codex identity headers follow the
  config's `client_identity` instead.
  `gate_unmodeled_output_items` drops unmodeled output items from a complete
  response unless the client speaks Responses
  (`client_carries_unmodeled_items`); `move_refusal_text` moves refusal parts
  into `Message.refusal` on the same test
- `src/openai_responses/mantle_guard.rs` -- what the Bedrock Mantle lane
  lets through of unmodeled request members: `MANTLE_PASSTHROUGH_KINDS` (the
  reviewed passthrough item kinds and their member shapes),
  `forwarded_passthrough`, `takes_namespace_stamps` and `WithheldCarriers`;
  each withhold declared as a Remove, counted once per request as
  `unknown_member_withheld`. `admit_cache_value` rebuilds a client
  `prompt_cache_options` / `prompt_cache_retention` from closed literal
  tables (retention `in_memory` / `24h`; options `mode` `explicit` with an
  optional `ttl` `30m`, no other member) when it parses into that captured
  shape, else `None` (withheld whole)
- `src/openai_responses/mantle_media.rs` -- (cfg `bedrock`)
  `check_forwarded_media_urls`: on the Mantle lane `normalize_request` passes
  the serialized body's `input` to `mantle::refuse_unforwardable_media_urls`
- `src/openai_responses/client.rs` -- provider construction, config, and auth
  wiring: `OpenAiResponsesConfig` (incl. `session_id` and `installation_id:
  Option<String>`, `client_identity: bool`, `persist_cookie_jar: bool`, plus
  cfg `bedrock` `mantle: Option<MantleAuth>`, which forces `client_identity`
  off), `OpenAiResponsesProvider` (client build + cookie-jar Drop
  persistence, skipped when `persist_cookie_jar` is off),
  header assembly. `build_headers` stamps the codex identity defaults and the
  `session-id` / `x-codex-installation-id` headers only when
  `client_identity` is set, in the compiled-defaults phase (before
  the `header_extras` loop, so an operator override still wins; per-request
  UUIDs win after); both ids are omitted when unset. Mantle lane (cfg `bedrock`): `cfg.mantle` `Some`
  builds a no-redirect client (`http_client::build_no_redirect`) with no
  Cloudflare cookie jar, `sign_mantle` post-build signs via
  `crate::mantle::sign`, and `record_mantle_span_fields` stamps
  `lane`/`auth_mode`/`region` on the request span;
  `with_host_resolved_to_and_root_ca_for_tests` (behind `test-utils`) pins the
  host to a stub trusting an extra PEM root;
  `new_with_cookie_path_for_tests` (behind `cfg(test)` or `test-utils`) loads
  the jar from a given path instead of `default_cookie_path`
- `src/openai_responses/types.rs` -- request wire types: `ResponsesRequest`,
  `ResponseInput` wrapper (`Item(ResponseInputItem)` | untagged
  `Passthrough(Value)` re-emitting preserved unknown input kinds),
  `ResponseInputItem` union, `ResponsesTool` flat shape;
  `ResponsesContentItem::Verbatim` (untagged, an unmodeled content part
  forwarded as written) and the prompt-cache fields `prompt_cache_options` /
  `prompt_cache_retention` / per-block `prompt_cache_breakpoint`
- `src/openai_responses/response_types.rs` -- response + SSE event wire types
  (`ResponsesResponse`, output-item union, stream events) and
  `OUTPUT_TEXT_PART_KEYS` (the `output_text` part members the render writes;
  every other part member and non-empty `annotations` are carried)
- `src/openai_responses/auth.rs` -- `apply` injects only the auth pair per
  `AuthKind` (ChatgptOauth Bearer + `ChatGPT-Account-Id`, ApiKey Bearer,
  legacy BedrockMantle Bearer); the codex identity/fingerprint headers live in
  `client.rs::build_headers`, not here. On the mantle lane (cfg `bedrock`,
  `cfg.mantle` `Some`) `apply` attaches NO `Authorization` -- the SigV4/bearer
  signer owns it post-build -- and the legacy `BedrockMantle -> apply_api_key`
  arm stays only for enum completeness (unreachable once the factory sets the
  block)
- `src/openai_responses/cookies.rs` -- persistent Cloudflare cookie jar
  (allowlist-pinned to non-secret cookie names); `default_cookie_path` is
  `ROUTECTL_COOKIE_FILE`, else `cookies/chatgpt.json` under the shared
  `routectl_core::config_dir` folder
- `src/openai_responses/scratch_jar_test_support.rs` -- test-only
  `provider_with_scratch_jar` / `provider_with_jar_in`: a cookie-backed
  provider whose jar loads from private scratch and is never saved back
- `src/openai_responses/breakpoint_blocks.rs` -- `breakpoint_blocks`: the
  `input_text` blocks this egress emits from canonical messages, in order;
  the one ordinal rule the Responses ingress records a
  `prompt_cache_breakpoint` against and the egress re-attaches it by; reads
  `SystemTurns` (`system.rs`)
- `src/openai_responses/request.rs` -- orchestrator: `translate_with_row` builds
  `ResponsesRequest` from `ChatRequest` via system/messages/tools/extras
  submodules, passing the provider's `conversation_identity` row on; owns this
  lane's single `record_translation_lane_seen` site (bumped before the first
  fallible step, so a rejected request still counts toward the drop rate) and
  counts the `cache_control_unsupported` and `thinking_type_unrepresentable`
  drops once per request; `place_cache_breakpoints` puts each recorded client
  `prompt_cache_breakpoint` back on the `input_text` block whose ordinal and
  text digest both match, counting any left unplaced once per request;
  `resolve_parallel_tool_calls` picks the sent `parallel_tool_calls` and its
  declared edit; calls `restamp_namespaces` on the built history
- `src/openai_responses/item_members.rs` -- puts the recorded members of the
  client's `function_call` and `reasoning` input items back on the items
  emitted under the same `call_id` / `id`; withholds, declares and counts
  (`unknown_member_withheld`) any entry with no emitted item to land on
- `src/openai_responses/item_order.rs` -- emits each assistant turn's items in
  the Responses client's order from `RoutectlInternal::responses_item_order`,
  matched by id; `Placement` maps each emitted item to its client `input[]`
  index for the passthrough splice and the item members, and is empty when the
  record no longer fits the messages
- `src/openai_responses/system.rs` -- canonical `system` and the system
  turns that join it -> Responses `instructions` string (`translate_system`);
  `SystemTurns` decides which turns join (none of a Responses client's), for
  `messages.rs` and `breakpoint_blocks.rs` too;
  `record_in_place_turn_withhold` records the fingerprint withheld from
  system-authority turns riding `input[]` in place
- `src/openai_responses/request_system_role_tests.rs` -- `include!`d into
  `request_tests.rs`: serialized-wire pins for system-message delivery
- `src/openai_responses/request_tool_output_tests.rs` -- `include!`d into
  `request_tests.rs`: tool-result file forwarding and the counted
  `tool_result_part_unsupported` drop
- `src/openai_responses/request_tool_result_media_tests.rs` -- `include!`d
  into `request_tests.rs`: an Anthropic-shape `tool_result` image ships as a
  typed `input_image` item, and no base64 payload rides in a text field
- `src/openai_responses/messages.rs` -- canonical `messages[]` -> Responses
  `input[]` (Message/Reasoning/FunctionCall/FunctionCallOutput items); gates
  reasoning replay per target lane through core's `replayed_reasoning.rs`;
  restores a reasoning artifact's id and scheme from a self-describing
  envelope on a `redacted_thinking` blob, re-gating the client-controlled
  claim through the same replay ladder; enforces the empty-item floor
  (producers return `Option`, `retain_replayable_reasoning` sweeps before
  emission); `restamp_namespaces` puts each replayed `function_call`'s
  `namespace` back; also translates `File` content blocks -> `InputFile`
  items with
  `file_data`, `file_id` or `file_url` (one carrier helper serves the user
  turn and the tool output; `build_tool_output_body` also forwards a native
  `input_file` block, except on the Bedrock Mantle lane; on Mantle a user
  file's `file_url` is left off the wire beside `file_data` / `file_id`, and a
  url-only user file is refused); runs every
  emitted `call_id` (both
  `function_call` and `function_call_output` sites) through `tool_id` so one
  logical id keeps one wire id and a tool result still correlates; content
  parts are forwarded, refused (`unrepresentable`, no wire slot can hold the
  value) or dropped with a WARN, per the module doc. An Anthropic-shape
  `tool_result` array that is not all text goes through the same typed item
  build as the canonical tool turn (`tool_result_block_part`,
  `build_tool_output_items`), so an image becomes an `input_image` item, a
  `tool_reference` becomes text, and a dropped part holding inline media
  leaves the media placeholder item; inline media never rides as text. An
  unmodeled content
  part follows `UnknownParts`: from the Responses ingress it is forwarded
  verbatim on ApiKey / ChatGPT-OAuth (less a `prompt_cache_breakpoint` the
  surface refuses); on Bedrock Mantle an `input_file` is rebuilt as a modeled
  file part and every other unmodeled part drops; from any other ingress it
  drops. A
  `ResponsesDropTally` flushed once per request from `build_input` (on the Err
  arm too) counts each deliberate drop class it made
  (`image_source_kind_unrepresentable`, `reasoning_detail_kind_unsupported`,
  `reasoning_format_foreign`, `reasoning_scheme_incompatible`,
  `reasoning_text_unsigned`, `tool_result_part_unsupported`,
  `content_part_unrepresentable`) exactly once, never once per dropped block;
  a withheld forwarded breakpoint goes to the shared prompt-cache tally
- `src/openai_responses/document.rs` -- canonical `Document` part ->
  `input_file`, one policy for the user turn and the tool output: a base64
  source as a `file_data` data URI, a text or content-blocks source as
  base64 `text/plain` `file_data`, a url source as `file_url`; the title
  rides as `filename` (a fixed name from the media type when untitled and
  inline); an unknown source kind, non-text inner blocks and a citations
  request drop, each counted once per request
- `src/openai_responses/tools.rs` -- canonical tools -> flat Responses tool
  shape (`translate_tools`, which omits flattened namespace members and
  splices their top-level containers back), `carries_tool` (whether the body
  carries a tool, per lane), and `body_tool_choice`: a Responses client's choice
  of its own format as written, left out with a tool that was taken off the
  request, every other choice mapped
- `src/openai_responses/extras.rs` -- reasoning translation + 8-key
  provider_extras allowlist; ignores a merged `store` value on every auth
  surface (`store: false` is always sent).
  `PromptCacheField::admission` is the exhaustive per-auth-surface table
  (`Admission::{Verbatim, Validated, Withheld}`) for the prompt-cache fields
  (`prompt_cache_options`, `prompt_cache_retention`, per-block breakpoints,
  the derived session key): the two top-level fields forward only for
  Responses-ingress requests, verbatim or (Bedrock Mantle, `Validated`)
  through `mantle_guard::admit_cache_value`; every other caller treats only
  `Verbatim` as forwarding; a withheld one is counted once per request via
  `PromptCacheWithheldTally`;
  `apply_session_cache_key` sends the hex SHA-256 of the inbound session key
  as `prompt_cache_key` when neither client nor operator set one, on ApiKey
  and ChatGPT-OAuth only (never Bedrock Mantle), whatever the ingress, and only
  when the provider's host and kind have a `conversation_identity` row; `breakpoint_text_digest` is the
  digest both breakpoint sides compare.
  `apply_reasoning` sets `effort` from the canonical value, defaults `summary`
  to `"auto"` only when the caller set none, and overlays the Responses-dialect
  remainder (`summary`/`context`/`mode`/future) carried in
  `provider_extras["reasoning"]`; summary/context/mode are independently
  emission-worthy. A client that turned reasoning off gets an effort of `none`
  with nothing beside it, or what a repair put in its place
  (`routectl_internal.reasoning_off_repaired`); `emitted_effort` is the
  Responses arm of `effort::egress_effort`.
  `apply_installation_id` stamps the resolved installation id into the body's
  `client_metadata` under `x-codex-installation-id` only when the config's
  `client_identity` is set (the resolved id wins over any request-carried `client_metadata` value,
  which a non-object value is replaced by)
- `src/openai_responses/empty_optional.rs` -- `EmptyOptionalFilter`: removes
  a returned function call's top-level `""` arguments that the called tool's
  schema lists in `properties` but not `required` (codex lane, applied by
  `response.rs` and `sse.rs`)
- `src/openai_responses/response.rs` -- Responses response -> canonical
  (output walk, finish_reason from status, usage; `cache_details` reads
  `input_tokens_details` cached / `cache_write_tokens` and a duration-named
  per-lifetime split, shared with the streaming path); stamps
  `lane_format_tag` (keyed on the `AuthKind`) on every emitted reasoning detail; carries the
  first non-empty `message` item id on `upstream_meta` as a
  `ResponsesEnvelope`, with every message item and its parts in `message_items`
  and each `output_text` part's members, non-empty `annotations` included,
  keyed by `MessageItemKey` and position;
  `translate_for_request` runs the codex-lane
  `EmptyOptionalFilter` against the request's tools; a `failed` /
  `cancelled` status is an error built by `upstream_error_from_failed`
  (shared with `mod.rs` and `sse.rs`; `upstream_error_from_object` takes the
  bare error object): the envelope's `error.type` /
  `error.code` ride as status 0, except a context-window refusal (code
  `context_length_exceeded`, or no code and Bedrock Mantle's context-window
  wording) rebuilt as a 400 with that code so it classifies `ContextWindow`
- `src/openai_responses/failed_event_tests.rs` -- `#[path]` sidecar of
  `mod.rs`: a `response.failed` / `response.cancelled` event becomes an
  upstream error on the stream state machine, the draining `complete()` and
  `stream()`; the context-window case is the 400, every other stays status 0.
  A bare `error` event with a code ends the same way
- `src/openai_responses/whole_reply_tests.rs` -- `complete()` keeps the text and
  the call order on every auth lane, whether the terminal body or only the item
  done events carry the items
- `src/openai_responses/sse.rs` -- Responses SSE state machine keyed on
  `output_index` (Text/Reasoning/ToolUse blocks); carries the lane on
  `ResponsesStreamState::new` so streamed reasoning details bear the same
  lane tag the non-streaming path emits, one detail index per vendor
  reasoning part; the completed-response chunk stamps
  `usage_input_source = ExplicitFinal` beside its usage; a `ResponsesEnvelope`
  on `upstream_meta` carries the response `created_at` on the created chunk
  and, on the first text chunk of each `output_text` part, the item's
  non-empty id and the part's `message_part` (item key from
  `MessageItemKeys`, tracked by `last_text_part`, so interleaved items and
  parts keep their own identity); refusal events go to `sse_carriage.rs` on
  every stream, and `report_refusal_cap` logs and counts parts past the
  cap; the members of a finished `output_text` part
  ride their own chunk, from `content_part.done` (`handle_part_done`) and from
  the item's done event; an unmodeled item rides one
  `OpaqueSseEvent::OutputItem` chunk (`Passthrough` block), and the codex
  lane holds back a filterable call for the `EmptyOptionalFilter`;
  `call_chunks` names each open lower call to a Chat client before a later
  call's first chunk. `HeldErrorEvent` keeps a coded `error` event until the
  stream ends and is its error only when no terminal event came.
  `report_stream_end`, which every ending of the upstream's stream passes,
  compares the finished items with the opened ones (`ItemTally`); that, an
  unplaced text delta and a done event naming another call each log one WARN
  per reply (`warn_once`). `read_terminal_body` reads a terminal event's
  `response` and logs a wrong member of it through
  `reply_read::ToleratedDefects`.
  `is_terminal_event`
  (completed / incomplete / failed / cancelled) is the lane's
  `StreamCompletion` predicate for both `complete()` and `stream()`
- `src/openai_responses/sse_odd_stream_tests.rs` -- which streams log such a
  WARN and note its kind once, at every ending, and which stay silent
- `src/openai_responses/sse_carriage.rs` -- on a capturing stream
  (`captures_stream_unknowns`), carries an unmodeled stream event whole
  (`OpaqueSseEvent::UnknownEvent`)
  and the unmodeled members of a modeled event (`KnownEventExtras`, managed
  keys stripped) on that event's own chunk; every `output_item.added`
  carries its item identity so the ingress can map upstream indexes. Also
  puts refusal text on `ChunkDelta.refusal` on every stream, read from the
  refusal events, the finished item or the terminal body (`Refusals` tracks
  what each part already emitted)
- `src/openai_responses/quota_headers.rs` -- tolerant parser for the
  `x-codex-*` quota response-header family (`parse_codex_quota` ->
  `CodexQuota`; None when absent, non-UTF8 values skipped, only
  `active-limit` / `primary-used-percent` / `primary-reset-at` typed and
  every other suffix captured in `extras`); wired into the egress
  complete/stream dir-3 sites, attached to the response and to the first
  stream chunk only

### gemini

Native Google Gemini egress (`generateContent` / `streamGenerateContent`,
  v1beta REST); auth is an API key sent as `x-goog-api-key`, OR (a
  `format = "gemini-cloud-code"` entry) an OAuth bearer against the Cloud
  Code surface.
  Gated on the `gemini` cargo feature.

- `src/gemini/mod.rs` -- `GeminiProvider` + `GeminiConfig` (fields: `id`,
  `auth`, `base_url`, `header_extras`, `user_agent`, `mode`,
  `cloud_project_id`); `new_with_auth`
  (api-key) vs `new_cloud_code` (bearer + `Arc<dyn CloudProjectCache>`,
  `base_url` defaulting to the DAILY Cloud Code host and carrying the whole
  lane -- generate + `loadCodeAssist` + `onboardUser`); re-exports
  `PROD_BASE_URL` / `DAILY_BASE_URL` plus the `is_prod_host(&str)` predicate
  (exact parsed-host match, so router surfaces name the production host
  without copying a literal) and `deprecated_alias_replacement(&str)`;
  dispatches `complete`/`stream` to the api-key or cloud-code arm by
  `GeminiAuthMode`; builds the `models/{model}:generateContent` /
  `:streamGenerateContent?alt=sse` URLs and the `GEMINI_FORMAT` (`gemini-v1`)
  reasoning tag; SSE drain (end-of-stream checked by the shared
  `StreamCompletion`); `resolve_lock` single-flight serializing cold
  Cloud Code project resolution (warm path reads the cache lock-free, then
  double-checks under the lock before onboarding once); an operator-configured
  `cloud_project_id` short-circuits resolution ahead of the cache with a
  compare-before-put write-through (a put failure WARNs, never fails the
  request), gated by the runtime-only `configured_rejected` one-way latch;
  `handle_project_rejection` is the shared hook on both cloud-code >=400 error
  branches (complete + stream) -- it latches the configured id off (WARN) when
  the host rejected exactly that value and invalidates the cache
  (`clear_if_matches`), never reissuing the request;
  `map_gemini_upstream_error` maps an `upstream_error::UpstreamErrorRead`
  (tokens via `lift_nested_status_tokens`). Wiremock tests pin the
  cloud-code transport
  (`envelope_wrap_and_response_unwrap`, `stream_unwraps_response_envelope`,
  `onboards_via_loadcodeassist`, `onboards_via_onboarduser`,
  `preserves_reasoning_and_structured_output`)
- `src/gemini/cloud_project_id_tests.rs` -- `include!`d into `mod.rs`'s
  `e2e_tests`: configured-id wiremock coverage (zero-discovery cold request,
  compare-before-put, put-failure WARN, unset-knob regression pin, the
  403 latch + rediscovery two-request pair, and the 429 non-latch)
- `src/gemini/cloudcode.rs` -- Cloud Code ("antigravity") egress:
  `GeminiAuthMode` enum; `PROD_BASE_URL` / `DAILY_BASE_URL` (the single
  source of both Cloud Code hosts; DAILY is the lane default) and the
  `/v1internal:{generate,stream}Content` paths;
  `deprecated_alias_replacement` (the single home for the server-side
  deprecated-alias map: exactly the two ids routectl's own docs recommended,
  mapped to sweep-verified replacements; cloud-code lane only);
  `{project,request,model}` request envelope + `response`-wrapper
  unwrap (non-stream and per-SSE-chunk); project-id resolution via
  `loadCodeAssist` falling back to polled `onboardUser`, cached through a
  `CloudProjectCache`; the one composed `identity::antigravity` UA on all
  three calls (generate/stream via the client default, loadCodeAssist and
  onboardUser per-request) plus a `gl-node` `x-goog-api-client` on
  onboardUser only; control-plane headers; `is_project_mismatch`
  predicate (bare `PERMISSION_DENIED`/`NOT_FOUND` classifier on an `Upstream`
  error only; auth/quota/5xx/transport left untouched) gating the mod.rs cache
  invalidation; `annotate_host_rejection` + `host_label` attach one fixed
  host-diagnostic sentence (naming the egress host and the `base_url` recovery
  path, hedged -- never asserting a host mismatch) onto the mismatch classes
  plus `RESOURCE_EXHAUSTED`, injected INSIDE the JSON error envelope under a
  routectl-owned key (prose suffix only for a non-JSON body) so the
  client-facing extractors still parse it, rebuilding the `Upstream` error with
  status/retry_after/classifier/request-id preserved; other classes pass
  through unchanged and no request is ever reissued; `map_onboarding_error`
  maps a `loadCodeAssist` / `onboardUser` failure from one capped
  `UpstreamErrorRead` parse, lifting `error.status` / `error.code` and
  redacting the body over that same parse
- `src/gemini/auth.rs` -- `apply` injects the `x-goog-api-key` header (no
  `Authorization`) for the api-key mode; key resolved per request so a managed
  token source can rotate
- `src/gemini/types.rs` -- Gemini wire types (`GeminiResponse`,
  `Content`/`Part`, `ThinkingConfig` (`thinkingBudget` | `thinkingLevel`
  oneof), `UsageMetadata` incl.
  `cachedContentTokenCount` / `thoughtsTokenCount`)
- `src/gemini/request.rs` -- `ChatRequest` -> Gemini body: `translate`,
  `provider_body` (full-body assembly incl. extras selection through
  `client_extras_for` with `MatchingIngress::LibraryOnly`), system,
  contents, tools, thinking, and response-format builders, `merge_payload_extras`;
  `carries_tool` (whether the body declares a tool);
  `withhold_developer_billing_block` screens a `developer` turn;
  `SystemTurnPlacement` (the gemini `LaterTurnPlacement`) puts a later system
  turn's text in the adjacent user content, leaving what it cannot place to
  `build_system_instruction`; tool-result media in a `functionResponse`
  (`tool_turn_text` for a `Role::Tool` turn, `tool_result_response` for an
  Anthropic-shape `tool_result`) is dropped by `drop_tool_result_media` with
  a counted record and the media placeholder, never sent as base64 text
- `src/gemini/request_drop_counter_tests.rs` -- `include!`d into
  `request.rs`'s `tests` module: the three-assertion pinning set per counted
  drop (warn/debug captured via `capture_events`, field absent from the
  EMITTED WIRE VALUE, representable sibling survives) plus the per-class
  counter deltas, and the lane's policy-action
  pinning set for `merge_payload_extras`'s managed-key override refusal
- `src/gemini/request_fingerprint_tests.rs` -- `include!`d into
  `request.rs`'s `tests` module: system-surface fingerprint withhold pins
- `src/gemini/request_extras_boundary_tests.rs` -- `include!`d into
  `request.rs`'s `tests` module: extras-source and `metadata` withhold pins
- `src/gemini/request_tool_result_media_tests.rs` -- `include!`d into
  `request.rs`'s `tests` module after `request_drop_counter_tests.rs`:
  tool-result media drops with its counted record and the placeholder on both
  carriers (Anthropic-shape `tool_result` and the `Role::Tool` turn)
- `src/gemini/schema.rs` -- `clean_schema_reporting`, `SchemaBudget`,
  `SchemaTooLarge`: JSON-Schema -> Gemini OpenAPI-subset cleaner for tool
  parameters and responseSchema; ceilings and cost model in the module doc
- `src/gemini/response.rs` -- Gemini response -> canonical `ChatResponse`;
  `translate_usage` maps `cachedContentTokenCount` ->
  `cache_read_input_tokens` and `thoughtsTokenCount` -> `reasoning_tokens`
- `src/gemini/sse.rs` -- per-chunk `streamGenerateContent` SSE parsing ->
  canonical `ChatChunk` (text + thought parts, usage); `terminal_chunk`
  stamps `usage_input_source` as `ExplicitFinal` when the terminal event
  carried its own usage, `InterimCarry` when an earlier report was folded in;
  `parse_data_line` maps a populated in-band `error` object to
  `Error::Upstream` (benign `error: null` / `{}` pass through);
  `is_terminal_event` (a candidate `finishReason` or a prompt-level block) is
  the lane's terminal predicate; tool-call ids carry a per-response prefix
- `src/gemini/sse_tests.rs` -- streaming-path unit tests for the SSE parser

### bedrock

- `src/bedrock/mod.rs` -- `BedrockProvider`; topology comment for Invoke vs
  Converse dispatch; `map_bedrock_upstream_error` / `map_error_message` (the
  lane's error mapper over an `upstream_error::UpstreamErrorRead`);
  `count_tokens_once` deposits on the attempt's wire tap the model body the
  CountTokens wrapper carries (the serialized InvokeModel body, or the
  `converse` member), via `count_tokens_body`, as `complete` and `stream`
  deposit theirs;
  owns `CLIENT_FINGERPRINT_METADATA_KEY`, the client-`metadata` key the
  Invoke, Converse and mantle Anthropic surfaces withhold through
  `src/operator_extras.rs`;
  `with_runtime_origin_for_tests` (behind `test-utils`) points a real
  provider at a mock origin; `log_unknown_family_once` (Converse only) logs
  one INFO per configured model whose model id proves no vendor
- `src/bedrock/auth.rs` -- AWS credential resolution (`Bearer` short-circuit,
  `SigV4` via `SharedCredentialsProvider`)
- `src/bedrock/signing.rs` -- SigV4 signing entry points; merges
  Authorization/x-amz-date/x-amz-security-token onto request. `apply` signs in
  the `bedrock` scope; `apply_with_service` takes the service scope as a
  parameter so non-bedrock AWS-signed lanes (mantle) can reuse the same signer
- `src/bedrock/endpoint.rs` -- fallible region-to-bedrock-runtime URL
  builders, the expected-host check behind the stream vendor-origin flag;
  ARN/bracket-suffix path encoding
- `src/bedrock/frame.rs` -- shared AWS-eventstream framing driver for both
  Bedrock egresses; owns the byte loop, the 12-byte prelude/length/CRC
  invariants, the `MAX_FRAME_BYTES` 8 MB DoS cap, fail-closed decode errors,
  the WARN/TRACE log-hygiene split (prelude-only at WARN; at TRACE the hex of at
  most 256 bytes, or their count alone with prompt redaction on), the fallible
  `FrameHandler::on_eof`; both the InvokeModel-stream and ConverseStream decoders delegate to
  `decode_frames`, which drives a `FrameBuffer` (buffered bytes + staged-prelude
  tracking, one `DecodeStep`
  per attempt) and `end_of_input_items` for the close. Also owns `frame_type` (protocol frame classification from
  `:message-type` / `:event-type` / `:exception-type`) and `exception_error`
  (builds the in-stream error, status from
  `aws_error::aws_stream_exception_status`, message bounded by
  `routectl_core::bound_for_scrub`), shared by both lanes
- `src/bedrock/eventstream.rs` -- InvokeModel-stream frame handler / payload
  interpreter (base64-unwrap of Anthropic SSE per frame, parsed by the shared
  `anthropic_api::sse::SseState` labelled `OpeningUsageOrigin::BedrockInvoke`,
  so the opener carries the same opening usage, and keeping unmodeled reply
  members when the request's lane captures them); `StreamCompletion` terminal
  `message_stop`; delegates the framing byte loop and DoS cap to `frame.rs`
- `src/bedrock/invoke.rs` -- `normalize_request` / `normalize_response`,
  `dedup_betas`: InvokeModel body assembly and response mapping;
  `flush_tool_result_media_tally` counts a tool turn's inline file bytes the
  shared Anthropic assembly replaced with the media placeholder on this lane
- `src/bedrock/betas.rs` -- `withhold_betas`, `union_and_deposit_betas`:
  `anthropic_beta` handling shared by the Invoke body and the Converse bag;
  one TRACE per normalized attempt names the shipped set
- `src/bedrock/count_tokens.rs` -- CountTokens lane body assembly: the
  `invokeModel` union member (invoke body verbatim, base64) and the
  `converse` member (four-key allowlist), and the `inputTokens` response
  parse. No status is mapped to a capability signal (posture recorded at the
  `count_tokens` call site in `src/bedrock/mod.rs`)
- `src/bedrock/body_fields.rs` -- the unconditional Bedrock body drops, no
  operator knob: `drop_unrepresentable_body_fields` (`mcp_servers` never
  forwarded on either carrier; each carrier's last mutation) and
  `drop_orphan_tool_choice` (a `tool_choice` with no non-empty `tools`, on the
  Invoke body that ships); every other key passes through

### bedrock/converse

- `src/bedrock/converse/mod.rs` -- groups Converse adapter (vendor-neutral
  envelope); `normalize_reply`: a whole reply for the client that sent the
  request, its lost citations counted
- `src/bedrock/converse/types.rs` -- request wire types (`ConverseRequest`,
  AWS-shape content blocks, `ToolConfig`, `InferenceConfig`,
  `ConverseDocument` with its optional `citations` /
  `ConverseCitationsConfig`, `ConverseSearchResult`, the `searchResult` block of
  a message or a tool result)
- `src/bedrock/converse/response_types.rs` -- response + ConverseStream event
  wire types
- `src/bedrock/converse/request.rs` -- canonical -> Converse request body
  orchestrator (camelCase + `additionalModelRequestFields`); owns
  `ClientFingerprintStripTally`, the per-request tally the lane's
  fingerprint-strip sites share, flushed on both the Ok and the Err arm so one
  request counts exactly one policy action however many sites stripped; runs
  `anthropic_api::output_schema::inject_additional_properties_false` once on
  the FINAL `additionalModelRequestFields` bag (after every filter), its bound
  errors failing the request before any send; `sent_max_tokens` sends the
  resolved ceiling as `maxTokens` when the caller set none and the shipped
  thinking is the legacy `enabled` shape
- `src/bedrock/converse/request_tests_output_schema.rs` -- `#[path]` test
  module of `request.rs`: whole-`normalize_request` pins for the
  `additionalProperties: false` repair on the shipped
  `output_config.format.schema`
- `src/bedrock/converse/system.rs` -- canonical `system` plus the lifted
  `Role::System` turns -> Converse `[{text}|{cachePoint}]` block array
  (`build_system`); `later_turn_text` (a later system turn as user-message
  blocks), `count_lifted_turn_markers`, `declare_moved_system_turns`; its
  fingerprint-strip sites record into the request's shared tally
- `src/bedrock/converse/messages.rs` -- canonical messages -> Converse
  messages: `build_messages_counted` per-role dispatch (threads the caller's
  `ClientFingerprintStripTally` for a `developer` turn's withhold;
  `build_messages` is a test-only shim; `SystemTurnPlacement` (the Converse
  `LaterTurnPlacement`) records each
  later system turn moved into a user message or left for `build_system`),
  the three document paths
  (`translate_document`, `document_to_tool_result`, the raw
  Anthropic-shape array element), image/tool_result carriers (a bare object
  takes the array element's typed dispatch, an `image_url` data URI becomes
  the toolResult `Image` variant via `image_url_to_tool_result`, and the JSON
  fallback `tool_result_json` drops a value holding inline media for a
  placeholder, counted as `tool_result_media_unrepresentable`), the search
  results `SearchResultForm` lets through as `searchResult`
  (`converse_search_result`; tests in `messages_search_result_tests.rs`); a
  tool-role turn's part markers collapse into one sibling `cachePoint` after its
  `toolResult`. Three per-request drop tallies flush unconditionally from
  `build_messages_counted` (so the
  Err arm counts too); `ReasoningSkipTally::flush` also owns this lane's single
  request-volume denominator
- `src/bedrock/converse/tools.rs` -- canonical tools/tool_choice -> Converse
  `toolConfig` ({auto/any/tool} union); backfills a reserved dummy `toolSpec`
  when the translated transcript carries a `toolResult` but no tools survive;
  `bag_carries_builtins` / `insert_builtin_tools`: Anthropic-defined tools ride
  the `additionalModelRequestFields` bag, else drop with a counted verdict;
  `carries_tool` (whether `toolConfig` or the bag carries a tool)
- `src/bedrock/converse/extras.rs` -- `build_additional_fields`
  (`insert_thinking`, `insert_anthropic_beta`, `insert_client_output_format`):
  assembles the Converse `additionalModelRequestFields` bag; the client
  `metadata` is replaced by the operator's own value;
  `project_bag_for_non_claude` cuts the bag of a provably non-Claude model to
  the operator's members (counted as `anthropic_format_unrepresentable`)
- `src/bedrock/converse/citations.rs` -- Converse citations -> the citations of
  a Claude text block, whole (`read_block`) and streamed (`StreamedText`);
  `LOCATION_KINDS` is the table of location kinds; `count_lost` counts a reply
  that lost some
- `src/bedrock/converse/response.rs` -- Converse response body -> canonical
  (content walk; `translate_for` the client, which decides whether citations
  are kept and text blocks stay apart; stopReason map, cacheDetails ->
  cache_creation, each `ttl`
  parsed by the core duration grammar; an unparseable one stays unknown
  lifetime inside the write total)
- `src/bedrock/converse/eventstream.rs` -- ConverseStream binary-frame
  decoder; per-block-index state map; a Messages client's text block bounds and
  citations as opaque events; terminal frame `messageStop`; the
  `metadata` usage chunk stamps `usage_input_source = ExplicitFinal` and
  `usage_from_vendor_endpoint`

### Tests

- `tests/common/mod.rs` -- thin re-export shim of `routectl_core::test_utils`
  (the single source of truth for the canonical scenario builders); enabled
  via the `test-utils` dev-dependency feature on core
- `tests/cookie_free_child/mod.rs` -- `in_cookie_free_child`: runs an
  openai-responses test body in a child process whose environment names
  only its own scratch config folder, passing on the snapshot knobs
- `tests/anthropic_api.rs` -- coordinator for the Anthropic Messages API
  egress test binary: gates the whole binary on `anthropic-api`, holds the
  shared fixtures/helpers, and declares the per-scenario submodules under
  `tests/anthropic_api/` (`request_normalization`, `cache_control`,
  `response_normalization`, `sse`, `integration`, `beta_headers`,
  `count_tokens`, `unified_quota`, `probe`, and `mantle` under cfg `bedrock`)
  via `#[path]` so they stay one binary; covers wiremock-based complete +
  stream (incl. `anthropic-ratelimit-unified-*` quota carrier wire-in:
  complete populates `ChatResponse.upstream_meta`, stream carries it on the
  first chunk only, absent family yields None). `mantle` pins the Bedrock
  mantle lane against a mock upstream: bearer- and SigV4-signed egress
  (`AWS4-HMAC-SHA256` `Authorization` scoped to
  `.../bedrock-mantle/aws4_request` + `x-amz-date`), no `x-api-key`,
  `anthropic-version` + bare model id on the wire, a signed `count_tokens`, a
  no-redirect client, and an AWS-shaped 403 (`SignatureDoesNotMatch`)
  round-tripping to `FailureClass::Auth`; also the mantle `mcp_servers`
  withhold and forwarded-media URL refusal on messages and count_tokens
- `tests/anthropic_overage_tracing.rs` -- captured-subscriber tracing coverage
  for the overage-flip log: a flip into overage emits one WARN with the
  non-secret quota fields, steady state is silent, recovery emits one INFO;
  each quota header value on both lines is scrubbed;
  isolated binary so the thread-local capture subscriber does not leak
- `tests/anthropic_reasoning_format_redaction.rs` -- isolated binary pinning
  the foreign-format WARN's `skipped_formats` field under
  `ROUTECTL_LOG_REDACT_PROMPTS=1`: a recognized format tag still echoes, an
  unrecognized one collapses to `<unrecognized>`; isolated because the
  redaction knob freezes on first read per process
- `tests/responses_reasoning_format_redaction.rs` -- isolated binary pinning
  the OpenAI Responses foreign-format DEBUG `formats` field under
  `ROUTECTL_LOG_REDACT_PROMPTS=1`: a recognized non-Responses tag still
  echoes, an unrecognized one collapses to `<unrecognized>`; isolated because
  the redaction knob freezes on first read per process
- `tests/egress_proxy_policy.rs` -- isolated binary pinning the host-keyed
  egress proxy policy across every provider transport, loopback and external,
  `http://` and `https://`; isolated because proxy variables are process-global
- `tests/context_management.rs` -- wiremock-driven complete() + streaming
  end-to-end for context-management emulation; asserts beta-header strip,
  context_management body-key strip, and thinking-block injection; gated on
  `#[cfg(feature = "anthropic-api")]` (run with `--features test-utils` to
  exercise helpers that pre-populate the thinking cache)
- `tests/openai_compat.rs` -- wiremock-based complete + stream tests for
  openai-compat egress (DeepSeek multi-turn, etc.); the cfg(`bedrock`)
  `mantle` submodule pins the mantle lane on the wire (bearer + SigV4
  `bedrock-mantle` scope, no first-party Bearer, no-redirect 3xx, 501
  count_tokens, credential-resolve probe, end-to-end AWS-403 scrub->Auth +
  429 retry_after preservation, and the forwarded-media URL refusal)
- `tests/aws_region_egress.rs` -- raw-socket tripwire pins: native Bedrock
  built directly with a host-altering region is refused at construction, and
  each mantle lane present in the feature set sends nothing (no connection,
  auth header, or body) and fails with a config error
- `tests/codex_identity_fingerprint_coherence.rs` -- single-test binary: with
  a configured codex identity installed, a provider presenting the codex
  client identity sends that version in its User-Agent and `version` header,
  and its User-Agent equals the refresh client's `codex_user_agent()`
- `tests/bedrock_default_chain_resolve.rs` -- isolated binary pinning
  `bedrock::auth::resolve(DefaultChain)` under a scrubbed `AWS_*` env with IMDS
  off: no credential source -> `Error::Auth`, env credentials -> SigV4 with those
  values, never a panic while the chain builds; isolated because the chain
  reads process-global env
- `tests/bedrock_rejected_betas.rs` -- Invoke + Converse egress pins for the
  `withheld_betas` withhold (client flags otherwise verbatim, floor escape
  hatch, Converse drop counter, a non-Claude Converse bag counted under
  `anthropic_format_unrepresentable`, empty set withholds nothing)
- `tests/bedrock_streaming.rs` -- scoped Bedrock integration tests over the
  public credential-resolution / auth-dispatch API (`bedrock::auth::resolve`
  Bearer vs SigV4 variants across regions)
- `tests/contract_egress.rs` -- canonical -> Anthropic+openai-compat wire body
  snapshots via insta
- `tests/contract_egress_bedrock_invoke.rs` -- canonical -> Bedrock-Invoke
  (Anthropic-shape) body snapshots
- `tests/contract_egress_bedrock_converse.rs` -- canonical -> Bedrock-Converse
  vendor-neutral body snapshots, plus the order and values of tool results,
  cache points, reasoning and calls in requests and whole replies
- `tests/mid_conversation_tool_changes.rs` -- one request (top-level system
  plus a `tool_addition` system turn) through the anthropic-api, Bedrock
  Invoke, openai-compat, Responses and Gemini egresses, pinning
  where the turn and its unmodeled block survive or are counted as lost
- `tests/later_system_turns.rs` -- leading vs later system turns on the
  anthropic-api, Bedrock Mantle and Bedrock Invoke egresses: where the leading
  run and each later turn land (in place, carried into a user turn, or lifted
  after the run) and the wire `system` bytes a later turn leaves unchanged
- `tests/anthropic_lanes/mod.rs` -- `LANES`: the anthropic-api, Bedrock Mantle
  and Bedrock Invoke providers, each normalizing a request to its final body
- `tests/anthropic_request_content.rs` -- tool results, cache markers, replayed
  reasoning, citations and document titles in the final body of every lane in
  `LANES`
- `tests/contract_egress_openai_responses.rs` -- canonical -> OpenAI Responses
  body snapshots; pins flat tool/tool_choice shapes, the api-key
  `max_output_tokens` passthrough, and the store lock on the bedrock-mantle
  and api-key lanes
- `tests/contract_response_egress.rs` -- canned upstream body -> canonical
  `ChatResponse` (Anthropic + openai-compat)
- `tests/contract_stream_egress.rs` -- canned SSE bodies through `stream()`
  asserting canonical chunk sequence (catches stream-ordering and usage-merge
  regressions)
- `tests/translation_drop_census.rs` -- the `TRANSLATION-DROP:` marker grammar
  and the content-pinned marker population and registers over the
  request-translation surfaces
- `tests/translation_drop_census/marker.rs` -- the marker parser itself
  (surface enumeration, test-file predicate, per-marker parse), as a shared
  module so the welds built on the census consume one parse rather than each
  re-deriving one that could disagree
- `tests/translation_drop_census/seed.rs` -- the `SEED-VERDICT:` marker
  grammar, the providers + router `src` sweep and the `Baked seed verdict`
  comment-coverage sweep; a child of the marker parser
- `tests/seed_verdict_census.rs` -- the seed census: the pinned
  `(crate, file, tag)` table of `SEED-VERDICT:` markers, the baked-comment
  coverage guard and grammar controls
- `tests/translation_drop_census/counter.rs` -- the counter side of the census:
  every `record_translation_drop` / `record_translation_policy_action` /
  `record_translation_lane_seen` call in the crate's production source, with
  lanes resolved through their constants' definitions and classes resolved
  through the `for (fired, class) in [...]` tally tables. Offset-based rather
  than line-based, since rustfmt wraps a fully-qualified call's arguments onto
  following lines; an unresolvable lane or class is an error, never a skipped
  call
- `tests/translation_drop_counter_weld.rs` -- the counted contract: exact-set
  equality in both directions between the marked drop vocabulary and the
  counted one (on `(lane, class)`), the marked and counted policy-action
  vocabularies (on class alone), the asserted DISJOINTNESS of the two, every
  `test=` name resolving to a function in the tree, and one
  `record_translation_lane_seen` site per lane -- each with its planted-defect
  control
- `tests/system_fingerprint_sweep.rs` -- cross-lane sweep of every enabled
  egress's system surfaces and ingress extras against content-pinned registers
- `tests/translation_drop_scope_weld.rs` -- the scope weld: the four
  request-translation surfaces hold exactly the content-pinned in-scope file
  list plus the exempted files, each exemption carrying its reason, so a new
  file in a swept directory cannot pass the census unclassified
- `tests/translation_drop_declared_loss_weld.rs` -- the declared-loss contract
  at SYMBOL granularity: side A is a `warn!`/`debug!` whose message matches a
  loss vocabulary (read over the macro's whole delimited argument list, since
  rustfmt wraps them), side B is markers attributed to their nearest enclosing
  `fn`, DERIVED from position with no marker field. Every loss-declaring log is
  accounted for by a marker, by the log-and-count tally-emitter shape, or by
  all-callers-marked attribution; every loss-claiming marker's symbol declares
  that loss through a log, a counter, or the `silent` tag; and a `structural`
  marker sharing a symbol with a loss log is refused unless content-pinned with
  its adjudication. Four content-pinned registers, occurrence-counted
- `tests/cloak_baseline_weld.rs` -- `TIER_ONE` / `TIER_TWO` / `Gate`: the
  credential-lane transform register, welding the parsed cloak-module item
  population to tier 1 by occurrence count and pinning tier 2's anchors, gates
  and tests where no derived side exists
- `tests/weld_support/cloak_population.rs` -- `population_files`,
  `eligible_items`: the `syn` item derivation behind tier 1, refusing every
  shape whose reach or body a pre-expansion parse cannot decide
- `tests/weld_support/item_resolve.rs` -- `holds_fn`, `holds_named_item`,
  `crate_rust_sources`, `holds_task_id`: the one name-resolution and
  threat-surface vocabulary every weld register in this crate shares

## routectl-router

- `src/lib.rs` -- crate root; re-exports `Config`, `Router`, `ResolvedModel`,
  factory builders, the `activation` inventory types (`ActivationState`,
  `ActivationEntry`, `ActivationStatus`, `UnresolvedReason`,
  `ActivatedChange`, `DeactivatedChange`, `ActivationDelta`,
  `compute_activation`, `diff` as `diff_activation`,
  `provider_kind_for_oauth_id`), the pool build / eligibility types
  (`PoolPlaceholder`, `PoolReport`, `PoolEligibility`), and the `doctor` report
  types (`Status`, `Finding`, `DoctorPanels`,
  `DoctorReport`, `ProbeOutcome`, `overall_exit`); also the typed learn-write
  inputs `LearnKey` / `NegativeEvidence` with the lapse rule
  `negative_lapsed`, the provider-or-pool resolver `resolve_model_provider` /
  `ModelProviderTarget`, and the create-new config writer `write_config_new` /
  `ConfigCreateError`; plus the account-reading read surface (`ObservationStamp`,
  the `quota::view` types and `STALE_AFTER`, `ReportState`, `LengthClass`,
  `ReadingSource`, `Started`, `RejectionReason`, `RejectionTotals`,
  `UsageVendor`, `BodyError`, `MAX_USAGE_BODY_BYTES`), the `ReadingRecorder`
  contract, and `AccountIdentities` / `AccountIdentity` / `PolledUsageRejection`
- `src/activation.rs` -- PURE auto-activation inventory (imports
  only `config`, `alias_walk::walk_value` and `routectl_auth::LocalProbe` --
  no `router`/`factory` dep, so activation
  state is "never traffic" by construction). `compute_activation(probes:
  &[(&str, LocalProbe)], config) -> ActivationState` is pure + infallible: the
  candidate universe is the caller-supplied probe slice (each
  `routectl_auth::oauth::known_provider_ids()` id paired with its local
  probe), each id maps via the hardcoded `provider_kind_for_oauth_id` table
  (public, so the CLI's login output reads the same map)
  (`anthropic`->`anthropic-api`, `codex`->`openai-responses`,
  `xai`->`openai-compat`, `antigravity`->`gemini`; read from the descriptor's
  `VENDOR_ROWS`) gated by
  `is_config_provider_kind` -- a kind no `[providers.X]` block can declare in
  this build yields `Unresolved{NotCataloged}` regardless of probe outcome
  (today only when the owning cargo feature is off), otherwise
  `Present`->`Activated`, `Missing`/`Expired`/`StoreUnavailable`->the matching
  `UnresolvedReason` (snake_case reason codes; a future `#[non_exhaustive]`
  `LocalProbe` variant maps conservatively to `Unknown`).
  `referenced_by_aliases` is true iff a configured provider's `credential`
  (read through `api_key_ref()`) names `oauth://<id>` (bare or
  `#seat-label`) AND that provider is reachable
  through the alias->nickname->model->provider walk, directly or as a member of
  the pool the model names (`alias_reached_provider_entries`, shared with
  `unresolved_alias_referenced_entries`;
  `reachable_model_nicknames` unions `reach_into` over every alias value,
  glob keys included; `reach_into` adapts `alias_walk` and skips only a
  branch past the shared depth bound). `diff(prev,
  next) -> ActivationDelta` is pure and emits NO tracing (the server maps
  deltas to events): newly-activated + newly-deactivated (with the new reason)
  only, nothing for unchanged or reason-only-among-unresolved changes.
  Redaction: every field is a display-safe discriminant (provider id, kind
  token, reason code, bool) -- never a token, path, or env value.
  `ActivationState` is a read-only newtype over a `BTreeMap<String,
  ActivationEntry>` (iter/get/len/is_empty; no mutation surface, honoring the
  immutability invariant); growth types are `#[non_exhaustive]`. The
  bare-vs-seat-labeled `oauth://<id>` parse is factored into the
  crate-public `oauth_id_from_api_key_ref` (named for the `api_key_ref()`
  reader it parses), shared with
  `router/chain.rs`'s discovery-time `context_window_for`
- `src/alias_walk.rs` -- the bounded walk over `[aliases]` chains, pure and
  crate-private (imports only `config::AliasValue`; no `router`/`factory`
  dep). `walk_value`/`walk_entry` visit entries in written order, a literal
  alias key first (descending one level), else a caller-supplied leaf
  callback (`WalkedEntry::{Alias, Leaf, Unknown}`); one bound,
  `ALIAS_DEPTH_BOUND` (8, the value of the public
  `ALIAS_MAX_RECURSION_DEPTH`). The caller's `on_overflow` sets the policy:
  `router/alias_match.rs` fails the whole chain with `Error::Config`;
  `activation.rs` returns `Ok`, which skips only the overflowing branch
- `src/doctor.rs` -- serialize-safe `routectl doctor` report data types
  (orchestration + rendering stay CLI-side): `Status` (fixed
  `Pass`/`Warn`/`Fail` triad), `Finding`
  (`section`/`name`/`status`/`detail`/`remediation` -- messages are
  operator-facing, never a token/path/env value), `DoctorPanels` (extensible
  `Option`-field panel bag), and the capability truth-matrix panel types
  `CapabilityMatrixPanel`/`MatrixLane`/`MatrixCell`/`MatrixAvailability`/
  `MatrixReplaySummary` (rows = learned lanes `provider_entry#upstream` with
  their mapped nicknames and provider kind; cells = verdict + source + layer +
  learned `evidence` grade + routing action + age + the resident learned
  entry's epoch-ms first-seen / last-seen / expiry and encoded `value`, its
  output `ceiling` with `ceiling_usable`, plus `overrode_layer`, resolved
  through the precedence seam's display mode, with
  `MatrixNicknameAction` (nickname, verdict, layer, evidence, action) listed whenever the
  lane's nicknames disagree on the verdict or the action; availability
  tri-state available/empty/unavailable so a read failure can never render as
  an empty registry; the replay tally of rows read / replayed / skipped by
  reason; `MatrixSource` `resident` / `ledger_replay` naming the learned
  layer's origin, and `MatrixWarm { outcome, class, summary }` -- the
  resident registry's boot warm (`class` is an `unreadable` warm's path-free
  failure class), carried only by a `resident` panel, which in turn carries
  no `replay`), and `DoctorReport { schema_version, findings, panels }`.
  `overall_exit(&[Finding]) -> i32` is the STABLE exit-code contract shared by
  both diagnostics surfaces: nonzero iff any finding is `Fail`
  (`Pass`/`Warn`/empty -> 0), pure in the slice and order-independent.
  Re-exports `routectl_core::ProbeOutcome`; all these types plus
  `overall_exit` are re-exported from the crate root (`lib.rs`) and consumed
  by the CLI `provider probe` + `doctor` commands
- `src/config/mod.rs` -- Config schema root: the top-level `Config` struct
  (all
  `[server]`/`[providers]`/`[models]`/`[aliases]`/`[retry]`/`[cache]`/`[capability]`/`[mitm]`/...
  tables) with `version: u32` schema stamp and `pools: BTreeMap<String,
  PoolEntry>` (the `[pools.<name>]` account-grouping table). Declares the
  `entry_shape`, `pool_key` and `provider_descriptor` submodules (public
  re-exports `Format`, `Auth`, `Cloud`, `is_bare_key`) and re-exports the
  `pool` + `schema` + `tuning` + `validate` submodules so every internal
  `crate::config::X` path and crate-root `routectl_router::` re-export
  resolves
- `src/config/entry_shape.rs` -- the shape rules one `[providers.X]` entry
  meets on its own: exactly one carrier, `base_url` a plain http(s) URL (no
  userinfo, query or fragment), and the per-format applicability table for
  format-specific keys. `shape_refusals` returns every broken rule at once;
  the provider plan applies it on every build path and
  `collect_config_validation` reports all of it in one pass
- `src/config/pool.rs` -- the `[pools.<name>]` block: `PoolEntry` (`members:
  Vec<String>` of provider entry names, `seat_selection: SeatSelection`,
  `accepts_new_logins: bool` growth marker, the pool tier of the tiered
  tuning keys; `deny_unknown_fields` +
  `non_exhaustive`, constructor `PoolEntry::new` + `with_seat_selection` /
  `with_accepts_new_logins` and one `with_<key>` builder per tuning key),
  plus `Config::seat_selection_for(name)` -- the
  ONE resolution of a dispatch target's in-force strategy (a pool's own, else
  its claiming pool's, else the `fill-first` default for a standalone provider)
  -- and `Config::provider_entry_for_target(name)` /
  `provider_kind_for_target(name)` -- the ONE provider-or-pool-aware
  resolution of a `[models.X] provider` value to its `[providers]` entry (or a
  pool's first resolvable member) and its kind, read by the price-table and
  model-facts paths -- and `Config::target_includes(name, entry)`, whether that
  value can dispatch to a given provider entry
- `src/config/pool_key.rs` -- `PoolKey`, what every member of one pool must
  share (format, normalized destination, auth, OAuth vendor, effective
  `cloak_mode` / `cloak_strict_mode`), its `differing_fields` comparison read
  by `validate_pools`, and `ProviderEntry::effective_cloak`, the one
  resolution of an entry's cloak settings that the build path also reads.
  `normalized_base_url` is the form two spellings of one base URL share
- `src/config/provider_descriptor.rs` -- the provider descriptor: the public
  `Format` enum and two const tables. `FORMAT_ROWS` gives per format the stored
  family token and, per carrier (base URL or AWS), the `EgressKind` and accepted
  `Auth` values; `VENDOR_ROWS` gives per managed OAuth vendor its format,
  writer default base, allowed hosts and client-identity flag. Lookups
  `format_row` / `vendor_row`, and the two pure predicates over the vendor
  rows: `containment` (may this entry carry a managed vendor token) and
  `client_identity` (does it present the vendor's generated identity); read
  by `ProviderEntry::kind_str` / `egress_kind`, the provider plan and
  `provider_kind_for_oauth_id`
- `src/config/tuning.rs` -- the ONE precedence for the tiered tuning keys
  (`circuit_failures`, `circuit_cooldown_ms`, `rpm_limit`, `request_timeout_ms`,
  `stream_first_byte_timeout_ms`): `resolve_tuning(config, entry, model_ms)`
  resolves each key through only the tiers it supports (breaker threshold,
  cooldown and RPM: provider > pool > default; request timeout: provider >
  pool > `[retry]` > default; first content: model > provider > pool >
  `[retry]` > default; the pool is the named pool, or the pool claiming the
  provider) and returns
  `ResolvedTuning`, each cell a `Resolved { value, source: TuningSource }`
  (render tokens model / provider / pool / global / default); the shipped
  defaults live only here. `gate()` yields the crate-internal `GateTuning`
  every runtime-state slot is seeded from
- `src/config/schema.rs` -- Config value types: `ProviderEntry`, one flat
  `[providers.X]` struct for every provider (`format: Format`, exactly one of
  `base_url` or `cloud: Option<Cloud>`, one `credential` string, `auth: Auth`,
  then companions and tuning; `deny_unknown_fields`, runtime policy
  flattened); `Cloud::Aws { region }` is the cloud carrier. Readers:
  `format()`, `kind_str()` / `egress_kind()` (from the descriptor row),
  `api_key_ref()` (the credential when it is a store reference, `None` for
  the `aws://` forms and `forwarded`), `forwarded_base_url()`,
  `anthropic_api_base_url()`, `classifiable_egress_base_url()` (the configured
  base URL, or the endpoint a cloud entry's region derives; `None` for a
  region that fails admission), `cache_capability()` and the per-block pair
  `per_block_breakpoints_enabled()` / `supports_per_block_breakpoints()`;
  code-built constructors (`openai_compat`, `anthropic_api`,
  `openai_responses`, `gemini`, `cloud_aws`, and `for_managed_login` for a
  managed-login vendor's own entry) plus `with_*` builders.
  `CONFIG_PROVIDER_KINDS` + `is_config_provider_kind` bound a kind string to
  what this build's formats can resolve to. Also `ModelEntry` (model facts and
  `pricing`), `AliasValue`, `ServerConfig` / `ServerAuth`, `PricingConfig`
  (`cache_write_rates` / `set_cache_write_rate`), `CacheConfig`,
  `CacheCapability`, `MitmConfig` (transport only; a forwarded credential is
  a provider's `credential = "forwarded"`), `CapabilityConfig`,
  `WindowGateConfig`, `UsageConfig` (`db_path`, `retention_days`, and the
  hot-reloading `poll` switch for the background usage poll), `ProviderRuntimePolicy`, `SeatSelection`,
  `ReasoningDialect` / `HistoryReasoning`, and `RetryPolicy` (`classes:
  BTreeMap<ConfigFailureClass, u32>`, the `[retry.classes] <class> = <n>`
  same-target retry counts; `hard_retry_cap`, `max_honored_retry_after`;
  `deny_unknown_fields`);
  `redact_secrets` / `secret_uris` for display (an `env://` ref through
  `routectl_auth::secret_uri_for_display`). The whole `Config` tree
  derives `schemars::JsonSchema` so `schema_gen.rs` can render the committed
  `routectl.schema.json`
- `src/config/validate.rs` -- Config version preflight + non-schema
  validation: `version: u32` schema-stamps the file (`CURRENT_CONFIG_VERSION
  == 5`); `preflight_config_version(raw_toml)` reads `version` off the RAW
  TOML before the `deny_unknown_fields` typed deserialize, failing closed with
  `ConfigVersionError` {TooNew -> upgrade the binary; TooOld / Missing (no
  `version` key at all) -> `CONFIG_VERSION_REMEDIATION`, never mutated on
  load} rather than a confusing unknown-field error.
  `CONFIG_VERSION_REMEDIATION` (crate-root re-export) is the one remediation
  string (move the old file aside, run `routectl init`, see
  `docs/CONFIGURATION.md`) both refusals end with and doctor reads, so the
  advice cannot drift.
  `preflight_raw_config(raw_toml) -> Result<(), RawConfigPreflightError>`
  (`#[non_exhaustive]`, `Display` is the wrapped check's own message) is THE
  public raw-text driver every caller runs once: version first
  (`RawConfigPreflightError::Version`), then the retired-key table in
  `retired_keys.rs` (`RawConfigPreflightError::RetiredKeys`), so an older or
  versionless file is told about its version rather than its keys.
  Unparseable TOML passes both so the typed deserialize reports the real
  syntax error. `message_safe_key` renders an operator-written key through
  `routectl_core::render_operator_text` and caps it (256 chars) before any
  message interpolates it. Callers: the shared
  loader (`parse_config_only`) and the CLI edit pipeline (`preflight` and the
  candidate `gate`)
- `src/config/retired_keys.rs` -- the ONE retired config-key table and its
  raw-text pass. `RETIRED_KEYS: &[RetiredKey]` (`path` of literal segments
  or `"*"` for any one entry name, `refused_value` for a value-only
  retirement on a live key, `replacement` text); no row path may prefix
  another. `preflight_retired_keys(raw, table)` parses once, expands `*` over
  sorted entry names, collects every hit from every row and returns ONE
  `RetiredKeysError` whose `Display` is one line per key sorted by path,
  `` `<path>` is retired: <replacement>; delete it ``, never a value.
  `retired_key_message(dotted_path)` gives `config set` the same line for a
  retired key or any path beneath one (value-only rows never match).
  `shown_key_path` renders a key path for a refusal, a segment that is no bare
  key as `QUOTED_NAME_PLACEHOLDER`; `config_error.rs` shares it. The
  sidecar builds its per-row and dense fixtures from the docs/CONFIGURATION.md
  "Retired config keys" table and asserts it lists exactly the rows, so a new
  row plus its doc line is covered by the table-driven, dense, prefix,
  schema-weld and edit-parity tests with no new test code
- `src/config_error.rs` -- the single production `Config` parse funnel
  `parse_config(text) -> Result<Config, String>` (re-exported from the crate
  root; consumed by `serve`/hot-reload load and every CLI config load) plus
  its did-you-mean enhancer: on a serde `unknown field`/`unknown variant`
  failure it reads the offending token + the candidate list out of serde's own
  message (`split_unknown_name`, also for the CLI), scores each candidate with
  `strsim::jaro_winkler`, and appends a `did you mean `Y`?` line for the
  closest match at/above `SUGGESTION_THRESHOLD` (0.7); no second field-name
  registry (the candidate list is serde's own, so it cannot drift). Before that
  line, `unknown_key_line` names a refused key and its table, never a value;
  `is_showable_key` (lower-case letters and `_`, at most 40, or exactly a field
  of the schema or a failure class) decides whether the key's name is shown or
  `WITHHELD_KEY` stands for it. A value of the wrong type (`is_rejected_value`)
  gets a line with the fixed part of its table (`REJECTED_VALUE_TABLE`). All are
  re-exported for the CLI's `parse_error_redaction`, which holds the wording. A
  message neither line applies to passes
  through unchanged -- never a new error class. Tests of the key line:
  `config_error_unknown_key_tests.rs`
- `src/config_locate.rs` -- `locate_dotted_path(raw_text, dotted) ->
  Option<usize>`: the 1-based source line of a dotted TOML key path, via
  `toml_edit`'s span-retaining immutable `Document` parse. Lets `config check`
  prefix a semantic validation error with the `config.toml` line that produced
  it; returns `None` (caller falls back to the plain message) when the text
  does not parse, the path is absent, or the key/item carries no span
- `src/config_write.rs` -- the SINGLE config.toml write primitive:
  `edit_config_toml(path, base_bytes_snapshot, edit_fn)` acquires a sibling
  `config.toml.lock` advisory fd-lock, re-reads the file under the lock,
  byte-compares against the caller's snapshot (mismatch =
  `ConfigWriteError::Conflict`, nothing written, no retry loop), parses the
  RE-READ bytes into a `toml_edit::DocumentMut`, runs the caller's closure
  (which owns validation and returns `EditOutcome::{Modified,Unchanged}` or
  its own error, surfaced transparently as `Edit(E)`), and atomically writes
  only on `Modified`. `write_config_atomic` (mode-preserving temp + fsync +
  rename + parent-dir fsync) lives here --
  the one atomic config writer in the workspace. `EditResult` reports
  `committed_len`, deliberately NOT the document bytes (config.toml can hold
  `literal:` secrets; the audit contract forbids logging values). The lock is
  never held across interactive prompts (callers confirm first); consumers:
  `config set`/`unset`, `init`, and the login config surface. A NEW file goes
  through `write_config_new(path, bytes)` instead: a fsynced temp file in the
  parent published with a no-clobber link (`persist_noclobber`) plus a
  parent-dir fsync, never replacing an existing file
  (`ConfigCreateError::AlreadyExists`; the other variants name the failed
  stage: `NoParent`, `Tempfile`, `Write`, `Fsync`, `Publish`); its consumer is
  the `init` scaffold
- `src/config_path.rs` -- schema-driven dotted-path validator:
  `validate_config_path(dotted) -> Result<PathShape{Scalar,Table}, PathError>`
  walks the OnceLock'd `schema_for!(Config)` object graph segment by segment
  (named properties unioned across `oneOf`/`anyOf` arms, `$ref` deref, map
  nodes accept arbitrary keys via `additionalProperties`), so an unknown
  segment errors NAMING the segment plus its sorted valid siblings BEFORE any
  `toml_edit` mutation. Array/indexed targets are rejected (`ArrayTarget` --
  Vec fields are hand-edit-only), as are quoted segments containing literal
  dots. The schema IS the key registry: a struct rename auto-updates it, no
  drift surface
- `src/config_effective.rs` -- PURE effective-view derivation
  `derive_effective_view(&Config, refreshed, shipped: Option<&PriceTable>) ->
  EffectiveView{models, classes, capabilities, aliases, providers, pools,
  tuning, price_tables}` -- no `build_resolved_models`, no secret resolution, no file
  read, no network. `ModelCell` carries each `[models.X]` entry's facts: its
  configured context window, its output fill (`fill_ceiling` ->
  `FillCeiling { tokens, source: FillSource }`, `lowered_by` applying a
  learned ceiling; a pool reads its first resolvable member's egress, so a
  mixed Invoke / Converse `bedrock` pool follows member order) and its per-field prices with their sources, keyed by
  `PriceDimension` (input / output / cache read / `CacheWrite(seconds)`, whose
  `config_key` names the pricing key; `price_fields` lists the cache-write
  lifetimes in duration order, 5m and 1h always present), via
  `prices::effective_pricing`; `PriceTableDates` dates the two tables the
  view was derived against; `ClassPolicyCell` tags each
  failure class `ClassPolicySource::{Config, BakedDefault}` via
  `resolved_class` (`Config` when `configured_cap` finds a count, an
  inherited `network-error` one for `timeout` included); `AliasChain` flattens each `[aliases]` entry into its
  ORDERED fallback chain via `AliasValue::nicknames` (Single -> one element,
  Chain verbatim -- the order IS the sequence dispatch walks) and
  `providers` lists the `[providers.X]` rows (`ProviderCell`: kind,
  `format`, endpoint origin, `cloud`, credential scheme via
  `CredentialRef::scheme_label`, `auth`) and `pools` lists the `[pools.X]`
  blocks walked from config (`PoolCell`: seat selection, and every configured
  member in order as a `PoolMemberCell` with its account and OAuth login label
  named by the `AccountIdentities` rule and its `display_name`, a member whose provider failed to
  build included), so a read surface counts
  aliases/providers off the same view it renders; `tuning` holds one
  `TuningRow` (`TuningTargetKind`) per provider plus one per model
  first-content override (per seat for a pooled model), via
  `config::resolve_tuning`. Consumed by `config show
  --effective` (cli) and the `/status/config` panel. Also home to
  `endpoint_origin`, the crate's ONE `base_url` -> origin
  (`scheme://host:port`) reduction, and `normalized_origin`, the shared
  endpoint-comparison form built on it and the credential boundary for that field
  (userinfo/path/query/fragment dropped, unparseable or ambiguous-`@` input
  fail-safe to `None`); a second consumer is `ProviderEntry::redact_secrets`
  via `redact_base_url`, so its `None` must never be softened into a
  raw-string fallback. A provider cell's endpoint origin reads the configured
  `base_url` only; a cloud entry reports its `cloud` cell instead
- `src/config_effective_tests.rs` -- `#[path]` sidecar unit coverage of the
  effective-view derivation, including the guard that scans the whole of
  `config_effective.rs` for a call into the router build path
- `src/schema_gen.rs` -- `render_schema_json() -> String`: the single source
  of the committed `routectl.schema.json` at the repo root, rendered from
  `schemars::schema_for!(Config)` as pretty JSON with a trailing newline
  (deterministic). Stamps two root markers: `x-routectl-config-version` (=
  `CURRENT_CONFIG_VERSION`, metadata only -- NOT a hard constraint on the
  `version` field; routectl itself refuses any other version at load) and
  `x-generated` (the `@generated by `cargo run --bin gen_schema`` warning). A
  golden test (`committed_schema_matches_render`, gated on the
  `bedrock`+`openai-responses`+`gemini` features) diffs the committed file
  byte-for-byte against this function's output so the two cannot silently
  diverge
- `src/class_policy.rs` -- `ConfigFailureClass`, the closed kebab-case set of
  ten operator-nameable failure classes (no `Unknown`), with
  `to_failure_class` / `from_failure_class` adapters to the canonical
  `FailureClass`, and `RetryPolicy::resolved_class(&FailureClass) ->
  (retry_cap, fallback)`: the baked class default with the retry cap replaced
  by a `[retry.classes]` count when one is set (fallback is never
  configurable); `configured_cap` picks that count, an unset `timeout`
  inheriting the `network-error` count
- `src/factory/mod.rs` -- provider-factory module root; declares the private
  `beta_floor_warnings`/`build`/`inert_provider`/`plan`/`validate`/
  `validate_state_keys`/`warnings` submodules (plus cfg(`openai-responses`)
  `installation_id` and `login_identity`, and cfg(`bedrock`) `validate_region`) and re-exports the
  crate-facing surface (`build_provider`, `build_provider_with_options`,
  `build_resolved_models`, `build_resolved_models_reported`,
  `pool_member_refusals`, `ResolvedModelBuild`, `BuildOptions`
  (`normalize_tools`, `mint_installation_id`, `persist_cookie_jar`; `config
  check` builds with minting and cookie-jar persistence off; with
  `openai-responses` and `test-utils`, `with_cookie_path_for_tests` points
  every openai-responses build at one jar path and
  `with_host_resolved_to_and_root_ca_for_tests` supplies a test dial address
  and trust root without changing the base URL), the
  `validate_*` family, `resolve_model_provider`,
  `resolved_codex_version` / `configured_codex_version`,
  `collect_config_validation`, `ConfigValidation`, `MAX_POOL_MEMBERS`,
  `validate_aws_regions`, `egress_ships_withheld_flag`, and the advisory
  `codex_identity_warnings`,
  `cloudcode_host_warnings`, `cloudcode_model_warnings`,
  `auth_reserved_header_warnings`)
- `src/factory/build.rs` -- secret resolution +
  `build_provider`/`build_resolved_models`: every path runs `plan_provider`
  first, then dispatches on `format` (one builder per format family). A
  base-URL entry resolves its `credential` through `resolve_token_source`
  (`oauth://` -> a refreshing `ManagedToken`, env / file -> a `StaticToken`);
  a `cloud` entry resolves its AWS credential (`aws://profile/<name>`,
  `aws://chain`, or a bearer key) via `bedrock::auth::resolve` and derives its
  endpoint from `cloud.region` (Bedrock runtime for the `bedrock-*` formats,
  the managed surface via `mantle_anthropic_base` / `mantle_openai_base` with
  a `MantleAuth` for the others). The `gemini-cloud-code` builder wires an
  `OAuthStoreProjectCache` and forwards `cloud_project_id`. Provider-or-pool
  resolution: a `[models.X] provider` naming a `[pools]` block compiles
  through `compile_pool` into one seat per member (credential probed first, so
  a logged-out member is an unusable placeholder seat; a member the plan
  refuses refuses the build, naming pool, member and rule), computed once per
  pool and shared by Arc; `build_resolved_models_reported` returns the
  sanitized `PoolReport` set and one `ModelLoadFailure` per model left out
  (`load_failures`; the cause is set where the build fails,
  `no_account_id_failure` choosing it for a login without an account id), and
  `pool_member_refusals` runs the member
  walk alone for `config check`. A bare `oauth://<vendor>` resolves to that
  account's default seat only. Installs the resolved codex identity and the
  client-identity verdict from the plan
- `src/factory/login_identity.rs` -- resolves the managed Responses token and session together and applies account reference precedence
- `src/factory/inert_provider.rs` -- the provider a pool-backed model
  projects when none of its seats built (every member a placeholder); never
  dialed, every method refuses a local `credential_unusable`
- `src/factory/plan.rs` -- `plan_provider(name, entry) -> ProviderPlan`
  (parsed `CredentialRef`, `Destination::{BaseUrl, Aws}`, `EgressKind`,
  `client_identity`): the one decision about an entry taken before any
  credential read (credential parse, a known login provider in each `oauth://`
  reference, carrier, descriptor route, sigv4
  pairing, forwarded pin, Cloud Code login, managed-login containment, entry
  shape, `user_agent` header-value syntax), run by every build path and, via
  `plan_coherent_entry`, by config validation
- `src/factory/validate_region.rs` -- (cfg `bedrock`) `validate_aws_regions`:
  config-load rejection of a non-canonical `cloud.region`
- `src/factory/validate_state_keys.rs` -- `validate_state_key_names`:
  config-load check of `[models]` and `[providers]` names that key runtime state
- `src/factory/validate.rs` -- the config-row `validate_*` family + validation
  collection. `collect_config_validation(&Config) -> ConfigValidation` is the
  single ordered invocation of the suite (bare-message contract), routed
  through by `config check`, `test`, `prompt-size`, and the `serve` pre-parse
  gate; `errors` holds one entry per finding (a multi-finding validator's
  joined message is split per line), and per provider it reports every
  `shape_refusals` message plus the plan's refusal, and per
  `[server.auth].tokens` entry an unknown login provider. Also public `resolve_model_provider` ->
  `Option<ModelProviderTarget{Pool, Provider}>` (the shared `[pools]` /
  `[providers]` namespace lookup); `validate_class_policy` (rejects a
  `[retry.classes] feature-unsupported` count);
  `validate_managed_anthropic_credential` (the descriptor's anthropic vendor
  containment); `validate_codex_version` (syntax, and one agreed value across
  entries) with `resolved_codex_version` / `configured_codex_version`;
  `validate_user_agent_syntax` (an entry `user_agent` the HTTP client cannot
  install, via `routectl_providers::is_valid_user_agent`; units in
  `validate_user_agent_tests.rs`);
  `validate_alias_chain_targets` (unknown targets, cycles, and nesting over
  `alias_walk::ALIAS_DEPTH_BOUND`, the bound dispatch uses; depth units in
  `validate_alias_depth_tests.rs`);
  cfg(`bedrock`) `validate_bedrock_invoke_model_family` (a non-Anthropic
  `upstream` on a `bedrock-invoke` provider); `validate_pools` (one collecting
  pass: unknown member, a member repeated inside one pool, members differing
  on any `PoolKey` field, double claim, non-OAuth member, name collisions,
  empty, over `MAX_POOL_MEMBERS`);
  plus the private capability-essential, float-field, cloud Responses
  `store` and account-id checks; the `[mitm]` validator stays on the router
  build path
- `src/factory/warnings.rs` -- non-fatal config warnings:
  `warn_context_management_needs_preserve` (build-time WARN);
  `codex_identity_warnings` (a codex-host openai-responses entry whose
  `header_extras` overrides `version` / `user-agent` away from the derived
  identity); `cloudcode_host_warnings` (a `gemini-cloud-code` entry pinned to
  the production host, exact parsed-host match); `cloudcode_model_warnings`
  (a `gemini-cloud-code` model `upstream` with a deprecated alias);
  `auth_reserved_header_warnings` (an auth-reserved key in `[models.X]
  header_extras`); `payload_extras_warnings` (a `parallel_tool_calls` in a
  provider's or model's `payload_extras` that is not a boolean). Units in the `#[path]`-included `warnings_tests.rs`
- `src/factory/beta_floor_warnings.rs` -- `beta_floor_override_warnings`,
  the `config check` advisory for an `unsupported` `beta:<flag>` override on
  an anthropic-api provider naming a flag the egress re-adds after the
  override filter. `EgressLane` models each `build_headers` site from static
  config (forwarded leg, own-OAuth credential lane, the client-identity
  verdict, `cloak_mode`, `context_management`): the OAuth gate and
  body-dependent effort union on the own-OAuth lane, the Claude Code floor on
  the client-identity lane (unless `cloak_mode = "never"`), the body-dependent
  structured-outputs union off the forwarded leg, the provider pin, and the
  model pin of every model a cell reaches (a provider cell walks every model
  dispatching to the provider directly or through a pool, skipping one whose
  own model cell decides the flag); then the removals (the context-management
  beta is never reported under `context_management = true`; the redaction
  beta's reason names the `thinking.display` exception). The enumerated site
  list with conditions and line refs is the module doc of the
  `#[path]`-included `warnings_beta_floor_tests.rs`, one table row per site.
  Also `egress_ships_withheld_flag`: whether a provider's egress can still ship
  a flag the router withheld
- `src/factory/installation_id.rs` -- (cfg `openai-responses`) read-or-create
  the persistent per-installation UUIDv4 at `<config-dir>/installation_id`
  (`None`, header omitted, when no config folder resolves);
  `resolve_installation_id` adopts an existing valid file
  (lowercase-normalized), re-mints an empty/corrupt one, and mints an absent
  one via `routectl_auth::atomic_write::write_0600_atomic` (owner-only 0600),
  and when `BuildOptions::mint_installation_id` is off only adopts a valid
  file, writing nothing and returning `None` silently on any read failure;
  on the minting path any read/write failure yields `None` + a structured WARN naming the error
  class (never the UUID), so the egress simply omits the
  `x-codex-installation-id` header and the next construction retries; the
  openai-responses builder resolves it only when the plan's
  `client_identity` verdict is set and stamps it on
  `OpenAiResponsesConfig::installation_id`
- `src/glob.rs` -- `[aliases]` table suffix-glob parser + longest-prefix
  lookup index (`AliasPattern`, `PrefixIndex`)
- `src/bin/gen_schema.rs` -- `cargo run --bin gen_schema` (re)writes the
  committed `routectl.schema.json` at the repo root from
  `schema_gen::render_schema_json`; re-run and commit the result whenever the
  config surface changes (the `schema_gen` golden test enforces this)
- `../../routectl.schema.json` -- GENERATED (repo-root artifact, `@generated`,
  do not edit by hand): the JSON Schema for the `config.toml` surface, for
  editor autocomplete / validation. Regenerate via `cargo run --bin
  gen_schema`; pinned by the `schema_gen` golden test
- `src/prices/mod.rs` -- `PriceTable` (`generated_at`, `skipped_row_count`,
  `to_canonical_json`), `PriceTableError`; the usage-cost price table module,
  format and rules in its `//!` doc; row selection for a target: a `cloud`
  entry selects its cloud's table provider before any origin match, else
  origin match, else the first-party fallback, then the exact upstream id
- `src/prices/format.rs` -- canonical on-disk serde shapes, `TableDate`, the
  normalized provider API base; a row prices 300 s / 3600 s writes in the legacy
  `cache_write_5m` / `cache_write_1h` keys and every other lifetime in a
  `cache_write` object keyed by decimal seconds
- `src/prices/validate.rs` -- `parse_and_validate` and the bounds every table
  passes; duplicate provider and (provider, model) ids are refused before the
  unusable-id skip, as is a `cache_write` object over its entry cap or pricing
  300 / 3600 s differently from the legacy key
- `src/prices/book.rs` -- `PriceBook`: the refreshed `prices.json`, re-read
  when its mtime or length changes, last good table kept on a refused copy
  with one WARN naming its date; an accepted copy that skipped rows logs one
  INFO with the count. Tests in `book_tests.rs`
- `src/prices/bounded.rs` -- the row and provider counts enforced while a
  table is deserialized, and the bounded canonical-format seeds
- `src/prices/models_dev.rs` -- `from_models_dev`: models.dev `api.json` to the
  canonical table
- `src/prices/select.rs` -- provider selection for a config target: origin
  match ranked by common path prefix, then shared segments; a remaining tie
  is unknown (which provider lists the upstream never breaks it);
  `select_cloud_provider` (AWS -> `AWS_TABLE_PROVIDER`, `amazon-bedrock`, for
  every format); the first-party fallback by kind, plus `FIRST_PARTY_HOSTS`
  (openai-compat on exactly `https://api.openai.com` -> `openai`)
- `src/prices/shipped.rs` -- `shipped_table()`: the release table embedded with
  `include_str!`, parsed once; `shipped_model_id()`: the table's own copy of an
  exactly listed model id, found without a parse. Tests in `shipped_tests.rs`
- `src/prices_shipped.json` -- the shipped price table, output of
  `routectl prices refresh` at release time (docs/DEVELOPMENT.md
  "Releasing"); its models.dev MIT notice is `src/prices_shipped.NOTICE`
- `src/prices/effective.rs` -- `effective_pricing`: per-field price precedence
  (`[models.X.pricing]`, refreshed, shipped, derived
  Anthropic-family 1h write, derived only for a row from the `anthropic`
  table provider or an Anthropic upstream's `amazon-bedrock` row) with a
  `PriceSource` per field; `PriceSubject::persisted_kind` keeps a usage row
  off the current entry's table row once the entry's kind differs; `PriceSources`
  holds the write sources as a lifetime-seconds map. Tests in
  `effective_tests.rs`
- `src/prices/prices_test_support.rs` -- shared table builders for the price-table
  tests
- `src/token_estimate.rs` -- the whole-request token estimates, bytes / 4
  (`BYTES_PER_TOKEN_ESTIMATE`): `estimate_total_tokens` (persisted floor),
  `estimate_meter_tokens` (client display wrapper over the same bytes), and
  `estimate_request` -> `RequestEstimate { total, meter }`, both from one
  serialization. Goldens in `token_estimate_tests.rs`
- `src/fingerprint.rs` -- `fnv1a_hash`, the unsalted FNV-1a 64-bit hash behind
  the prefix-epoch fingerprint; never for log correlation (`src/log_hash.rs`)
- `src/calibration/mod.rs` -- learned per-lane correction of the router's token
  estimate; re-exports `Factor` + `CalibrationStore` / `LaneKey` / `cohort_of`
  and the warm-rebuild seam (`CalibrationLedgerReader` /
  `CalibrationLedgerRow` / `CalibrationRebuildSummary` / `rebuild_into`) -- the
  reduction and the lane ring stay module-private
- `src/calibration/store.rs` -- `Mutex<HashMap<LaneKey, LaneSamples>>` evidence
  map (NOT an LRU: a lane is `(provider_kind, wire upstream)`, so every
  nickname, pool seat and entry of one kind sending one upstream shares a
  lane and a renamed nickname keeps its evidence; the keyspace is bounded by
  the upstreams ever served, unlike the client-driven session keyspace
  `seat_pool::StickyPins` guards; a forwarded-credential dispatch reads its lane
  but never writes one). `record` converts one
  estimate/actual pair to an integer permille ratio and pushes it onto the
  lane's bounded ring (`SAMPLES_PER_LANE`), dropping a pair with a zero on
  either side and REPORTING whether it stored (the warm rebuild tallies its
  drops from that bool, so both paths share ONE admission rule);
  `factor_for` clones the lane's samples under the lock and reduces OUTSIDE
  the critical section (the lookup is on the dispatch path, so reducing under
  the one store-wide mutex would serialize unrelated lanes);
  `calibrated_lane_count` runs the same reduction
  over every lane for boot observability; `cohort_of` is the one session-key
  to opaque-cohort derivation both the live write and the rebuild call;
  `export_entries` backs the boot warm-rebuild path (`calibration_lanes()`)
  and tests; the hot-reload carry-over (`Router::carry_over_calibration_from`)
  SHARES the store `Arc` instead and prunes retired lanes through
  `retain_lanes` against the new resolved-model table -- see the store doc
  for the one bounded, self-healing leak sharing accepts
- `src/calibration/factor.rs` -- the reduction and the correction arithmetic.
  `Factor::apply(raw) = raw * permille / 1000` in `u64`, no float (the window
  gate's own no-float-in-a-routing-decision constraint); the ratio is
  `actual / estimate`, so above `IDENTITY_PERMILLE` GROWS the corrected
  estimate. `reduce` is cohort-balanced (median per cohort, then median of
  cohort medians, `MIN_COHORTS`) over samples inside `MAX_SAMPLE_AGE` past
  `MIN_SAMPLES`, and REFUSES (returns `None`, not a clamp) a reduced ratio
  outside `MIN_SANE_PERMILLE..=MAX_SANE_PERMILLE`. Every refusal cause
  collapses to `None`, which is the uncorrected estimate
- `src/calibration/rebuild.rs` -- boot warm rebuild of the lane store from the
  persisted evidence, so a restart does not un-learn a lane. Owns the
  `CalibrationLedgerReader` DI seam (the usage crate is a leaf this crate does
  not depend on, so the concrete reader lives in routectl-cli) plus
  `CalibrationLedgerRow` and `CalibrationRebuildSummary`. `rebuild_into`
  reads the `[now - MAX_SAMPLE_AGE, now]` window, replays OLDEST-FIRST through
  `CalibrationStore::record` (no second validation / reduction / bounds path),
  drops a row whose `(provider_kind, upstream)` no resolved own-credential
  target serves (tallied as `rejected_unknown_lane`; the recording nickname
  plays no part), and judges freshness against the passed-in clock.
  `CalibrationLedgerRow.upstream` is the wire id the request was sent with.
  Reached through `Router::rebuild_calibration_from_ledger`, which supplies
  the lane predicate (`Router::knows_lane`, shared with the reload
  carry-over) and keeps the store encapsulated. `CalibrationRebuildSummary` is
  `#[non_exhaustive]` with a `new` constructor, so a further tally field is not
  a breaking change
- `src/quota/mod.rs` -- provider-agnostic normalized subscription-quota
  vocabulary, `pub(crate)`; the crate root re-exports only the account-reading
  read surface (`view` types, reading token enums, `UsageVendor` /
  `BodyError`) and the `ReadingRecorder` contract. No facade re-export here:
  consumers name the submodule
- `src/quota/window.rs` -- the per-window value. `QuotaWindow` is an algebraic
  `Unknown | Known { utilization, reset_at }`, so unknown is UNREPRESENTABLE as
  a number and a reported `0.0` stays structurally distinct from no reading.
  BOTH `Known` fields are constrained by type rather than convention: the reset
  is a `ValidatedReset`, mintable only by `accept_reset`, so a reducer cannot
  assemble a trusted window around an unchecked instant. The RPM gate's
  `rpm_available.unwrap_or(f64::INFINITY)` convention is deliberately NOT
  mirrored here. `Utilization` is a private-field newtype
  whose `new` refuses non-finite and negative input and SATURATES above `1.0`
  to `1.0` (never to `0.0`, which would invent headroom). `WindowRole`
  (`Fast`/`Slow`) and `Billing` (`Unknown`/`Included`/`Overage`, a tri-state
  because the shipped `is_overage()` conflates missing with known-benign).
  Derives `Debug, Clone, PartialEq` only -- no `Default`, no serde, no
  ordering, no `Display`
- `src/quota/freshness.rs` -- value-level time correctness, stateless.
  `accept_reset` and `is_fresh` are pure; `ObservationStamp::now` samples both
  clocks and is the only production constructor (fields private, since the two
  readings are meaningful only as a matched pair -- a forged stamp satisfies
  each freshness comparison independently while representing no real instant).
  The stamp pairs both clocks at the instant the response metadata is read.
  `accept_reset` returns a `ValidatedReset` whose private field makes the
  plausibility bound the only route to a trusted reset, admitting one only
  strictly after the observation and no later than observation + window
  duration + tolerance
  (`ResetRejection::Expired`/`Implausible`/`Overflow`, which rejects an
  epoch-millis-as-seconds value at the door); `is_fresh` requires BOTH a
  monotonic age ceiling and the window's own wall-clock reset, answering
  not-fresh on any arithmetic it cannot perform. Also `age` (larger of the two
  clock ages, `None` when unorderable) and `has_passed`
- `src/quota/curation.rs` -- the closed curated header-window table: ONE
  `const` slice of `CuratedWindow`, each row carrying provider kind, the
  upstream's own window id, role and expected DURATION (what bounds the
  reported reset and the length the meter keys it by, curated beside the role
  so the two cannot drift). Anthropic `5h` = Fast, `7d` = Slow; Codex has NO
  row (its windows reach the account meter keyed by reported length via
  `codex_headers`). `rows_for` / `row_for` answer nothing for an uncurated
  provider kind. Self-tests hold the whole-table invariants (no duplicate role
  or source window per provider, no zero duration, `RESET_TOLERANCE` narrower
  than every window it guards)
- `src/quota/reading.rs` -- the account meter's reading model. `WindowKey`
  (reported length + optional canonical `Scope`, `[a-z0-9_]`, bounded) classed
  `LengthClass::Short` up to 24 h and `Long` up to 31 d by length alone;
  `WindowReading` validates used (saturating), `Started` against used and reset,
  and the reset through `accept_reset` against the window's own length;
  `WindowSet` refuses empty, duplicate-key and over-count sets;
  `AccountObservation` is source-tagged and stamped, `Partial | Complete |
  NoWindows`. Every refusal is a `RejectionReason`
- `src/quota/reduce.rs` -- the Anthropic response-header reducer
  (`reduce_anthropic`) onto the two-role `QuotaSnapshot` (`observed` + per-role
  windows + billing), reading the curated row for each role and routing every
  reset through `accept_reset`; returns a `Reduction` (the snapshot plus every
  REPORTED window refused). Also owns the closed `RejectionReason` set every
  quota reducer and the meter count by, and `PERCENT_SCALE`
- `src/quota/codex_headers.rs` -- reducer from the Codex `x-codex-*`
  response-header family onto one partial response `AccountObservation`:
  every slot (`primary`, `secondary`, each extra limit's family scoped
  `codex_<limit>`) keyed by its reported `window-minutes`, started from
  `reset-after-seconds`; a slot with no length is refused `UnknownLength`
- `src/quota/usage_body.rs` -- pure reducers from the Anthropic and Codex
  usage-endpoint bodies onto one `Complete` or `NoWindows` poll
  `AccountObservation`, or a typed `BodyError`. Anthropic windows come only
  from `five_hour`, `seven_day` and `seven_day_<scope>`; Codex from
  `rate_limit.primary_window` / `secondary_window`. Duplicate JSON keys at any
  depth, missing or mistyped members and a percent outside 0-100 are errors,
  never `NoWindows`; a `seven_day_<x>` object with neither window member is
  skipped. `UsageVendor::reduce_explained` -> `Explained` (the observation
  plus each skipped member) or a `BodyRefusal`, for the poll's log lines
- `src/quota/body_refusal.rs` -- what a usage body may say about itself in a
  log line, never a value: `Refusal` / `InMember` (the member path a reducer
  refusal was reading), `BodyRefusal` (the `quota_observation_rejected`
  `body_*` fields), `SkippedMember` (the `usage_body_member_skipped` line),
  `MemberList` and the `sanitize_member_name` rule with its
  `MAX_LOGGED_NAME_CHARS` / `MAX_LOGGED_MEMBERS` bounds
- `src/quota/key.rs` -- `SeatKey`, the store key, and the ONE derivation both
  sides share. Keyed on `seat_pool::seat_identity`'s OAuth `provider#label`
  ACCOUNT identity, NEVER on `seat_state_key`'s model-scoped
  `{nickname}#{label}`: quota is reported once per credential, so a model-scoped
  key would shard one account's single reading across one entry per nickname.
  Private field, no other constructor -- `seat_key_for_secret_ref` (the READ
  side) re-derives through `seat_identity`; `seat_key_for_served_identity` (the
  WRITE side) wraps the identity a dispatch already derived through it, since a
  `DispatchTarget` carries the derived identity and not the `SecretRef` behind
  it. So the type prevents the REVERSE mistake absolutely (a model-scoped
  `state_key` cannot be used as a `SeatKey`), while the two sides agreeing rests
  on the callers passing `served_seat` -- which both production sites do, and
  which the live smoke is what finally closes. That distinction matters because a
  mismatch fails SILENTLY GREEN: every write lands, every read misses, and a
  hand-built-key unit test passes either way
- `src/seat_pool.rs` `keyless_quota_order` -- the walk order for a KEYLESS
  request on a sticky-configured pool, led by the seat the pace rule places a
  new conversation on: the same eligibility, `placement::best_bucket` bucket,
  headroom pick and rotation as a keyed birth, so the two cannot disagree. The
  chosen seat leads; every other seat follows in the fixed order, preserving
  the fall-through walk. `None` for a single seat, a dormant pool (no
  standings), no dispatchable seat, or no eligible seat freshly read, and the
  caller then keeps the fill-first walk. A keyless request mints NO pin either
  way -- there is no key to pin under
- `src/quota/store.rs` -- `QuotaStore`: one `AccountMeter` per admitted seat
  behind one mutex (the merge rule lives in `meter.rs`), bounded by
  `admit_seats` (which also prunes) and shared across hot reload by `Arc`.
  Writes: `observe` (Anthropic header snapshot), `observe_account` /
  `observe_account_uncounted` (a validated observation), `forget`;
  `install_recorder` / `record_accepted` (the reading history); reads:
  `readings` (the `view`, plus the confirmed-correction count), `account`,
  `report_for`; per-reason `record_rejection` / `RejectionTotals`,
  `record_body_refusal` (a refused usage body's `body_*` WARN fields),
  `record_skipped_members` (the bounded `usage_body_member_skipped` INFO,
  `MAX_LOGGED_SKIPPED_NAMES`), `ObserveRefusal` and
  `refused_by_admission_total`; a refused observation
  stores only its advanced correction streaks; see its module doc
- `src/quota/recorder.rs` -- `ReadingRecorder`: the crate-boundary contract
  for the reading history. `QuotaStore` reports every accepted reading, of
  either source, to the one installed implementation with no lock held
- `src/quota/feed.rs` -- the post-response feed, wired on BOTH completion paths.
  `feed_response` reads `ChatResponse::upstream_meta` at the terminal
  non-streaming success arm; `FirstChunkFeed` is armed with the served seat's key
  at the stream hand-back and lifts `ChatChunk::upstream_meta` off the FIRST
  chunk carrying a quota family (an opening-usage-only carrier is passed over
  WITHOUT disarming, so a later quota family is still taken), inside
  `wrap_with_breaker_accounting` -- before the caller renders it, never per
  chunk, and never at end-of-stream where the reading is already gone. Wiring
  only the non-streaming path would leave a streaming client's every seat reading
  as no-evidence with no error and no warning. Feeds the seat that ACTUALLY
  served; `served_seat`'s absent cases (pre-dispatch failure, non-OAuth ref,
  forwarded credential) are all correct skips. The Anthropic family goes
  through `reduce_anthropic` -> `QuotaStore::observe`; the Codex family
  through `reduce_codex_headers` -> `QuotaStore::observe_account`
- `src/quota/meter.rs` -- one account's meter: a window per reported
  `WindowKey` with its own stamp and source, last accepted reading, report
  state (`NoReading | Windows | NoWindows`) and billing. `merged` is
  newest-wins per key on the monotonic clock; a partial never erases; a
  complete report drops older omitted windows and sets a floor late windows
  cannot cross; a same-reset reading lower by at most `CONTRADICTION_SLACK`
  is kept at the higher value. A running reading whose reset is earlier than
  the stored (or kept) window's by more than `RESET_TOLERANCE` is also lower.
  A lower reading against a window still in
  effect is refused `Contradictory` until `CORRECTION_CONFIRMATIONS`
  consecutive agreeing lower readings for the key (a per-key streak) confirm
  it, then taken as reported. A running window a complete report drops is
  kept aside (`kept.rs`) as that key's contradiction baseline.
  `merged_header` adapts a header snapshot onto a partial of the curated keys
- `src/quota/kept.rs` -- `KeptWindows`: the running windows a complete
  report dropped while in effect. Each binds the placement-safe view and is
  the contradiction baseline for its key until a reading for it is accepted
  or it leaves effect; a window other than the account-wide five-hour one
  also leaves after `OMISSION_CONFIRMATIONS` consecutive omitting reports
- `src/quota/view.rs` -- the placement-safe read view of the meter and
  `STALE_AFTER` (7 min). A window is stale past `STALE_AFTER` on either clock,
  past a running window's reset, or on an unorderable stamp; a stale window
  gives no `remaining`. Plain owned, non-`Serialize` values
  (`AccountReadings` with `corrections_confirmed`, `AccountReading` with
  `billing` / `billing_fresh`, `AccountWindow` with `kept`, `ReadingWindow`,
  `LastReading` with `fresh`, `AcceptedReading`) behind
  `Router::account_readings`, `Router::observe_polled_usage` and the pace
  placement rule, which reads every account through it
- `src/quota/placement.rs` -- the pace rule, the one placement rule: which
  seat a NEW conversation is born on. `standing` gives each seat a `Standing`
  (`Tier` `Roomy` / `LowRoom` / `Unread`, a score, a `Reason`) from its
  account's placement-safe reading for the conversation's upstream model; the
  score is the slowest pace over the relevant windows (room left over the
  fraction of the window still to run), so a nearly exhausted weekly window is
  never hidden by a fresh five-hour one. `best_bucket` / `ordered_buckets` keep
  the candidates sharing the best tier and two-decimal score, leaving the tie
  to the caller's headroom pick and anti-herd rotation; an unread seat ranks
  below every read one but still places, so the rule never refuses a request.
  `move_trigger` says when a pinned conversation leaves its home: an unusable
  credential always, a park or open breaker only while at least `MOVE_FLOOR`
  (5 min) of the outage is known to remain
- `src/quota/model_scope.rs` -- the closed scope -> model family table
  (`opus` -> `claude-opus-`, `sonnet` -> `claude-sonnet-`): `binds` says
  whether a scoped usage window limits a conversation on an upstream model id;
  any other scope never binds and is logged once per tag
  (`placement_scope_ignored`) through a bounded process-global set
- `src/quota/view_test_support.rs` -- test-only reads of an account's windows
  through the placement-safe view (held vs fresh five-hour and weekly used)
- `src/resolved.rs` -- `ResolvedModel` carrying provider, upstream, reasoning
  defaults, header/payload extras per `[models.X]`; optional `seats` slice
  (one `SeatTarget` per usable pool member, shared by Arc across every model
  naming that pool, `None` when `provider` names a plain `[providers]` entry);
  `context_window_tokens()` -- THE shared read of the configured
  `[models.X] context_window` (`Some(0)` degrades to `None`), consumed by both
  the proactive window gate and `/v1/models` discovery
- `src/router/mod.rs` -- the `Router` type family + construction/lifecycle
  plus submodule wiring; the dispatch retry state machine itself lives in
  `dispatch.rs`. Holds the `Router` struct (providers map, per-`[models.X]`
  runtime gates, the router-level `credential_accounts` park map (one record
  per credential account, shared whole by `carry_over_runtime_state_from`, so
  a park or unusable mark outlives any one model slot), the build's
  `pool_reports` (read by `pool_reports()`; `log_unusable_seats` logs one
  `seat_unusable` per placeholder once a boot router is final) and
  `load_failures` (the configured models it left out, read by
  `load_failures()`; `load_failure_may_end_with` says whether a reload of
  the stored logins may let one load), resolved-model map, learned-capability
  + override registries) and the `RouterOptions` / `DispatchMeta` / `Dispatched`
  / `DispatchedStream` / `RouterMetrics` / `DispatchTarget` types with their
  non-dispatch impls (the metric counters,
  `DispatchMeta::for_alias`/`mark_target`; `DispatchMeta` carries the additive
  capability ride-alongs `learned_capabilities` / `capability_observations` /
  `cleared_capabilities` plus the `replay_degradations` reasoning-replay
  degradation records (one per strip-repair) read by the degradation WARN, `prefix_epoch_event` --
  the prefix-rewrite detector's per-request classification (0 stable / 1
  rewritten / 2 reseeded, `None` for a first-seen session or a request with no
  session key) -- and `served_seat` --
  the credential identity of the target that ACTUALLY served (on an
  all-failed walk, the last target evaluated, even one refused before
  egress), copied by `mark_target` from `DispatchTarget.seat` and left `None`
  on the forwarded-credential path -- and the per-marker auto-cache decisions
  `cache_front_decision` / `cache_terminal_decision` beside the legacy
  aggregate `cache_strategy`, which now carries the TERMINAL marker's
  token; and `placement`, the first pace-rule `PlacementRecord` a marked
  target carried, kept when a later target serves). Construction + hot-reload lifecycle: `new`,
  `install_resolved_models`, the `carry_over_runtime_state_from` /
  `carry_over_sticky_from` /
  `carry_over_prefix_epochs_from` /
  `carry_over_calibration_from` / `carry_over_quota_from` /
  `carry_over_pool_state_from` (the sticky-pin membership reconcile: re-picks
  a retired member's pins once onto a survivor) /
  `carry_over_learned_from` (ATTACHES the replacement Router to the outgoing
  registry `Arc` rather than copying entries -- one store spans generations, so a
  request still in flight on the pre-swap Router writes where the published
  Router reads; also rebuilds the learned-replay facade on that same Arc
  carrying its in-flight admissions, and adopts the shared generation; then
  runs `apply_capability_tuning`, the owner sweep
  (`capability_owner_sweep.rs`) and the override-change expiry on every
  reload; `rc_invalidations_total` is still snapshotted, always 0),
  `learning_admission` / `learning_admission_at` / `probe_admission_at` (mint
  the `LearningAdmission` work carries to settlement, from the per-Router
  `learning_lifetime` set by `stamp_learning_lifetime_for_publication`, which
  closes the registry's lifetime when this Router has learning disabled),
  `registry_generation` / `set_pending_registry_generation` (the generation
  submitted with every registry operation, a persistence stamp that refuses
  nothing by age; the setter is a retained boundary-protocol primitive with no
  daemon caller), the barrier entry points
  `observe_learned_capability` / `observe_verified_capability` /
  `beta_reading_with_generation` (THE one guarded act-side read for both beta
  flags and request feature keys: acting negative with its phase / probe
  admitted / verified positive / none, plus the effective generation, under one
  guard) / `clear_learned_capability` (`Stale` means this
  Router's learning is disabled or its lifetime closed, never an older
  generation);
  `acting_negative_with_generation` and `is_verified_working_or_false` are
  test-only (`cfg(test)`),
  per-event `persistence_generation` on `CapabilityLearnEvent` /
  `CapabilityObserveEvent` / `CapabilityClearedEvent` (taken from the producing
  operation's own `Applied`, since one request may span a boundary and its
  earlier and later events then belong to different generations), which the
  usage-capture drain passes per event to
  `try_send_capability_event_in_generation` -- there is no generation-free
  wrapper, since an unstamped event would be dropped as pre-boundary. The drain
  itself refuses any ride-along EVENT stamped generation 0: loud via
  `debug_assert`, fail-closed in release, because per-event silent discards are
  the loss the barrier exists to prevent),
  `apply_capability_tuning` (called by `carry_over_learned_from`) and
  `commit_carried_state` (called at publication; retunes the runtime-state slots
  `carry_over_runtime_state_from` recorded as carried, resets each account
  the outgoing router held as a placeholder and this one builds a target on
  (a pool seat or a direct model), fenced on the mark carried at carry-over,
  and marks the placeholder accounts on the shared account map),
  `learned_registry` and
  `provider_kind_for_state_key` (THE single owner of
  state_key -> provider-kind resolution, shared by restatement and the operator
  purge surface so the two cannot compute different registry keys; resolves
  through `override_identity_for` and yields an empty, inert kind for an
  unresolvable key rather than guessing) + the
  `catalog_version` / `overlay_revision` getters (always the frozen
  `capability_rebuild` stamps) and
  `rebuild_learned_from_ledger` (the boot warm-rebuild seam: delegates to
  `capability_rebuild::rebuild_capabilities_into` over the PRIVATE learned
  registry so it stays encapsulated, moves the entries onto this process's
  clock (`settle_replayed_times`), then calls the private
  `seed_field_canaries_from_ledger`, which reads
  `LearnedCapabilityRegistry::field_seed_snapshot` for every resident
  `field:` entry the replay just produced, resolves each one's provider kind
  through `provider_kind_for_state_key` -- the same resolver a purge
  finalization uses -- and seeds `FieldCanaryRegistry::seed_from_rebuild`
  with the entry's real incarnation, observation count, and acting decision,
  so a cold boot restores confirmation history and due-canary state instead
  of starting every field verdict at a fresh cadence),
  `rebuild_calibration_from_ledger` (the same shape for the PRIVATE
  calibration store, supplying the lane predicate that drops a remapped or
  removed upstream), `register`, `live_samples` (a
  `LiveSampleSink`: the live calibration store, shared with hot-reload
  successors, without the Router; its `record_calibration_sample` is the live
  per-lane token-estimate evidence write, which requires BOTH a served
  provider kind and the served wire upstream (`DispatchMeta::served_upstream`)
  or forms no lane, and hashes the session key into an opaque reduction
  cohort; `Router::record_calibration_sample` is a test-only seam onto it),
  `calibration_lanes` (lane IDENTITIES only, never samples -- the observability
  read surface over the otherwise-private store), `knows_lane` (the ONE
  lane-admission predicate, shared by the boot rebuild and the reload carry:
  some resolved own-credential target of that provider kind sends that
  upstream; a forwarded-credential dispatch records no calibration sample,
  so there is no forwarded lane to warm or keep),
  `admit_quota_seats` (declares the config's OAuth account keys to the quota
  store at install time, which is what bounds that store's keyspace),
  `resolve_nickname`, `has_forwarded_provider`, `override_registry`. Also owns
  the header-compose constants
  (`AUTH_HEADERS`/`MANAGED_HEADERS`/`LIST_VALUED_HEADERS`, consumed by
  `overlays`) and `ALIAS_MAX_RECURSION_DEPTH` (public alias of
  `alias_walk::ALIAS_DEPTH_BOUND`), and
  declares the per-concern submodules: `dispatch`, `class_observe`, `chain`,
  `overlays`, `feature_filter`, `capability_learn`, `capability_observe`,
  `capability_cleared`, `cache_plan`, `prefix_rewrite`, `runtime_gate`,
  `sticky`, `count_tokens`, `status`, `replay_repair`, `field_repair`,
  `field_preflight`, `repair_budget`, `window_gate`, `outcome_rule`
- `src/router/dispatch_loop.rs` -- the one dispatch walk: `Router::run_walk`
  over a `SurfaceAdapter` (`pub(super)`, statically dispatched: `Output`,
  `SURFACE`, `admits`, `deadline`, `invoke`, `on_commit`, `exhausted`, plus
  the defaulted seam hooks `settle_probe_admissions`, `field_settlement_mode`,
  `install_wire`, `read_failed_wire`, `disposition` -> `ErrorDisposition`,
  `observe_failure`; implemented by `dispatch::CompleteAdapter`,
  `dispatch::StreamAdapter` and `count_tokens::CountAdapter`) owns
  chain resolution and probe admissions, per-target guards and request
  shaping, the gate, the attempt loop, auth recovery (`recover_auth`, whose
  wait has a deadline of its own as long as an attempt's; `AuthRetries`: one
  recovery for the current token and one for a token that was replaced before
  its rejection arrived; a 401
  typed `CredentialInvalid` on a static key, or on a stored login its source
  answers `NotRenewable`, gets no retry and falls through to the terminal
  park, unless that login was replaced mid-attempt; a renewal that fails with
  `Error::StoredLogin` takes the 401's place and the walk moves on), the skip
  tally
  (`tally_gate_skip`: a gate refusal on a target not yet attempted, and every
  placeholder seat, count one skip under
  its `EligibilityReason`), what each model's request limit did with the
  request (let through at its first admission, held in `finish_dispatch` when
  nothing was sent), the learner repair
  branch, classify, the one `outcome_rule::decide` call (its
  `Disposition` settles the breaker, then `after_breaker` and `record_on` the
  request's `walk_state::RequestWalk`), credential park, the per-target
  `RequestWalk::admits` check (an excluded target is passed over before it is
  marked or gated), fallback, the walk's `chain_error::ChainError` holder
  (it ranks the error an exhausted walk returns) and
  `DispatchMeta` advancement, and stamps the walk's `WalkCounts` on the request observation. The per-attempt deadline is `tokio::time::timeout` around
  `invoke`; expiry is the typed `DeadlineFired`, rendered by the adapter's
  `Deadline` as `Error::attempt_deadline` (status 0, the `timeout` class). `CommitCtx` carries what a
  committed attempt hands the adapter, `Exhaustion` what a walk that
  committed nothing hands it (`chosen`: the error `ChainError` returns),
  `was_sent` whether a call that failed counts in `DispatchMeta::attempt_count`,
  `FailureObservation` what a settled failure
  hands `observe_failure`. Boolean surface differences are
  `const fn` rows on `class_observe::DispatchSurface`
  (`unknown_provider_walks`, `health_error_walks`,
  `sleeps_between_attempts`, `records_success_on_commit`, `shapes_message`,
  `records_strip_refusals`,
  `gate_refusal_walks`, plus the `gate_blocked_message` text).
  `walk_request` runs the walk inside `token_scope::per_request`, so that each
  login's token and token call are counted per client request.
  `Router::finish_dispatch` is the single finish point every
  public entry point calls once after `run_walk` returns on any exit: it
  logs the walk summary, records repairs-per-request and emits the replay
  degradations, field
  repairs, wire rejections, field pre-flight decisions and refused
  `payload_extras` settings held on the meta (a
  stream's request itself ends later, in the cli's stream drive). Also owns the
  walk's shared shaping and retry helpers: `apply_context_reduction` (+
  `reduction_strategy_token`), the forwarded-credential guards
  (`missing_forwarded_bearer_error`, `forwarded_terminal_status`,
  `log_forwarded_auth_terminal`), `add_jitter`/`mul_duration`, and the
  walk-on WARN (`log_walk_on`, which names whether `walk_reaches_beyond`
  finds a later entry the surface admits and no held exclusion covers, and
  when none is left, the error the request returns and the last refusal met;
  `log_refused_walk_on` is its form for a refusal raised before dialing, and
  `end_on_refusal` picks the error of a walk such a refusal ends);
  `dispatch` and `count_tokens` import them from
  here, and the loop imports nothing from `dispatch`
- `src/router/dispatch.rs` -- the two message surfaces of the dispatch walk
  and the per-attempt helpers the walk calls back into. Public API:
  `complete`/`complete_with_options` + `stream`/`stream_with_options`;
  `complete` and `stream` delegate with default options, and each
  `_with_options` builds a `RepairBudget::per_request`, runs
  `dispatch_loop::run_walk` through its adapter, then calls
  `dispatch_loop::finish_dispatch`.
  `CompleteAdapter`: `request_timeout_ms` per attempt, then the
  internal (never serialized) served-provider stamp / requested-model relabel / evidence / quota
  commit. `StreamAdapter`: the first-content timeout
  (`stream_first_content_timed_out`) per attempt, `invoke` through
  `stream_commit::try_stream_with_first_content` with the
  `RouterOptions::attempt_opening` slot the adapter carries (first CONTENT, or a
  refused or cut end without any, is the fallback boundary, not stream-open),
  and a commit that relabels and wraps the stream in `stream_commit::wrap_with_breaker_accounting`. The walk
  itself (chain resolution via `chain::dispatch_chain_for_request`, the
  `transcript_defect::record_transcript_defect` pairing record, same-target
  retries bounded request-wide per `RetryPolicy` with
  `dispatch_loop::add_jitter`/`mul_duration` backoff, the park/debit decision
  from `outcome_rule::decide` applied through `apply_breaker_outcome`, the
  completion-only same-target retry where a small honored reset becomes the next sleep's floor and a
  larger one parks the provider via the breaker instead) lives in
  `dispatch_loop`. `policy_for` resolves the retry policy and `is_probe`
  answers availability-probe detection under it; each adapter's
  `deadline` reads the target's stamped `ResolvedTuning`. Failure-class
  routing in the walk threads
  `routectl_core::failure_class::classify` through every error arm (the
  native class is the routed class; nothing remaps it), then
  `outcome_rule::decide` returns the breaker
  outcome, same-target retry, request-scoped exclusions and chain hop in one
  `Disposition`. Class-decision
  observability: `emit_class_observability` emits one `emit_class_decision`
  event per arm (with `ClassDecisionObs` / `DispatchSurface` / `UpstreamFacts`
  / `upstream_facts`, safe structured dimensions only) plus a
  `routectl::feature_unsupported` INFO via `emit_feature_unsupported` on a
  lift, and bumps the `RouterMetrics` counters; the walk calls it through
  each adapter's default `observe_failure`. The
  dispatch-path context reducer (`dispatch_loop::apply_context_reduction`, the single helper
  the walk calls on both message surfaces: `apply_json_minify` +
  `reduction_strategy_token` -> `DispatchMeta.reduction_strategy`, plus
  `accumulate_reduction_counters` folding the pass's `ReductionDelta` into the
  four `DispatchMeta.reduction_strings_compressed`/`_skipped`/`_rejected` +
  `reduction_bytes_saved` counters -- additive across fallback-entry
  preparations, never re-counted by a same-target retry) runs after
  overlays and before the TRANSACTIONAL auto-cache placement helper
  `cache_plan::apply_auto_cache_placement` -- shared by both message surfaces, gated by
  `cache_plan::AutoCacheRequestPlan` plus the per-target `cache_target_gates`
  (`CacheTargetGates`: terminal capability, front wire-support + kind
  default), applying the FRONT per-block marker
  (`place_front_marker` at the plan's resolved `FrontSlot`) and the TERMINAL
  top-level marker to ONE candidate clone, validating once, then committing or
  discarding whole (`shared_skip_reason` / `cap_skip` / `rollback_skip` fold the
  per-marker reasons) and mapping `cache_plan::CacheDecision` ->
  `DispatchMeta.cache_strategy` / `cache_front_decision` /
  `cache_terminal_decision`; both run in the walk's per-attempt message
  shaping (`DispatchSurface::shapes_message`, so on `complete`/`stream` only,
  never `count_tokens`; `dispatch_loop::shape_message_attempt`), which ends by
  stamping `DispatchMeta.calib_estimated_tokens` -- the token-estimate
  calibration numerator -- through
  `replay_repair::restamp_calibration_estimate`,
  on every target whatever the request size (last-writer-wins across a chain
  walk leaves the served attempt's estimate). The walk's above-the-loop position
  also hosts the once-per-client-request `prefix_rewrite::Router::observe_prefix_epoch` call on
  both message surfaces. Forwarded-credential handling (all in the walk):
  `dispatch_loop::missing_forwarded_bearer_error` refuses a `use_forwarded_credential` target
  with no client bearer BEFORE egress and ends the request (the one terminal
  pre-dispatch refusal: a rolled-back strip hazard and the Gemini pairing
  refusal leave the target unsent and walk on),
  both adapters' commits stamp the client's requested model verbatim on the
  response and every chunk, and `dispatch_loop::forwarded_terminal_status` +
  `log_forwarded_auth_terminal` surface a 401/403/429 on a forwarded
  credential verbatim (no refresh, no fallback). The pure
  classification/observability labels (`DispatchSurface`,
  `UpstreamFacts`/`upstream_facts`, `class_label`, `matched_by_label`) live
  in `class_observe` and are imported from there. The
  reasoning-replay strip-repair branch lives in the walk: a fixed one-shot
  correctness arm (bounded additive, never nested across fallback) that on a
  classified replay rejection admits via `replay_repair`, swaps to the
  stripped variant, and retries once;
  `replay_repair::replay_rejection_body_free` rebuilds the rejection with no
  upstream body before generic logging, and
  `replay_repair::emit_replay_degradation` (called once per request from
  `finish_dispatch`) fires one degradation WARN per recorded repair, each
  carrying the request's `repair_count`. Within `run_walk` the per-target
  learner state and the replay / field / canary / generic arbitration live in
  `learn_engine::AttemptLearning` (one instance per target on every surface,
  handling each rejection and the eventual success). Each public entry point
  declares the shared `repair_budget::RepairBudget` and lends it to the
  walk; every arm's own conditions
  gate first and the CHARGE happens inside the transform
  (`FieldRepairPlan::apply_named` for the field kind), so the repair count is bounded
  per REQUEST rather than per target and a transform that changed nothing costs
  nothing. Reasoning-dialect fidelity
  guard (moved here from the providers crate so per-egress normalize's
  clone/retry/fallback can no longer repeat it):
  `warn_dropped_reasoning_dialect` +
  `carries_responses_reasoning_dialect` / `target_drops_responses_reasoning`
  (`RESPONSES_PROVIDER_KIND`) emit ONE WARN (no field values), called by the
  walk at the dispatch point of each message-surface attempt when the
  per-target post-overlay request carries `provider_extras["reasoning"]`
  `context` / `mode` that a non-Responses egress drops -- target-accurate,
  deduped by a stack-local `reasoning_drop_warned` flag above the walk's
  chain loop
- `src/router/replay_repair.rs` -- the reasoning-replay carry admission and
  strip repair the dispatch arm drives: `plan_replay_carry` reads the history
  in one walk into a `ReplayCarryPlan` (carry, or strip ahead when
  `learned_replay` does not admit the carry); `ReplayCarryPlan::strip` takes out what a
  `ReplayRejection` refused: the artifacts the lane does not read, or, when
  another account made it, all reasoning the lane is sent, which teaches
  nothing; `commit` / `settle_success` settle the guards. Also the
  `DispatchMeta.replay_degradations` records (`record_replay_repair`,
  `settle_replay_repair`, `emit_replay_degradation`),
  `replay_rejection_body_free` (the rejection without its upstream body) and
  `restamp_calibration_estimate`, which both strips
  (`strip_replay_artifacts_recalibrating`,
  `strip_sent_reasoning_recalibrating`) run; the raw strip is private, its
  tests in `src/router/replay_strip_tests.rs`
- `src/router/field_repair.rs` -- the reactive L0 envelope-field repair the
  dispatch walk drives on all three surfaces, and the counterpart of `replay_repair` for the
  field kind. Owns `FIELD_REPAIRS`, the CLOSED path-to-surface table (eighteen
  grounded rows today, all `Envelope`: one `output_config.effort.<level>`
  `RankedRewrite` over `FieldSurface::Effort` per effort level and one for
  `none`, which OpenAI-format lanes alone carry and which is left out of the
  request's feature keys, their carriers
  and ranked repair in `field_repair_effort.rs`; the `thinking.enabled.display` Drop; the
  `thinking.type.enabled` / `thinking.type.disabled` Rewrites and the
  `thinking.type.adaptive` Rewrite (accepted: `enabled`) over
  `FieldSurface::AnthropicThinkingType`; the `temperature`, `top_p`,
  `presence_penalty` and `frequency_penalty` Drops over
  `FieldSurface::SamplingParam` (one canonical request field each); the
  `parallel_tool_calls` Drop over `FieldSurface::ParallelToolCalls`, on the
  direct Chat egress alone, repaired only on a refused FIELD
  (`is_repaired_on`) and left out of the request's feature keys, so a verdict
  on it never changes the chain order; the `searchResult` Drop over
  `FieldSurface::SearchResultBlock`, on the Converse egress alone and left out
  of those keys too, which has the egress send the search results in tool
  results as JSON data (`routectl_internal.search_results_as_json`); and the
  `max_tokens` Ceiling over `FieldSurface::MaxTokens` (never learned below
  `MIN_LEARNED_OUTPUT_CEILING`; `learned_ceiling_is_usable(ceiling)` is the
  one floor predicate, re-exported for the read-only surfaces;
  `ceiling_fit` -> `CeilingFit::{Invalid,
  Within, Above}` is the chain filter's limit-vs-ceiling rule,
  `max_tokens_path` the row's path), present when the client
  sent a limit or the egress fills one (`routectl_internal.fills_max_tokens`,
  emitting the value `anthropic_api::resolve_max_tokens` resolves);
  `FieldRepairRow { path, surface, transform, class,
  count_tokens_validates }` -- the qualified dotted path a real captured
  rejection named, the private `FieldSurface` enum naming the request-side
  carriers that produce that wire field, the `FieldTransform` (`Drop`,
  `Rewrite { accepted }` over a closed accepted set, `RankedRewrite { rank }`
  over the closed effort rank (for `none`, that rank plus `omit`), `Ceiling`,
  which lowers a limit to a named maximum or raises it to a named minimum, or
  `Raise`; the value slot is `ValueSlot::Shape` / `ValueSlot::Ceiling`
  via `value_slot_for_capability_key`), the `TransformClass` deciding which
  pre-flight gates an application of that row must clear, and whether a free
  token count can re-check it). `RAISED_FIELDS` is the separate list of rows
  that are only raised and hold no verdict: `thinking.enabled.budget_tokens`,
  a `Raise` over `FieldSurface::ThinkingBudget`. A budget the
  `thinking.type` rewrite composed
  (`routectl_internal.thinking_budget_composed`)
  is composed anew when `FieldSurface::clamp_to` lowers the output limit; a
  client's own stays as sent. The taxonomy is
  TRANSFORM-KEYED: a row
  STATES its class (`Envelope` / `PrefixImpacting`, plus `required_quorum` and
  `requires_target_opt_in`), so nothing infers a cost from a path string and a
  new row declares its own. Both quorum constants live in `config::schema`
  beside `CANARY_INTERVAL` (`ENVELOPE_QUORUM` = 1, `PREFIX_QUORUM` = 2): they are
  one safety-parameter set, and the ORDER between them is what makes the classes
  distinguishable at all, so splitting them across modules is how one gets raised
  without the reader of the other noticing. Two anonymous
  `const _: () = assert!(...)` items beside those definitions pin
  `MINIMUM_CONFIRMATIONS <= ENVELOPE_QUORUM` and
  `ENVELOPE_QUORUM < PREFIX_QUORUM` (the repo-standard compile-assertion
  shape); rustc evaluates every `const`
  item's initializer when it compiles the crate, so they need NO consumer, no
  reference, and no name, and an anonymous item cannot trip `dead_code` so no
  lint expectation either. The floor assertion reads
  `field_verdict::MINIMUM_CONFIRMATIONS` by PATH rather than a copy of its value,
  so each of the three literals is welded to one definition. Those assertions pin
  the INEQUALITIES and nothing more: an edit that VIOLATES one is a build failure
  (`error[E0080]: evaluation panicked` at the failing assertion), while an
  ORDER-PRESERVING retune compiles clean -- `PREFIX_QUORUM = 3` and
  `MINIMUM_CONFIRMATIONS = 0` both do. The EXACT values are pinned separately, by
  `the_three_quorum_values_are_exactly_one_one_and_two`, because a silent retune
  changes how much evidence routectl demands before rewriting a client's request
  while leaving every inequality green. A CONSUMER mutation (an arm wired to the
  wrong constant) compiles too, since it leaves every literal intact, and is
  caught by `each_class_consumes_the_co_located_quorum_constant_for_its_own_tier`.
  A unit-test build appends `TEST_FIELD_REPAIRS` -- one prefix-impacting row whose
  surface is a system prompt matching the EXACT `TEST_PREFIX_SENTINEL` text --
  through `FieldRepairTable::default()`, which is what keeps every branch of those gates
  reachable while no grounded row is prefix-impacting. The sentinel is what
  SCOPES it: a broad "has a system prompt" predicate would give every fixture in
  the workspace that sets `system` a closed-table row production cannot produce,
  plus the decisions, feature keys, and reactive candidates that follow from one
  (pinned by `an_ordinary_system_prompt_carries_no_test_only_closed_table_row`).
  The divergent surface is deliberately NOT a table row -- its presence predicate
  answers `true` unconditionally, so a row would make every test request carry
  it; it reaches `apply`'s fail-closed branch through
  `apply_sole_candidate_for_tests` -> `apply_candidate` instead. The grounded
  table's SIZE and each row's class both stay asserted, so a permanent row remains
  a deliberate edit.
  `FieldRepairTable` is THE single source of rows a verdict can hold: a value
  held by the learned
  registry every Router generation shares (`Router::field_repair_table`), passed
  into every scan, resolver, and payload builder. Outside a unit-test build its
  default is `FIELD_REPAIRS` alone whatever features are enabled; the synthetic
  rewrite and re-check rows (`TEST_REWRITE_*` / `TEST_RECHECK_*`) reach a
  Router only through `Router::with_synthetic_field_rows_for_tests`
  (test-utils), pinned by `tests/synthetic_field_rows.rs`. A repair only ever
  holds a `&'static` row of the table or of `RAISED_FIELDS`, so no upstream
  bytes reach any
  downstream consumer or the operator WARN, and a path with no row mutates
  nothing. `present_rows(table, req)` is the scan both arms share -- every
  closed-table row the request carries, in table order.
  `negative_recovers_only_by_recheck` answers whether a negative on a key is
  owned by the free token-count re-check (a count-validated row, on an
  anthropic-api upstream with a free count): such a negative is never canaried and lapses
  into a re-probe only `RECHECK_BACKSTOP` past its decay deadline
  (`learned_capability::negative_lapsed`).
  `Router::plan_field_carry` admits BEFORE dispatch and without
  touching the request (with the learned-capability switch off it plans the
  walk `NonSettling` whatever the caller can settle: the rejection is still
  repaired, nothing is read, claimed or settled), in this order: an admitted kind
  (`anthropic-api`, `bedrock`, `openai-compat`, `openai-responses`; the
  per-lane row view is `FieldRepairTable::for_lane`) -> NOT a forwarded-credential
  target -> `repairable_field_lane` (entry present, admitted kind, a
  `ProviderEntry::classifiable_egress_base_url`; `attributable_field_lane`, the
  read of every stage that uses a verdict, is this and NOT
  `field_verdict::loopback_target_suppresses_minting`), yielding
  `AttributableLane { provider_kind, egress, base_url }` -> the entry's
  kind and egress agree with the target's (`AttributableLane::matches_target`)
  -> then, PER PRESENT ROW, settlement
  mode -> `field_verdict::FieldVerdictKey` -> the single-flight guard, yielding
  one `FieldRepairCandidate` per row that survives (`None` when none does).
  Every present row is admitted rather than only the first, because the
  REJECTION decides which row is repaired and the upstream can name any carried
  field: an admission holding one row would leave a rejection naming a later row
  unrepairable on that lane forever. A LOCAL target is planned `NonSettling`
  before any admission is asked for: its rejection is repaired for the request
  at hand, and the plan (`on_local_target`) reads no verdict, claims no slot and
  learns nothing. The forwarded exclusion is a refusal to repair at all:
  that target authenticates with the CLIENT's bearer, so one client's
  rejection must not mint a permanent verdict steering every other client
  through the same entry. Local stays keyed on loopback `base_url` ONLY --
  deliberately not widened to private / link-local ranges, since an arbitrary
  private address can be a real upstream; pre-dispatch admission is what keeps BOTH
  settlements reachable, since a request whose field is accepted clears a
  resident verdict while a rejected one commits. It is NOT a pre-flight
  rewrite: an acting verdict (`FieldAdmission::Acting`) claims no slot here.
  `FieldPreflightPlan::handled_rows` hands over the rows pre-flight handled as
  `PreflightedRow`, threaded through `learn_engine`: a `Retested` row (its
  canary) is dropped; a `Changed` row, like one whose acting verdict pre-flight
  stood down for, is admitted with its key and no guard, claimed if at all by
  the step that repairs it. A `Contended` row is admitted with neither, so its
  repair settles nothing. `rejected_field` (through the learning engine's
  `FieldRowProposer`, on all three walks) is
  the arm's repair condition and reads the classifier's failure class.
  `Router::rejection_names_field_surface` is its surface-filtered form, kept
  for the probe re-check's `probe_failure_class`.
  The repair itself is `FieldRepairPlan::apply_named` (all or nothing; the
  ordering and its fail-closed branch are documented there): rejection-to-row
  selection, `commit_pending` and `settle_success` in `field_repair_step.rs`,
  the guard claim before the mutation and the step's installation after it in
  `field_repair_step_apply.rs`, and the `FieldEdit` plus a step's settlement in
  `field_repair_step_edit.rs`. A `mintable` step's commit teaches only a repair
  that wrote a value its row can store (`can_learn`: rewrite or ceiling,
  carried as the verdict's value), left out a refused `none` (carried as the
  value `omit`) or dropped an unsupported field; a raise and
  a moved temperature teach nothing. The WARN action token is closed:
  `field_drop_repair`, `field_lossy_drop_repair` (a value-refused
  drop, or a drop that loses a client's choice, `drop_loses_choice`),
  `field_rewrite_repair` (also a temperature moved into the named range),
  `field_rewrite_higher_repair` (a raised output limit or thinking budget, or a
  ranked effort rewrite to a level above the refused one, `ranked_pick`; every
  ranked
  rewrite's record also carries `refused_level` / `chosen_level` /
  `direction`), `field_ceiling_repair` (a client limit lowered)
  and `field_ceiling_fill_repair` (a limit routectl filled for a client
  that sent none, `clamp_writes_fill`; it declares no
  `FieldRepair` edit because the egress already declares that field as its
  required default); `repair_action_is_lossy` is the one lossy predicate
  over those tokens.
  `note_field_repair` and every canary repair both record
  through `note_field_repair_at` (the one `DispatchMeta.field_repairs`
  recorder, bumping the attempted and per-lane lossy counters);
  `note_field_repair_succeeded` bumps succeeded / learned, and
  `emit_field_repair` fires one content-free line per repair, a WARN, or a
  DEBUG for a value the config alone set (`is_config_alone`). `rejected_field` reads the class first
  (`class_can_name_a_field`: `BadRequest`, the lifted openai
  `unsupported_parameter` on `openai-compat` and `openai-responses`, or the
  lifted `unsupported_value` on `openai-responses`; `refuses_a_chat_value`: that
  one on `openai-compat`, for an effort row alone) and then
  `rejection_parser::parse_rejection` over the error's carried parse. Under
  `cfg(test)` the `provisional` module's thread-local injection replaces the
  parser, which is how `field_repair_tests.rs` covers every arm downstream of
  it.
  `grounded_field_feature_keys(req)` mints the `field:<path>`
  key every present closed-table row can produce for a request (empty when the
  request grounds no closed-table surface). `request_feature_keys(req)` is the
  single centralizing helper -- catalog keys from `derive_feature_keys` plus
  `grounded_field_feature_keys` -- used by the six routing/learn/observe/count
  call sites (chain resolution, dispatch x2, count_tokens, and both
  learn/observe sites) that must treat a catalog capability and a field
  verdict alike, so each can feed an acting field verdict through the
  existing `filter_chain_for_request` stable partition without a second
  detector. The diagnostic-only feature-naming-drift path
  (`observe_feature_naming_drift` in `capability_learn.rs`) is deliberately
  NOT one of those call sites: it stays on the bare `derive_feature_keys`
  catalog vocabulary alone, since a field verdict is never a
  feature-naming-template candidate
- `src/router/field_repair_step.rs` -- `FieldRepairPlan`, `RepairStep`: `apply_named`
  (a row whose value was written after the admission is admitted on demand),
  `next_edit` / `is_unsent` over the one `PastValue` history per field (a field
  is repaired again only with a value the target was not sent, or by removing a
  moved temperature; a removed one stays removed), `names_a_new_value`,
  `note_undone`, `commit_pending` (the steps on a field commit the value the last of them wrote), `moved_on_by`,
  `moved_temperature_path`, `settle_success`; `repaired_local_target` (a repair
  was applied on a local target); `release_untested` (frees the claim on the
  row of a surface the attempt no longer carries)
- `src/router/field_repair_step_edit.rs` -- `FieldEdit` (`for_rejection`
  resolves a row's transform against the rejection that named it, `apply_to`,
  `declared_kind`; `Raise` and `MoveTemperature` have no `verdict_value`,
  `LeaveOut`, a refused `none` taken off, has `omit`) and
  `RepairStep`'s settlement half: `repair_action` (the
  WARN action token), `repair_teaches`, `commit`
- `src/router/field_repair_step_apply.rs` -- `FieldRepairPlan::claim` (guard
  choice before a repair's mutation), `install_step` (step installation after it)
  and `release_unteaching` (frees the guards on a field that would commit nothing)
- `src/router/field_repair_step_member.rs` -- the generic carried-member arm:
  `FieldRepairPlan::apply_member` removes a refused `payload_extras` setting
  at any depth, or a refused client member from every
  node carrier (or client top-level extras) at exactly the named index-free
  path, whose position depends on the format sent (`Carrier::position`;
  `MemberOwner` says whose it is), declares the Remove on a fidelity
  lane, and holds a `MemberStep` that commits
  `field:<path>` on a repaired success or once a different carried field is
  refused; `carries_member`, `carries_unmodeled_members`; `is_chosen_region`:
  an `inference_geo` other than `global`, which no repair, pre-flight or undo
  removes;
  `states_client_choice` / `member_drop_loses_choice` tell whether a drop loses
  the client's request for one tool call at a time, for the repair and pre-flight
- `src/router/field_repair_effort.rs` -- child module of `field_repair`: the
  `FieldSurface::Effort(level)` carrier reads (`emitted_effort`,
  `effort_present`) and the
  carrier-preserving rewrite (`write_effort`), the row of `OFF` (`none`), which
  `leave_out_off` takes off the request and whose verdict then stores
  `LEFT_OUT` (`omit`); the reads ask the providers'
  `egress_effort` for the attempt's `routectl_internal.egress`, plus `RowScope`, the per-lane
  view `FieldRepairTable::for_lane` applies (the rows of the effort levels off
  openai-compat, the `parallel_tool_calls` row on its direct egress alone, the
  `searchResult` row on the Converse egress alone (`RowScope::Converse`),
  ranked rows and the output limit row on openai-responses, each Bedrock Mantle
  egress its own allowlist const, each of its rows grounded by a refusal
  captured on that sub-lane, the `none` row on every OpenAI-format egress,
  Mantle included, and on no other, and no row for an unknown or local egress)
  to `present_rows`, pre-flight and rejection resolution
  (tests: `src/router/field_repair_effort_tests.rs`, the rank weld included;
  `src/router/field_lane_scope_tests.rs`, the literal per-egress row sets and
  Mantle parse scoping; `src/router/field_lane_weld_tests.rs`, each Mantle
  allowlist welded to `tests/fixtures/mantle_capture.json`),
  and the ranked repair: `ranked_replacement` (nearest lower listed level, else
  nearest higher, never a sent one), `ranked_pick` (the refused level,
  written level and `PickDirection` a ranked rewrite's record names),
  `ranked_edit_value` (the level
  `FieldEdit::for_rejection` writes for a ranked row; for `none` the lowest one
  listed), `ranked_step_mints`
  (the thinking shapes a ranked step may be learned beside whatever the refusal
  said) and `ranked_refusal_mints` (those, plus an omitted thinking when the
  refusal states the row's own level is unsupported); router rows in
  `src/router/field_repair_chain_effort_tests.rs`, an `include!`d fragment of
  `field_repair_chain_tests.rs`, and in
  `src/router/field_repair_chain_effort_claim_tests.rs` (a replacement level a
  sibling claims, a refused pre-flight level and the chained pre-flight after it, a refusal matching both the
  effort injection and the repair, an accepted level clearing its own verdict across requests on the complete and stream walks, after an unrepaired success, once per key, and on a moved-on commit, and a token count clearing none), another fragment of it, and in
  `src/router/field_repair_chain_effort_pick_tests.rs` (each step's record and
  WARN naming refused level, chosen level and direction; a higher pick's own
  action token and lane lossy count), a third; openai-responses admits the ranked rows and
  the output limit row (`RowScope::RankedAndOutputLimit`), its router rows
  (codex `minimal` -> `low` on both
  auth lanes, the pre-content stream 400, the inert status-0 text) in
  `src/router/field_repair_chain_responses_tests.rs`, an `include!`d fragment
  of `field_repair_chain_tests.rs`; an operator effort the body leaves out in
  `src/router/field_repair_operator_effort_tests.rs`
- `src/router/field_repair_chain_off_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a refused `none` on each OpenAI-format lane,
  replaced by the lowest listed level or left out, what is learned and sent to
  the next request, and a refusal in unknown words
- `src/router/field_repair_retest_tests.rs` -- how a refusal's re-test is
  recorded and settled, by cadence and after a lapse, whole and streamed
- `src/router/field_repair_again_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a field refused again after pre-flight, a step
  or a commit wrote it, and when the new value replaces the learned one
- `src/router/field_repair_low_limit_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: an output limit raised to the named minimum on
  Chat, Responses and Converse, under any of its names; the raise is not learned
- `src/router/field_repair_echoed_limit_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: the limit a refusal repeats, compared with the
  one Converse fills beside legacy thinking (bedrock feature only)
- `src/router/field_repair_low_budget_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a thinking budget raised to the named minimum
  on Messages, Invoke and Converse, only below the output limit
- `src/router/field_repair_written_budget_tests.rs` -- `include!`d fragment of
  `field_repair_low_budget_tests.rs`: the budget a rewrite to enabled thinking
  writes stays below an output limit lowered beside it
- `src/router/field_repair_temperature_range_tests.rs` -- `include!`d fragment
  of `field_repair_chain_tests.rs`: a temperature moved to the nearest allowed
  value on the direct Chat lane; the move is not learned
- `src/router/field_repair_beside_search_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a refused output limit and a refused web search
  in one request on Messages and Invoke, what each teaches, the shared
  allowance and the wire findings
- `src/router/field_repair_one_call_member_tests.rs` -- a dropped one-call
  choice counts as a loss on openai-responses and Bedrock Mantle
- `src/router/field_answer.rs` -- what a learned refusal normally does
  to later requests, or that it is due for a re-test no request holds, for the
  read-only surfaces: `RefusalAnswer` (`Due` among them),
  `RequestEdit`, `LearnedRefusalAnswers::at_start` (a ledger replay),
  `Router::answered_capability_snapshot` (the live entries and their answers
  from one read each of the held re-tests, the registry, the canary states and
  the stored values), and
  `blocked_reason`, the lane-level pre-flight gates, and `stored_class`, the
  transform class a stored key stands for, both shared with the fidelity status;
  also the public `dispatch_carries_out`, whether dispatch acts on a lane as an
  override, representability or seed `Resolution` decides
- `src/router/field_answer_read_tests.rs` -- `#[path]` sidecar of
  `field_answer.rs`: what that one read locks, that a row never takes a
  value or canary state of another lifecycle, and when a refusal reads as due
- `src/router/field_answer_catalog_tests.rs` -- `#[path]` sidecar of
  `field_answer.rs`: `feature_keys::request_can_yield` against the keys a
  request that uses each capability really derives
- `src/router/field_preflight.rs` -- the canonical PRE-DISPATCH envelope-field
  planner the dispatch walk runs on all three surfaces, and the proactive counterpart of
  `field_repair`'s reactive arm. `Router::plan_field_preflight(original_req,
  client, target, surface)` takes the request by shared reference and returns
  an owned `(ChatRequest, Vec<FieldPreflight>, FieldPreflightPlan)` triple --
  ONE decision record per CONSIDERED closed-table row -- so
  mutating the caller's
  request is impossible by signature and every fallback target plans from the
  same original rather than from a sibling target's clone. Called from
  `dispatch_loop::run_walk` on every surface at one
  position: after the layered overlays and the strip interceptor, before
  provider translation, the context reduction, and the calibration stamp --
  so the planned body is the one both a remote count and every local read of
  the request measure. It scans EVERY present row of the lane's view
  (`field_repair::present_rows` over `Router::preflight_view`: the entry's
  attributable lane, else the target's own kind and egress) rather than the
  first: a request can carry
  rows of two transform classes at once, and each clears its own gates. A
  verdict the free re-check owns (`negative_recovers_only_by_recheck`) is never
  canaried, since an unrepaired success would clear it. Each
  row's transform is adopted onto the body the previous row's decision
  produced, so two authorized rows compose onto one body while a refusal in
  between leaves the accumulated body untouched. Table order is the
  ENUMERATION order only -- each decision reads that row's own class, verdict,
  and gates -- so reordering the table reorders the records without changing
  any of them. Per-row admission order mirrors `plan_field_carry`, and mirrors
  its ATTRIBUTION refusals for the same reason rather than by analogy (a target
  whose rejection this stage could not attribute is one whose verdict it must
  not act on): capability kill switch -> an admitted kind -> the shared
  `field_repair::attributable_field_lane` (NOT a forwarded-credential target,
  a classifiable egress base URL -- a Bedrock Mantle sub-lane's is the
  endpoint its region derives -- and NOT `loopback_target_suppresses_minting`)
  -> the entry's kind and egress agree with the target's ->
  `FieldVerdictKey` -> NOT `override_forces_supported` for the identity's own
  capability key, through the same two-tier resolver the act and learn sides
  share -> `FieldVerdictRegistry::preflight_authorization` -> that
  authorization's own confirmation count against `class.required_quorum()` ->
  for a PREFIX-IMPACTING class only, `prefix_impact_admitted`. The quorum reads
  the count the SAME authorization returned rather than making a second registry
  call, so a concurrent reconciliation cannot make a confirmed verdict report a
  shortfall it never had. The mask is consulted
  above the quorum (it holds at any confirmation count, so it is the operative
  reason), and admission below it (a verdict short of eligibility or quorum
  still reports that gate first). `prefix_impact_admitted` returns
  `PREFIX_IMPACT_ADMITTED` (`false`: no target is ever admitted); the status
  surface's `blocked_reason_for` calls the same method, so dispatch and status
  cannot disagree. A test build's `with_prefix_impact_admitted_for_tests` seam
  admits, so the gates behind it stay reachable.
  A masked decision suppresses the ACTION
  and never the state: the verdict stays resident, acting, and confirmed.
  The gate chain is split across four helpers rather than one long function --
  `preflight_lane_admits` (kill switch and lane only: returns the admitted
  provider kind, or `None`, which the per-row gate reports as `unsupported_lane`;
  the forwarded-credential refusal is NOT repeated here, it belongs to the
  shared attributability decision `plan_field_preflight` reads once per
  target, and reports `unattributable_target`),
  `preflight_lane_disagreement` (an attributable entry whose kind or egress
  no longer matches the target, refused once for the whole target; the rows
  then scanned come from `Router::preflight_view`),
  `preflight_identity` (the attribution refusal per row plus the
  `FieldVerdictKey`), and `preflight_authorization_for` (mask, eligibility,
  quorum, opt-in) -- each returning the closed-set token its refusal reports.
  `preflight_identity` and `unchanged_record` are free functions rather than
  methods because they read nothing from the router. `decide_row` runs one
  row's gates and picks its edit, reading only; the planner and
  `Router::preview_field_preflight` (the request as pre-flight would send it,
  with nothing claimed or counted, for the chain filter) both call it.
  Past those gates the CADENCE decides between two outcomes for that row. Only
  `DispatchSurface::Complete` ticks `FieldCanaryRegistry::tick_cadence`, and the
  exclusion sits upstream of both the tick and the claim rather than filtering a
  settlement: a stream or a token count that advanced the interval would consume
  the slot a completion request is meant to fill, so the identity would be
  re-verified on a surface whose outcome the walk cannot settle (no assembled
  response on a stream, no envelope verdict from a count). On the hundredth
  eligible complete request the tick trips and `claim_canary` is attempted; on a
  successful claim the planner RESTORES the tested field -- leaving THAT ROW's
  surface exactly as the client sent it, with `reason = canary_restored` and
  `acted = false`,
  because claiming otherwise would be a false claim about the dispatched bytes --
  and hands back `FieldPreflightPlan::Canary`. The restoration is expressed as
  "decline to transform this surface" rather than as a revert of a planned body,
  which is what leaves every OTHER row's adopted rewrite standing: a canary
  re-verifies one identity, so unrelated eligible repairs remain applied. A trip
  whose claim is REFUSED (an
  earlier interval's canary still in flight) repairs normally rather than
  dispatching a second unrepaired request, which is what makes "exactly one
  in-flight canary" hold under real concurrency. At most ONE canary is claimed
  per planning call however many rows are present, because the arm settles
  exactly one -- but EVERY eligible complete request ticks EVERY present row's
  cadence, including a row the canary slot is no longer free for. The cadence
  measures a verdict's exposure, not a request's role, so skipping the tick would
  mean a row that is consistently second in the table never reaches its interval
  at all. What bounds the delay is that dueness is STICKY
  (`FieldCanaryRegistry`'s `CanaryState::due`): the trip sets it and only a
  successful `claim_canary` clears it, so a row denied the slot claims on the
  NEXT eligible request rather than waiting out another full interval. Pinned by
  `every_eligible_request_advances_both_rows_cadences` and
  `a_row_denied_the_settlement_slot_claims_on_the_next_request`.
  `FieldPreflightPlan` is a STRUCT, not an enum: at most one `CanaryPlan` plus a
  `Vec<ModifiedRequestGuard>` holding one accounting entry per ACTING row. The
  two are not alternatives -- a request can both rewrite rows and be one
  identity's canary, and each acting row's entry belongs to a different identity,
  so the earlier single-slot enum had to drop a later row's accounting and left
  that identity reporting zero requests in flight while one was. Each guard is
  held for its `Drop` alone, which is what keeps every identity's in-flight count
  honest on every exit path; the wrong-repair TALLY survives those drops, since a
  finished request does not un-modify the body it was sent with
  (`every_acting_rows_accounting_guard_is_held_for_the_request`).
  `CanaryPlan`'s own `Drop` settles `Inconclusive` when no outcome
  was named -- a cancellation, a timeout, a dropped future, a walk leaving by an
  unrouted path -- so RAII covers the claim rather than a settlement site somebody
  has to remember; both `settle_confirmed` and `settle_disproved` HAND THE CLAIM
  OVER to the registry rather than settling it locally, because in both cases the
  settlement and the durable write it authorizes are one operation (the
  confirmation needs the incarnation the write mints; the disproof must not clear
  a row on a claim a carry already superseded).
  `Router::canary_repaired_retry(plan, attempt_req, meta, budget, named, err)`
  is the canary's same-field repair, all-or-nothing like the
  reactive `FieldRepairPlan::apply_named`, and it draws the request's shared
  `RepairBudget` like every other repair (`check_or_mark_refusal` before the drop, `draw`
  after it). Its `named` is
  the field-row proposal the learning engine resolved from the classified
  failure class, through the same `rejected_field`
  the reactive `FieldRepairPlan::apply_named` consumes, so "did the
  upstream name this mutation" has one implementation rather than two answers.
  It applies the transform through `field_repair`'s own `FieldSurface::drop_from`,
  for a rewrite verdict `FieldSurface::rewrite_in`, or for a ceiling verdict
  `FieldSurface::clamp_to` (only ever lowering the limit), with the verdict's
  stored value (`FieldVerdictRegistry::verdict_value` at the authorized
  incarnation) rather than a second implementation, against a SCRATCH clone adopted only on
  a reported success plus a post-condition re-check, so a transform that
  removes nothing (or mutates and then reports failure) yields a request
  byte-equivalent to the original rather than a half-mutated one. Every other
  outcome FAILS OPEN, leaving that row's surface as the client sent it, plus one
  closed-set reason token (`no_grounded_field` / `unsupported_lane` /
  `unattributable_target` / `masked_by_override` / `no_identity` /
  `not_eligible` / `below_quorum` / `no_target_opt_in` /
  `ambiguous_mutation` / `no_stored_value` / `value_already_sent` /
  `within_ceiling` / `canary_restored`); the record carries
  only tokens, a
  code-authored path literal, the row's `transform_class` token, a
  `sanitize_for_log`-sanitized state key (an
  operator-controlled `[models]` nickname, sanitized at EVERY construction
  site including the test driver), and a boolean, never upstream bytes -- which
  matters most for the prefix-impacting class, whose dropped value is a prompt
  rather than an enum token. The
  transform itself goes through ONE production helper (`apply_transform`),
  shared by the planner and its test driver so a mutation
  to adoption or failure behavior cannot leave a duplicate test copy green.
  `emit_field_preflight` splits by severity from the three PUBLIC wrappers (not
  the chain loops), so a walk leaving by any exit still reports: every retained
  per-row decision emits at DEBUG (a fail-open is the routine case, so a
  WARN each would bury the reportable one), plus exactly ONE request-level WARN
  and only when at least one decision acted on more than a value the config alone
  set. Its counts are `decisions_acted` /
  `decisions_planned`, not targets: one target contributes one decision per row
  it considered, so a target-named count would overstate a chain whenever a
  request carries two classes. The line NAMES one acting decision, chosen by
  `warn_headline` over `warn_impact_rank`: highest impact first
  (prefix-impacting over envelope), then among EQUAL impact the FIRST planned.
  One line stands for the whole request, and a request that rewrote a cache
  prefix AND an envelope field is a prefix-impacting event; the first-wins
  tie-break is what makes the named `state_key` line up with the first matching
  DEBUG line rather than the last (`max_by_key` returns the last maximum --
  deterministic, but the wrong end). Equal-impact ties are reachable across
  TARGETS (a two-seat chain acting on one class, pinned by
  `the_request_warn_names_the_first_seat_when_two_seats_act_on_one_class`) and
  within one target too, since every grounded row is `Envelope` and a request
  can carry several of them. The
  aggregate counts still describe every decision, so naming one hides nothing.
  BOTH tiers additionally carry the AUTHORIZATION PROVENANCE
  (`FieldPreflightAuthorizationRecord`: `phase` / `source` / `confirmations` /
  `canary` / `canary_last_outcome`, all closed tokens or counts), rendered
  through `RenderedAuthorization` so the three emit sites cannot spell the absent
  case two ways. `authorization_record` and `RenderedAuthorization` live in
  `src/router/field_preflight_provenance.rs`, an `include!`d fragment kept
  under this file's size ceiling; the types and imports they render stay
  in `field_preflight.rs`. The effort chain lives in
  `src/router/field_preflight_effort_chain.rs`, also an `include!`d fragment:
  `walk_rows` offers each present row to the planner's or the preview's step
  and, after a ranked effort row rewrites the level, the row of the level now
  emitted, going on while each hop acts, never writing a level the request already
  emitted (a `value_already_sent` refusal) and taking at most one hop per
  rank member. Each adopted hop is its own record, accounting guard and
  `rc_field_preflight_actions_total` count; the effort pointer is declared
  once (`preflight_already_declared`). The record is populated from the EXACT `PreflightAuthorization`
  that permitted the action and never re-read: the identity's state can move
  between the gates clearing and the line being emitted, so a re-read would report
  a provenance the rewrite was never authorized under. Present on an acting
  decision and on a `canary_restored` one (the authorization permitted an action;
  the planner spent it on a re-verification), and `None` on every REFUSAL -- a
  refusal held no authorization, so reporting one would attribute permission to a
  decision that had none. The WARN carries the HEADLINE decision's own provenance
  rather than an aggregate, since the four values describe ONE identity's evidence.
  Field-by-field reference in `docs/LOGGING.md` "Envelope-field pre-flight
  decision DEBUG + WARN". `action` (`field_preflight_drop`,
  `field_preflight_lossy_drop` (a client's one-call choice left out, also counted
  in `rc_field_preflight_lossy_drops_total`), `field_preflight_rewrite` or `field_preflight_ceiling`, the acting decision's
  own token, from the private `PreflightEdit` it applied) is
  attached only to a record that ACTED -- labelling a fail-open with it would
  name an action the walk did not take.
  Read-only on the verdict: it draws no `RepairBudget` and claims no
  single-flight slot, because it acts on a verdict already resident and settled
  rather than one this attempt is establishing. It takes NO repair budget at
  all: a threaded-but-unread parameter would falsely signal that some invariant
  here consults the reactive ceiling.
  THE PERSISTENCE GATE (`capability_writer_unhealthy`) sits between the operator
  mask and every evidence gate, and that placement is the contract: after the mask
  because a masked row's fate does not change when the writer recovers, and ahead
  of eligibility and quorum because it refuses the MECHANISM rather than this
  verdict's evidence -- reporting a confirmation shortfall would send an operator
  hunting confirmations that could never help. Read through
  `Router::capability_writes_durable` (see `src/router/capability_health.rs`).
  Behavior lives in `src/router/field_preflight_tests.rs` (the planning
  decision, the two content gates, and the reactive arm's row attribution), its
  `include!`d fragments `field_preflight_action_tests.rs` (the adopted-row action
  counter and the one-WARN-per-request contract),
  `field_preflight_provenance_tests.rs` (the authorization record on each decision
  class, both tiers rendering it, and its log hygiene) and
  `field_preflight_persistence_tests.rs` (the persistence gate's refusal, its
  order against the mask and the evidence gates, reactive repair staying available,
  and the end-to-end dispatched bytes), and
  `src/router/field_canary_settlement_tests.rs` (the cadence, the
  three settlements, and the accounting)
- `src/router/forced_tool_choice_tests.rs` -- forced-`tool_choice` route-away
  through real dispatches on a two-lane chain, driven by the captured 400s in
  `tests/fixtures/forced_tool_choice_capture.json`: Bedrock (Converse and
  Invoke) and first-party each learn on one rejection, the next
  forced request skips the lane, an unforced one does not, the directive
  reaches every lane unchanged, and an `unsupported` override routes away
  before dispatch
- `src/router/bedrock_learn_breadth_tests.rs` -- captured Bedrock
  `ValidationException` rejections (`replay_rows` of
  `tests/fixtures/bedrock_validation_capture.json`) replayed through real
  dispatch on a two-Bedrock-plus-fallback chain (bedrock feature only)
- `src/router/field_canary_settlement_tests.rs` -- behavioral coverage of the
  re-verification canary through real dispatches, asserting on the mock seats'
  RECORDED REQUEST BODIES rather than on decision records: "restores the field
  under test" is a claim about what reached the upstream. Covers the cadence
  number by dispatching all hundred requests (a seeded shortcut cannot pin the
  count it skips), the stream / count_tokens exclusion at a countdown of one,
  unrepaired-success clear plus the next request forwarding unchanged, the
  same-field repaired retry preceding terminal-4xx handling (discriminated by the
  client seeing `Ok` rather than the canary's own provoked 400), unrelated-4xx
  and availability and failed-retry inconclusives, claim release on a dropped
  future and across a reload, and exactly-one-canary under 64 concurrent requests
  on a terminal non-retryable fixture (a retryable class re-dispatches the same
  body, which is correct but makes attempts and requests differ)
- `src/router/chain_error.rs` -- `ChainError`, the error an exhausted
  fallback walk returns, ranked by tier: `rank_failure(&FailureClass) -> u8`
  for a dialed target's error, a tier of its own below those for a model
  refused for the account that asked (`Verdict`), the lowest tier for a
  refusal raised before dialing (`refusal_name`, `record_local`), gate
  refusals folded apart
  (`merge_refusal`; `merge_dialed_login` for a dialed login whose refresh was
  refused; `end_on_gate_refusal` for a token count a gate ends).
  `note_incapable` keeps a count's wire 501 until a refusal follows it. `returned_after` predicts the returned error for the
  exhausted-chain WARN; the tier rules are in its `//!` doc. Also carries
  `HeldRateLimits`, the walk's 429s waiting for their log line: one INFO per
  target when a later one serves, else one WARN per attempt, on drop too.
  Tests: `rate_limit_walk_log_tests.rs`
- `src/router/chain_error_tests.rs` -- `#[path]` sidecar of
  `chain_error.rs`: the tier ranking, tie order, pre-dial and gate refusals,
  and held recovery errors, unit level, plus a source census that
  `rank_failure` names every declared `FailureClass` variant
- `src/router/chain_error_walk_tests.rs` -- `#[path]` sidecar of
  `chain_error.rs`: which error a real exhausted walk returns (context
  window over a later bad request, bad request over a later outage, the last
  error within one tier, a dialed error over a pre-dial refusal on real
  providers) and the exhausted-chain WARN, including when a same-upstream
  exclusion covers every later entry
- `src/router/chain_error_exit_tests.rs` -- `#[path]` sidecar of
  `chain_error.rs`: a dialed error is returned over a refusal raised before
  dialing through each exit of the walk, held recovery errors included, and
  the WARN names the refusal
- `src/router/chain_error_count_tests.rs` -- `#[path]` sidecar of
  `chain_error.rs`: a token count returns the dialed error over a later refusal,
  ends at the same target and dials no later one
- `src/router/chain_error_login_tests.rs` -- `#[path]` sidecar of
  `chain_error.rs`: where a dialed login whose refresh token was refused
  ranks among pre-dial refusals, gate refusals and other dialed errors
- `src/router/attempt_count_tests.rs` -- `#[path]` sidecar of
  `dispatch_loop.rs`: which provider calls `DispatchMeta::attempt_count` counts,
  by the error a call returned
- `src/router/config_value.rs` -- the one reading of "the operator's
  `payload_extras` put this there", for every client format and every egress
  format but `bedrock-converse` (unknown fields) and `gemini`:
  `refused_setting` (the one place a rejection names in the finished body, by
  its keys or by an entry of its list, else through an object's `type`, or that
  it names several), `sets` / `dotted_paths` (what a request still holds),
  `is_setting_of` (whether a stored name is configured for every model of a
  provider entry and upstream), `asks_one_call` / `is_one_call_the_clients`;
  and `ConfigSetting` with `warn_config_settings`, the capped line naming a
  refused setting
- `src/router/class_observe.rs` -- pure classification/observability leaf
  shared across the dispatch surfaces: `DispatchSurface` (+ `as_str` and the
  `const fn` per-surface rows the walk branches on, e.g. `health_error_walks`,
  `gate_refusal_walks`, `shapes_message`),
  `UpstreamFacts` (+ `upstream_facts`, the safe-facts extractor that carries
  only numeric status and structured classifier tokens, never
  body/prompt/header/Display text), `class_label` (fail-closed low-cardinality
  `FailureClass` token), `matched_by_label`, plus
  `is_capability_error` (the count_tokens capability signal). All
  `pub(super)`, imported by `dispatch_loop`, `dispatch`, `stream_commit`,
  `count_tokens`, and `feature_filter`; the shared leaf keeps
  `feature_filter` from importing out of `dispatch`, so the import edge
  between them is one-way
- `src/router/alias_match.rs` -- the one owner of alias precedence and
  chain expansion, pure over the `[aliases]` table: `ROUTE_PRECEDENCE`
  (alias key, nickname, `default`), `route_match` (exact key, else the
  longest prefix glob of `glob_index`), and `expand_value`/`expand_entry`
  (adapters over `alias_walk` whose overflow policy fails the whole chain
  with `Error::Config` past `ALIAS_MAX_RECURSION_DEPTH`). The caller supplies the nickname
  lookup: the installed model table in `chain.rs`, `[models]` in
  `alias_resolve.rs`
- `src/router/attempt_opening.rs` -- `AttemptOpening` (public, re-exported
  at the crate root): a per-request slot a caller installs through
  `RouterOptions::attempt_opening` to read the in-flight stream attempt's
  first-event `OpeningUsage` before that attempt commits (`read` ->
  `(attempt id, OpeningUsage)`, `served` -> the committed attempt's id).
  The crate-private RAII `AttemptGuard` that
  `stream_commit::try_stream_with_first_content` takes per attempt starts a
  new attempt id and empties the slot, keeps the attempt's first offered
  opening, records `served` on commit, and empties the slot on every other
  exit (error, deadline drop, cancellation); writes apply only to the
  guard's own attempt. `std::sync::Mutex`, never held across an await
- `src/router/alias_resolve.rs` -- config-only alias resolution, exported
  from the crate root: `resolve_alias_value` (exact key, longest prefix
  glob, direct nickname, `default`) and `alias_steps` (each top-level chain
  entry as an `AliasStep {name, kind: Model|Alias, models}`, expanded by
  `alias_match.rs`'s `expand_entry`, so by `alias_walk` under the same
  fail-the-chain policy). Reads no installed model table and has no
  dispatch side effects; welded to `dispatch_chain` by its tests
- `src/router/chain.rs` -- alias/chain resolution and expansion into dispatch
  targets:
  `resolve_route(wire, include_default)` (each `alias_match::ROUTE_PRECEDENCE`
  step through `route_match` + `expand_value` over the INSTALLED model table,
  the first non-empty chain winning; `resolve_v6_alias` is its `cfg(test)`
  alias-key step alone), `dispatch_chain`/`dispatch_chain_for_request` (no
  chain is `Error::ModelNotLoaded` for a model in `load_failures`, else
  `Error::UnknownAlias`),
  `expand_chain_to_targets` (+ its only-when-None post-loop provider_kind
  fill) and `push_seat_targets`, plus the
  `into_one_dispatch_target`/`dispatch_target_for_seat`
  (provider_kind-at-construction) target builders; the capability pass reads
  the request once (`feature_filter::RequestFacts::of`) and hands it to
  `filter_chain_for_request`. Also owns
  `context_window_for` -- the public discovery read backing `/v1/models`
  `context_length`: `resolve_route` without `default`, FIRST chain entry,
  `ResolvedModel::context_window_tokens`, no `default` fallback and never
  `dispatch_chain` (no metrics or rotation perturbation), omitting the window
  when the caller's `oauth_activated` predicate refuses the first target's
  `oauth://` id (read by the private `oauth_id_of`). Tallies each target the capability and window filters
  drop into the request's `SkipCounts` (`tally_filter_drops`, the reason raised
  to the target's own state reason by `higher_reason`), counts a degraded pool
  dispatch (`count_pool_degradation`), and answers a chain with zero targets
  with `empty_pool_error` (a local `credential_unusable`)
- `src/router/learn_engine.rs` -- per-target learner state for one chain
  iteration of `dispatch_loop::run_walk` on any surface (a token-count seat
  included): `AttemptLearning` owns the
  `LearningAdmission` minted when the target's work began (`None` with
  learning off; the response `EvidenceScope` is taken under it, its detectors
  reading the `sent` request the attempt succeeded with), the
  replay and envelope-field carry plans, the held `FieldPreflightPlan` (canary
  repair + settlement only on the `Complete` surface), the learned re-probe
  settle guard and each repair branch's repaired-state flags; the learn dedupe
  set and `RepairBudget` stay request-scoped and are lent per call.
  `classify` (native, replay-attempt aware), `on_rejection` (body in
  `learn_rejection.rs`) -> `FailureDecision`
  (`Retry { last_err_body_free }` / `Proceed`) takes a read-only `Rejection`
  (error, effective and native class, target, client request) carrying the
  `RejectionSite` `settle_failed_attempt` returned (`provenance`, `in_egress: Option<bool>`,
  `matched_edit`, the unmasked `locator`, the `sent` slot, the `pending`
  rejection index, the refused `payload_extras` setting as `config`, and the
  `SentEffort` / `ThinkingShape` the egress body
  sent, and `is_second_limit`), plus `transcript_rejection`; a rejection laid
  to a
  defective transcript returns `Proceed` before any proposer and
  `observe_generic` hands it to `Router::observe_transcript_rejection`. A site
  with a `config` setting is read by the path-keyed slots first and undone last;
  any other whose `matched_edit` is not `None` short-circuits
  to `learn_revert::answer_declared_edit` (undo or `Proceed`; no proposer
  reads it, with four exceptions: a `MatchedEdit::One` at
  `EditSite::RequiredFieldDefault` that was not undone falls through to the
  proposers, `RejectionSite::unreverted_reaches_proposers`, since the upstream
  may refuse routectl's own value and a learned repair can supply another;
  `names_a_value_for_declared_edits`, every matched edit made at one of
  `REPLACEABLE_VALUE_SITES` with the rejection naming a value not yet sent;
  `refuses_a_moved_temperature`, the field refused outright after a repair
  moved it into a range; and `ranks_declared_effort`, every matched edit made
  at an
  `EffortInjection` / `Preflight` / `FieldRepair` site
  (`MatchedEdit::made_only_at`) with the rejection naming a ranked effort row);
  otherwise it builds a read-only
  `RejectionInput` (`carries_refused_member` and `sends_search_results` among its
  facts) and runs
  `arbitrate`: the ONE precedence, the static
  `ARBITRATION_ORDER` of `Proposer`s (no trait objects) over the closed
  `Proposal` enum (`ReplayStrip` / `FieldRow` / `CarriedMember` / `Beta` /
  `LeaveOut` / `Capability`) --
  replay strip -> field repair -> canary retry (on the field-row proposal) ->
  carried member -> named beta withhold -> tool changes or an optional web search
  the rejection names left out -> generic capability -> after a rejection nothing
  recognizes, search results in tool results sent as JSON data, else an effort of
  `none` left out, else an optional web search,
  repairs applied in place on
  `attempt_req` through the `RepairSink` effects. A site with `in_egress == Some(false)` skips every
  path-keyed slot (the field-row slot, and with it the canary), so the
  rejection proceeds unrepaired; the generic capability slot still runs.
  `RejectionSite::admits` also drops a field row that raises a value or moves a
  temperature the body is not known to carry, or that names a second limit. On
  `Proceed` the capability proposal is held and
  `observe_generic` (still after the class observability) applies only it via
  `observe_for_learning`; `on_success` settles the parts left out
  (a negative under its key for each one the rejection named) and the repaired
  betas (neither on the `CountTokens` surface), a pending revert, replay, field
  and canary, and returns the attempt's `Option<EvidenceScope>` (`None` on the
  count surface) (the carry settlements live in `learn_settle.rs`, the beta and
  leave-out sinks in `learn_beta_repair.rs`); `settle_failure` settles a pending
  revert on a failed attempt auth recovery did not retry. `admit_carries` takes
  the caller's `FieldSettlementMode`. On the `CountTokens` surface (derived once
  in `new`) `observe_generic` never mints: it only feeds
  `observe_unlocalized_field_rejection` (or the transcript counter). After a
  repair on a local target (`repaired_locally`) nothing the request ends in
  teaches: `on_success` releases the held re-probes and returns no scope, and
  `observe_generic` only counts a named capability.
  Arbitration precedence is pinned in
  `src/router/learn_engine_tests.rs`, the count-surface inputs against a
  complete control in its child module
  `src/router/learn_engine_surface_tests.rs`; per-dialect egress location (the
  settlement's `in_egress` reading) in
  `src/router/learn_engine_location_tests.rs` (with its fragment
  `src/router/learn_engine_presence_tests.rs`), and the dispatch behavior on
  both surfaces (absent-path skip, repair when carried) in its child module
  `src/router/learn_engine_dispatch_tests.rs`
- `src/router/learn_engine_reading_tests.rs` -- `#[path]` sidecar of
  `learn_engine_tests.rs`: the rejections each proposer says it knows without a
  repair, none of which costs an optional web search
- `src/router/learn_settle.rs` -- child module of `learn_engine.rs`: how
  `AttemptLearning` settles each carry on success. Replay: a stripped repair
  commits the negative of each pair the plan still holds and reports `learned`
  only when the commit stored a row, an outright carried success clears it; on
  the
  `CountTokens` surface the plan is dropped (slots released, nothing
  committed or cleared) and the degradation reports `repair_succeeded`
  without `learned`, as after a repair on a local target. Field: a repaired success commits, an unrepaired one
  clears (plus `settle_field_moved_on`); after either, and after a moved-on
  settlement that proves a pending effort step was read past, the effort
  level the accepted body carried clears its own verdict
  (`clear_sent_effort` -> `Router::clear_accepted_effort` in
  `field_repair_effort.rs` -> `FieldVerdictRegistry::clear_accepted`, the
  slot-less form of `FieldRepairGuard::clear`), skipping a key the
  unrepaired success's own guard already removed (`SuccessClears::keys`)
  and never on the `CountTokens` surface. Canary: an unrepaired
  success disproves the verdict when the routed request still held the field (not
  read from the egress body), one after its repaired retry re-confirms it
- `src/router/learn_rejection.rs` -- child module of `learn_engine.rs`:
  `AttemptLearning::on_rejection`, the per-rejection entry point, which also
  reports a refusal in new words that leaving a part out answers; a refused
  `payload_extras` setting goes to the field learners first and is undone last;
  `answer_declared` and `REPLACEABLE_VALUE_SITES`, the edit sites whose value a
  refusal naming another may replace
- `src/router/learn_beta_repair.rs` -- child module of `learn_engine.rs`:
  `EngineSink`, the `RepairSink` the arbitration applies every repair
  through, `try_leave_out` (a `LeftOut` part the turn runs without: tool
  changes, a hosted web search or an effort of `none`; or one it sends in
  another form, Converse's search result block; each once per target),
  `Router::warn_unread_off_refusal` (the WARN for a `none` refused in unknown
  words, once per provider entry, model and setting), and the beta repair,
  `try_beta_repair`: once per target, draws
  the shared `RepairBudget` last, appends the named flags to the attempt's
  `withheld_betas` and keeps them for settlement; eligibility table,
  operator pin and count-surface rows in
  `src/router/learn_beta_repair_tests.rs`
- `src/router/learn_proposers.rs` -- the thin `Proposer`s the engine
  arbitrates: `ReplayProposer`, `FieldRowProposer`, `CarriedMemberProposer`
  (a client's member only when a carrier of the request holds it,
  `carries_refused_member`), `BetaProposer`, `ToolChangeProposer`
  (`is_tool_changes_rejection` on an attempt carrying the blocks, or a
  refusal the generic resolver lays to a search the turn runs without),
  `CapabilityProposer` (`clients_search_key`
  names a refused search as the client named it) and
  `UnrecognizedProposer`. Each returns a `Reading` (`NotMine`,
  `Recognized` or `Proposes`); the last one is consulted only when every other
  said `NotMine`, and what it proposes teaches nothing:
  `LeftOut::SearchResultBlock` (search results sent in Converse's own block), then
  `LeftOut::OffEffort` (the sent `none`), each unless the rejection names another
  place, then
  `LeftOut::Search` with `is_named` false. `may_name_the_search` holds the fields
  that count as the search's, `EFFORT_PLACES` those that name the effort,
  `may_name_a_search_result` the places that may be a search result's
- `src/router/learn_revert.rs` -- a rejection naming a path a declared
  routectl edit put on the wire: `MatchedEdit` (`None` / `One` / `Conflict`,
  computed at settlement from the attempt's request edits, only for a
  `routectl_added` / `client_changed` path the egress is not known to lack;
  operator extras that read alike are told apart by that provenance),
  the closed `revert` (placed cache markers removed; every other site
  declined) with its postcondition (the request slot equals what was sent and,
  undone, equals the client's wire value, a tool read at its own index in each,
  `place_of_sent_tool`), `undo_setting` (a config value the
  learners left, restored to the client's value or removed, unless it is a
  chosen region; compared with the
  client's wire value only for a client of the same format), `TargetRevert`
  (one edit and each config setting once per target, draws the request's
  `RepairBudget` last, and un-declares exactly one occurrence of the undone
  edit, since sibling leaves under a masked container share its pattern), the
  content-free `WireRevert` state on
  `DispatchMeta` that `emit_wire_rejections` reads for the outcome
  (`revert_outcome`: `Repaired` when the reverted attempt succeeded,
  `Unrepaired` when it did not, `None` for a declined revert so the
  field-repair outcome stands), and the
  deduped `routectl_edit_rejected` WARN (keyed by lane, `WirePath::pattern`
  and attribution; prints the first masked + sanitized path seen,
  `edit_site`: the declared site label, `conflict`, or `undeclared` for a
  `routectl_added` path no declaration explains, which then falls through to
  the proposers; capped dedupe set reset on Router rebuild). Engages before
  the proposers, for a config setting after them; nothing learned or persisted. Revert behavior on both
  surfaces in `src/router/learn_revert_tests.rs`, its bounds (absent path,
  translation lane, undeclared path, once per target / per request) in
  `src/router/learn_revert_scope_tests.rs`, several extras in one map in
  `src/router/learn_revert_masked_map_tests.rs`, the warning and per-request
  forgetting in `src/router/learn_revert_warning_tests.rs`, markers on a request
  some of whose tools were left out in
  `src/router/learn_revert_left_out_tools_tests.rs`
- `src/router/learned_lanes.rs` -- the ONE projection of resolved learned
  lanes for operator surfaces: `LearnedLaneProjection` of
  `ResolvedLearnedLane { lane: StateKey, nicknames, provider_kind }`,
  built by `Router::learned_lane_projection` (read off the dispatch targets
  the chain-expansion constructors build) or
  `LearnedLaneProjection::from_config` (the factory's static resolution
  walk, for doctor, which holds no router);
  `Router::projection_targets` also feeds `status_targets`. `LearnedFills`
  (`resolve(config, lanes, entries, now)`, `for_model`) is the lowest
  resident learned output ceiling per model over those lanes that would be
  applied (empty with capability learning disabled; skipping a lane whose
  kind field repair does not admit and a `force_supported` mask; per-request
  gates not applied), read by `Router::learned_fills` for the status
  config panel and by doctor's knobs rows
- `src/router/local_refusal.rs` -- the counting functions behind
  `rc_request_refused_local_total{lane,reason}`: `Router::count_local_refusal`
  / `count_refusal_error` / `count_egress_refusal` (attempt ingress dialect x
  target `EgressKind`, keyed by the error's `RefusalReason`; called from
  `emit_class_observability` for any error carrying a refusal reason, the
  missing-bearer and Gemini pairing guards, both strip-interceptor returns
  and the count_tokens terminal exit; no ingress dialect or unknown egress
  counts nothing), `Router::record_ingress_refusal` (`<ingress>->local`, for
  the ingress parse funnel), `RefusalOrigin::note_unreadable_reply` (counts a
  failed attempt's unreadable reply on the request's observation slot), and `ingress_dialect_of` (captured ingress body,
  else the request's provenance)
- `src/router/status.rs` -- route-target status facade for the /status
  surface: `RouteTargetStatus` (re-exported from `router` for the crate-root
  path `routectl_router::router::RouteTargetStatus`), `Router::status_targets`
  (per-target gate + seat snapshot, incl. the target's credential account; a
  parked or unusable account is reported on every target of the account),
  `Router::seat_count_for`, `Router::is_placeholder_account`,
  `Router::pool_eligibility` -> `PoolEligibility` (live configured / eligible
  seat counts per pool and the non-eligible seats by `EligibilityReason`, read
  from the non-claiming capacity snapshot), and the private `gate_status_for`
  gate read (state key + account park and unusable mark). Also the account
  meter's router surface: `observe_polled_usage` (lands one polled usage body
  under a credential generation -> `AcceptedReading` or `PolledUsageRejection`),
  `account_readings`, `forget_account_readings`, `with_reading_recorder`, and
  the `AccountIdentities`
  resolver (`from_config`: each configured credential account's
  `AccountIdentity` provider entry + login label, and
  `AccountIdentity::display_name`, the one rule for an account's shown name;
  targets carry `login_label`;
  `account_of_entry(config, entry)` applies the same rule to one entry,
  built or not).
  Also `Router::placement_status` -> `PlacementStatus` (`PlacementBirths`,
  `PlacementMoves`, cap-forced moves, and per pool and upstream model a
  `PoolPlacement` of `SeatPlacement` rank / tier / score / reason), ranked by
  the same scorer and eligibility a birth uses, read-only
- `src/router/count_tokens.rs` -- the token-counting dispatch path:
  `Router::count_tokens` (result-only, NON-SETTLING) and
  `count_tokens_with_meta` -> `CountedTokens` (SETTLING), both through
  `count_tokens_settling`, which threads a `field_repair::FieldSettlementMode`
  down to the seat's carry admission, builds a `CountAdapter` and runs
  `dispatch_loop::run_walk` then `finish_dispatch`. `CountAdapter` (the
  `CountTokens` surface): `admits` skips seats `seat_can_count_tokens`
  refuses (egress kind + upstream model id; a `bedrock` seat needs an
  Anthropic-family id), `deadline` is `request_timeout_ms`,
  `settle_probe_admissions` settles the filter's re-probes before the walk,
  `disposition` walks a capability error to the next seat with no breaker
  debit (a wire 501 logged at DEBUG), `exhausted` returns a parked or
  timed-out seat's error, else one of the two 501 `NotImplemented` shapes,
  and `install_wire` / `read_failed_wire` install a bare per-call tap
  (`wire_check::install_count_wire_tap`) that
  `wire_rejection::read_count_rejection_site` reads on a rejection. Runs no
  reducer/cache. Each seat holds one `learn_engine::AttemptLearning` on the
  `CountTokens` surface (repairs, revert and settlement are the engine's), and
  the walk settles the breaker through `outcome_rule::breaker_outcome` and
  `apply_breaker_outcome`. The surface-specific learning rules are in the
  module `//!` doc; the walk's wire behavior is covered in
  `src/router/count_tokens_wire_tests.rs`
- `src/router/rejection_parser.rs` -- `parse_rejection` -> `NamedRejection`,
  `RejectionKind`: per-dialect parse of an upstream rejection envelope,
  resolved against the lane view `FieldRepairTable::for_lane` keyed on the
  lane's provider kind and egress (a row outside that view names nothing); the
  Bedrock arm also reads the serde unknown-thinking-variant refusal
  (`unknown_thinking_variant`) and the exact Converse refusal of a `temperature`
  or `searchResult` field (`unsupported_bedrock_field`); the bare adaptive-thinking refusal localizes
  through `bare_adaptive_unsupported`; the direct Chat arm also reads two exact
  prose refusals of `parallel_tool_calls` (`refused_parallel_tool_calls`);
  `unsupported_region`, the exact Messages refusal of `inference_geo`;
  `unsupported_parameter`, OpenAI's exact templates that refuse a named
  parameter (`Unsupported parameter`, `Unknown parameter` and an older one); the
  whole-message readers of a named minimum or range (`output_minimum`,
  `thinking_budget_minimum`, `temperature_out_of_range` -> `TemperatureRefusal`
  over `TemperatureBound`s) and `EchoedLimit`, the limit a refusal says was
  sent; `error_param_path` (the path `error.param` names, whatever the message
  says); `RejectedWirePath::spelled_in` (an output limit refusal read at the name
  the egress writes, or marked `is_second_limit`); `RawPath`, the unmasked path
  (`tool_index`, `with_tool_index` for a tool counted in another list); also
  `level_the_model_refuses` (the
  effort level a `Supported levels` refusal states), `localized_field` ->
  `LocalizedField` and `FieldIdentity`, and `NamedField` (whether a repair record
  is about the rejected field, whichever name a Chat body gives the effort)
  (tests:
  `src/router/rejection_parser_identity_tests.rs`)
- `src/router/rejection_parser_beta.rs` -- child module of
  `rejection_parser`: `rejected_beta_flags`, the flags one exact
  `anthropic-beta` rejection envelope lists (tests:
  `src/router/rejection_parser_beta_tests.rs`)
- `src/router/rejection_parser_effort.rs` -- child module of
  `rejection_parser`: the value-list reader (`list_members`, `levels_mask`)
  and the effort refusal templates (`Supported levels`, the serde
  unknown-variant list, the openai-responses `reasoning.effort` value
  refusals), `localize_responses` (the openai-responses reader: any other
  `error.param` only through a template of `unsupported_parameter`),
  `localize_chat_effort` (a Chat refusal of `reasoning_effort`), and
  `ranked_rejection`: an effort refusal named as the ranked row of the level,
  or the `none` of an OpenAI-format body,
  the refused attempt's egress body sent, with `RejectionValue::Levels`, or
  no row when that level is unknown, echoed differently or listed
- `src/router/rejection_parser_effort_tests.rs` -- `include!`d fragment of
  `rejection_parser_tests.rs`: the list reader, the effort templates and the
  openai-responses effort refusals
- `src/router/rejection_parser_ranked_tests.rs` -- `include!`d fragment of
  `rejection_parser_tests.rs`: ranked resolution against the sent level and
  every reading that fails closed to no row
- `src/router/repair_budget.rs` -- the per-request reactive-repair ceiling
  (`RepairBudget` + `REPAIRS_PER_REQUEST`) shared by all three dispatch
  walks: declared ABOVE each chain / seat loop beside the other
  request-scoped locals and threaded by `&mut`, so an N-target fallback
  chain pays the request's allowance rather than one repair per target.
  Complements each repair kind's own gate; every
  arm draws it LAST, after its own conditions hold. Cross-walk coverage is
  in two places: `src/router/repair_budget_cross_walk_tests.rs` for the
  replay kind (behavioral on `complete` and `stream`; that kind cannot reach
  `count_tokens`), and `src/router/field_repair_tests.rs` for the field
  kind, which IS behavioral on all three walks and carries the N-seat
  token-count ceiling test. Each walk's wrapper (`complete_with_options`,
  `stream_with_options`, `count_tokens_settling`) owns the budget
- `src/router/opening_lookup.rs` -- read-only pre-dispatch lookups for a
  client-facing opening count: `Router::publication_generation` (the
  per-Router probe incarnation, which advances on EVERY `publish_router`,
  config-only reloads included -- unlike `registry_generation`),
  `Router::opening_lane` -> `OpeningLane` (route head in dispatch's
  alias / nickname / `default` order, off the installed table only: no
  sticky pin, quota read or pool counter moves; a pooled
  head is the model's lane, not a seat's; forwarded heads report the
  requested model as wire id, mixed-credential pools answer `None`), and
  `Router::calibrated_estimate(provider_kind, upstream, raw)` (the raw
  estimate times the `(provider_kind, upstream)` lane's factor, never
  recorded). Owns `lane_calibration_factor`, the one factor lookup the
  window gate also calls, and `wire_upstream`,
  the ONE wire-id derivation (the client's requested model on a
  forwarded-credential target, else the configured upstream) shared by
  `DispatchMeta.served_upstream`, the window gate's lane lookup and
  `opening_lane`, so the lane a sample is written under is the lane both
  readers form
- `src/router/overlays.rs` -- layered header/payload overlay merge:
  `apply_layered_overlays` (which also stamps `routectl_internal.max_output_tokens`
  on every egress, `fills_max_tokens` from
  `routectl_providers::anthropic_api::egress_fills_max_tokens`,
  `egress` from the target's egress kind,
  and the operator beta floor from `beta_capability::operator_betas`),
  `operator_payload_extras`, the
  `merge_header_extras` / `merge_payload_extras` helpers, and the reserved-key guards
- `src/router/edit_declare.rs` -- router-side wire-check edit declarations:
  each transform that changes a fidelity-lane body (model rename, operator
  payload extras, context reduction, cache placement, field repair,
  pre-flight, canary, learned capability strip, replay strip) pushes a
  `DeclaredEdit` onto the attempt's `declared_edits` at the site that makes
  it, using the egress wire pointer; nothing is declared on a translation
  lane. Site coverage in `src/router/edit_declare_tests.rs` plus the
  `*_declare_tests.rs` fragments of the repair, pre-flight, canary and strip
  suites
- `src/router/wire_check.rs` -- the live request-leg wire check on a successful
  attempt: `install_wire_tap` (a fresh `WireTap` per provider call on both
  surfaces, only when the request carries an ingress body; the sampler decides
  admission here and returns `(Option<WireTap>, SampleCharge)` -- a FIDELITY
  admission also checks the response, and `traced_translation_fold` adds a
  `folding_response` fold to a TRANSLATION-lane stream while the body trace is
  on; the charge is given back on drop unless
  a successful attempt calls `SampleCharge::keep`), `install_count_wire_tap`
  (a bare unadmitted tap per token-count provider call: no sampler, no
  charge, never compared), and
  `Router::check_request_wire` (when the tap `is_admitted`, FIDELITY lanes diff
  the ingress JSON against the deposit, TRANSLATION lanes diff canonical
  `provider_extras`; no deposit records `incomplete`; `parsed_egress` /
  `compare_parsed_request` let a failed attempt parse the egress once for
  both the compare and the rejection-site read; `moves_chat_limit_away` picks
  the declared removals set aside when a Chat body lost its output limit).
  Reads only; never
  changes the response or fails the attempt
- `src/router/wire_rejection.rs` -- `Router::settle_failed_attempt`,
  `PendingWireRejection`, `emit_wire_rejections`, `read_count_rejection_site`,
  `note_repaired_by_leaving_out` (a refusal answered by leaving out beta flags,
  tools, an effort of `none` or Converse's search result block, in an attempt
  that succeeded):
  the wire side of a failed attempt; `declared_path` turns the index of a tool an
  upstream names into the client's, for an Anthropic client's declared edits;
  `converse_location` finds where a Converse body carries a named field, a search
  result in its messages included; `effort_and_thinking` reads the sent
  effort level and thinking shape off the egress body per dialect (the
  Responses and Chat arms each cover the direct and the Mantle egress alike)
- `src/router/wire_response.rs` -- the response leg of the live wire check:
  `ResponseCheck` (public, opaque), carried on `DispatchMeta::response_check`
  from the serving attempt; the ingress renderer hands it the client document
  through `compare_body`, `compare_stream` or `compare_traced_stream` (which
  also traces both stream documents), diffed with `Leg::Response`, or traced
  only, uncompared, for a trace-only check; declares the router's own
  response edit (model relabel)
- `src/router/beta_withhold.rs` -- `withhold_betas_on_chain`,
  `withheld_betas_for_target`: per-target withheld client beta set
- `src/router/feature_filter.rs` -- capability pre-filter + strip-interceptor
  application: `filter_chain_for_request` (alias-chain pre-filter with the
  learned soft-drop tail; a learned `max_tokens` ceiling the request's
  `ExplicitLimit` fits, per `field_repair::ceiling_fit` against the lane's
  acting verdict value, leaves its target in place, and so do learned field
  refusals when they are the only learned reason to move it and pre-flight
  leaves none of them on the request, `preflight_answers_every_refusal`;
  `filter_chain_by_features` is its `cfg(test)` form with no request behind
  the keys), `RequestFacts` (that explicit limit plus the request, read for
  `LaneWire::left_out`: a hosted web search tool the target's
  body leaves out is not a feature it must support; nor is a freeform tool, or the choice lost with it, unless another
  usable target of the chain sends it, `freeform_keys_sent`), `LaneWire` (a
  lane's egress and upstream, which answer those tool questions for a dispatch
  target and for `field_answer.rs` alike; `left_out` -> `LeftOut`, `Search` or
  `Freeform`, names what the lane's body leaves out while the turn still runs),
  `unsupported_feature_for_target_within` (gathers each
  feature's inputs and maps the `capability_precedence` seam's `Resolution`
  onto route-away source, strip keys and admissions: `resolve_operator` runs
  over every feature before any claiming learned read, so an override drop,
  `force_supported`, the kill switch or a pinned beta key never claims a
  re-probe slot; `resolve_open` decides the learned tier; the seed is
  passed as None here; `beta_withhold` supplies it),
  `keep_targets_sent_a_required_search` (Complete and Stream only: removes
  a target that is not sent a search the client requires, before any claim),
  `may_leave_out_search` (whether a refused search is left out instead of
  moving the target, read by the filter and the repair alike),
  `beta_pinned_for_target`, `override_forces_supported`,
  `apply_strip_interceptor` (the pre-dispatch strip hook -> `StripDecision`),
  the `FilterSource`/`StripDecision` enums, and the
  `emit_feature_unsupported` helper. Ahead of the
  claiming pass, `refuse_if_excluded_everywhere` (Complete and Stream only)
  fails the request with `CapabilityUnsupportedEverywhere` when a non-field
  feature other than `MODEL_ACCESS` is `hard_exclusion_eligible` on every
  target and needed by each,
  read through the non-claiming `ProbeClaim::Peek` (a lapsed negative with a
  free slot is not
  eligible; one whose slot is held is), with a WARN and
  `rc_capability_hard_excluded_total`
- `src/router/hard_exclusion_tests.rs` -- the all-lanes refusal: eligible rows
  fail with the typed error and claim nothing, soft rows (inferred, pinned,
  `force_supported`, strip-eligible, count_tokens, lapsed with a free slot)
  keep the tail, a fail-fast leaves a sibling feature's slots untouched, and a
  router-level row learns the negative, decays it, dispatches one probe and
  restores the refusal on the same-capability rejection
- `src/router/hosted_search_routing_tests.rs` -- `#[path]` sidecar of
  `feature_filter.rs`: a hosted web search restriction applies to a target
  that is sent the tool or when the client requires search, over real egresses
  on mock upstreams; also re-probe claims and what a rejection teaches
- `src/router/search_need_routing_tests.rs` -- `#[path]` sidecar of the file
  above: which target serves a turn that requires search, offers only search,
  or offers it beside other tools, whole, streamed, counted, after a refusal
  and after a restart
- `src/router/search_unknown_refusal_tests.rs` -- `#[path]` sidecar of the file
  above: an optional search left out after a refusal nothing recognizes, what
  counts as recognized, and what follows the second attempt
- `src/router/search_result_block_tests.rs` -- `#[path]` sidecar of
  `search_need_routing_tests.rs`: Converse's search result block refused, sent
  again as JSON data, what is remembered and when no second request is made
- `src/router/effort_unknown_refusal_tests.rs` -- `#[path]` sidecar of
  `search_need_routing_tests.rs`: an effort of `none` left out after a refusal
  nothing recognizes, before an optional search is, and its one WARN
- `src/router/foreign_tool_routing_tests.rs` -- `#[path]` sidecar of
  `hosted_search_routing_tests.rs`: a tool that is no function on the Claude
  lanes: what an answer teaches where it was sent or left out, and that a
  restriction on it moves the turn either way
- `src/router/refusal_effect_routing_tests.rs` -- `#[path]` sidecar: the effect a
  read-only surface shows for a learned refusal, per lane, against what the lane
  was sent and which target served
- `src/router/forced_choice_evidence_tests.rs` -- `#[path]` sidecar: a reply
  clears (every provider kind, whole and streamed) or renews (the kinds whose
  refusal routectl recognizes) a learned `forced_tool_choice` refusal only when
  the body forced a call in its own format
- `src/router/freeform_routing_tests.rs` -- `#[path]` sidecar: a restriction on
  freeform tools or forced choices moves the turn on to the next target when
  one in the chain sends them, is set aside when none does, and neither teaches
  nor clears on what was not sent
- `src/router/capability_precedence_walk_tests.rs` -- one row per precedence
  tier driving `filter_chain_by_features` and asserting the walk's routing,
  strip and re-probe outcome equals the seam `Resolution` for inputs gathered
  independently on the test side
- `src/router/field_verdict_observability.rs` -- derives the currently ACTING
  field verdicts out of a `learned_capabilities()` snapshot, for live
  visibility rather than routing: `acting_field_verdicts(entries)` keeps only
  rows inside the field namespace (`capability_key_is_field_verdict`), still `Verdict::LearnedBroken` (not cleared), and excludes the one
  (phase, source) combination the learned-capability registry's own routing
  decision (`LearnedEntry::acting_decision`) treats as advisory-only -- an F3
  negative sourced from live traffic, which awaits a probe rather than
  routing away on its own. An F3 negative sourced from a probe carries
  routing authority and is included like any other acting negative. Matching
  rows map to the public `ActingFieldVerdict { state_key, feature_key, phase,
  source }`. Also owns the lossy-repair, budget-exhaustion, repair-chain and
  repairs-per-request tallies (`LaneTally`, `ChainStepTally`,
  `RepairDrawHistogram`) and their `Router` reads (`LaneLossyRepairs` via
  `Router::lossy_repairs_by_lane`).
  `Router::field_repair_counters() -> FieldRepairCounters` reads the same
  three atomics the repair WARN section of LOGGING.md documents
  (`repair_attempted`/`repair_succeeded`/`verdicts_learned`) without the
  metrics-snapshot DEBUG line, plus the two wrong-repair alarm halves off the
  shared canary registry (`outstanding_unconfirmed` /`disproved_requests`, see
  `src/field_canary.rs`), plus `preflight_actions` (requests a pre-flight
  rewrite modified, counted per adopted row at the one adoption site in
  `field_preflight::adopt_row`), `parser_unlocalized` and
  `field_named_no_row` (the two halves of an unresolved field rejection,
  split by `Router::unresolved_field_rejection`, called from
  `capability_learn::observe_field_parser_blindness`; a transcript-defect
  rejection also counts in `parser_unlocalized`; meanings on the
  `RouterMetrics` fields in `src/router/mod.rs`), plus the
  repair-chain and budget-exhaustion counters. Both alarm halves are
  reported together deliberately: the outstanding count is exposure that MIGHT
  later be disproved and the lifetime total is exposure that WAS, so either
  number alone reads as the other. Both are
  re-exported crate-root `pub` and
  consumed by `routectl-cli`'s `handlers::status::field_verdict_log` -- this
  module owns the "which learned rows count as acting" predicate so the
  cli-crate log and any future consumer cannot restate it differently
- `src/router/fidelity_status.rs` -- the router-owned fidelity read.
  `Router::fidelity_snapshot() -> FidelitySnapshot` is the coherent entry point:
  ONE learned-registry read feeds BOTH the acting-verdict derivation and the
  detailed rows, plus the repair counters, the per-lane lossy rows
  (`lossy_by_lane`), the budget-exhaustion and repairs-per-request
  observability, and the existing `ProbeSchedulerSnapshot`. That coherence is the reason the type exists -- four
  separate reads meant four moments, so an acting count could describe one
  registry state while the rows described another and a reader reconciling them
  could not tell a documented filter from a race. Its `PreflightBlockedReason`
  owns its OWN stable token table rather than reading the planner's internal
  constants: those are a debug vocabulary the planner may retune, and a rename
  there would silently change what every operator dashboard matches on. What keeps
  the two from meaning different things is that each variant is produced by
  consulting the planner's own predicate, not by paraphrasing its conditions.
  Carries `test-utils`-gated `plant_acting_field_verdict_for_tests` and
  `field_verdict_event_stamps_for_tests` (the latter READ-ONLY: it hands back the
  live generation and resident incarnation a cross-crate test must stamp an
  acknowledgment with, because a hardcoded pair would produce a refusal
  indistinguishable from a broken acknowledgment's) so
  cross-crate status tests can establish real registry state through the same
  `import_entries` plus canary-seed path a cold boot uses -- without it their only
  option was asserting over an empty row set, which a projection rendering nothing
  would pass. `Router::field_verdict_status()` remains as the standalone
  per-verdict read: ONE ROW PER RESIDENT FIELD VERDICT, acting or not -- an operator
  debugging why pre-flight is NOT firing needs the row whose blocked reason
  explains it, and a surface listing only acting rows would answer that question
  with silence. Each row carries the capability key and sanitized target, the transform
  class and its prefix-impact flag, provenance and phase, the confirmation count
  beside its class's `required_quorum`, a `PreflightBlockedReason`, the
  `CanaryPosture` with remaining eligible requests and last outcome, and the two
  exposure counts, reported in the PLANNER'S OWN precedence so the token names the
  first gate that holds. The two CONFIG-LEVEL gates come FIRST, because they refuse
  the LANE rather than the verdict: `CapabilityDisabled` is the global kill switch
  (`[capability] enabled = false`), so it holds for every verdict at once, and
  `UnsupportedLane` means the target's kind is not one field repair admits
  (`anthropic-api`, `bedrock`, `openai-compat`, `openai-responses`) or it has no attributable base URL
  (a forwarded credential read off the entry, a local hop, or no classifiable
  egress base URL) -- such a verdict is real but can never fire, so no per-key
  reason about it would be actionable. `MaskedByOverride` follows them, since it is
  about a specific capability on a lane the stage WOULD act on: an operator cell
  forcing the capability supported outranks any evidence, and its remedy is a config
  edit rather than more confirmations. `CapabilityWriterUnhealthy` follows the mask
  and precedes every EVIDENCE gate: durable capability persistence cannot be
  guaranteed, so learned pre-flight is suspended for every verdict at once -- but it
  is not a verdict gate, since every escape hatch a rewrite depends on (the durable
  clear, the purge, the confirmation) is itself a capability-event write, so a wrong
  verdict could not be durably retracted. Behind the mask because a masked row's
  fate does not change when the writer recovers; ahead of the evidence gates because
  reporting a confirmation shortfall would send an operator hunting evidence that
  could never help. Reactive forward-and-repair is unaffected, so a lane reporting it
  is still fully served. `CanarySuspended` is the one reason this
  surface distinguishes that the planner does not, because the planner folds a
  suspension into not-eligible while the operator action differs. A verdict whose
  transform class THIS build's table does not carry (a ledger row from a wider build)
  reports `not_eligible`: it is unactionable, not unblocked -- reporting it unblocked
  was the single most misleading value the field could carry. Both string fields are
  `sanitize_for_log`-SANITIZED: the registry is fed from a ledger this build did
  not necessarily write, so the read side must not assume a key's shape, and an
  uncapped or control-byte-bearing value on a log line is how a forged second line
  is injected. Every read is non-mutating, pinned by ONE WIDE behavioral
  observation: the per-identity canary state, the learned registry's own snapshot, the
  scheduler snapshot, and the registry's snapshot-read COUNT are captured before and
  after fifty reads and compared together, so any mutating entry point on any of the
  three is visible. That replaced a source-text guard over a fixed list of mutator
  names, brittle both ways -- it fired on prose explaining why a write would be wrong,
  and could not see a mutation reached through a name its list did not carry. The gated
  fixture, seeding, and instrumentation seams live in
  `src/router/fidelity_status_test_support.rs`, which keeps the production module
  focused and under the size ceiling: `test-utils`-gated, and absent from every
  release build because a production caller could otherwise mint a routing-affecting
  verdict, force a re-verification off-schedule, or hand a status reader a fabricated
  row. Pooled-seat identity is resolved MEMBER-FIRST: a `nick#member` state key's
  suffix is the provider entry a live `DispatchTarget` for that seat carries, so the
  kind, the override mask, and the prefix-impact opt-in all resolve against it while
  the base names the model tier. That order is load-bearing because a pool-backed
  model's own `provider_name` is the POOL, which is not a `[providers]` entry at all
  -- resolving through it yields a name no provider lookup answers, and every
  decision keyed on the pair then falls through to a default (measured: the kind
  resolved to the empty token, and the row reported `not_eligible` for a verdict
  pre-flight was rewriting traffic with). The fallback stays: a `#` suffix naming no
  provider entry resolves the base model's own provider. The same resolution serves a
  CONFIG-ONLY router (no resolved table installed -- a cold boot before install, or a
  Router whose provider build failed), which matters because an identity resolved only
  through the resolved table returns an empty nickname there, and an empty nickname can
  never match a model-scoped override or opt-in tier: the operator's own
  `provider:model` entry would read as absent on exactly the boot that restored the
  verdict. The class lookup goes through `field_answer::stored_class`, over
  `field_repair::transform_class_of_capability_key`, which mints each table row's
  key via the namespace constructor rather than stripping a prefix
- `src/probe_scheduler/vocab.rs` -- the scheduler's closed vocabularies and its
  operator-facing `ProbeSchedulerSnapshot`. Beyond the lifetime counters
  (including `clear_persistence_failures_total`) and `oldest_due_age` (how long
  the longest-waiting LEASABLE job has been due, `None` when none is) it carries
  two AGGREGATE status fields derived from state the scheduler already holds:
  `last_settlement` (the most recent settled free-probe outcome, recorded at the one
  release site so every outcome is reported whatever its arm goes on to do -- a
  DROPPED lease records nothing, since overwriting the last real answer with "a
  future was dropped" erases the signal) and `next_retry_in` (time until the
  EARLIEST backing-off job is leasable, `None` when nothing is, `ZERO` when a
  deadline already elapsed -- the two are distinct answers). Both are aggregate
  rather than per-lane deliberately: a per-lane history would be a store with its
  own bound, eviction rule, and reload carry, and the status question is narrower.
  `snapshot(now)` takes the clock so the queue counts and the deadline describe one
  moment under one lock acquisition
- `src/router/probe_lifecycle.rs` -- the scheduler incarnation and the bounded
  probe WORKER over the shared `Arc<ProbeScheduler>` on `Router`. Owns WHEN
  queued work runs and how it settles; the admitted-request activation seam
  belongs to `probe_payload_capture.rs`, and `activate_probe_plan` is the narrow
  seam between them. Nothing reachable from `Router::new`, config parsing, or
  `carry_over_learned_from` reaches either module, which is what
  makes "a lane activates only after its first admitted real request" a
  structural property rather than a convention.
  `publish_probe_incarnation` / `shutdown_probe_work` own
  retirement and cancellation. `run_due_probes` leases up to the CONCURRENCY
  BOUND first (not necessarily every due job -- one not taken waits for the next
  pass) and
  runs it with `join_all`, wraps each operation in `tokio::time::timeout` so
  expiry DROPS the future, and settles the outcome; it executes only the
  count-token free validator, the only class a plan names.
  `build_probe_request` builds the probe body: the
  seat's UPSTREAM wire id, one minimal constant turn, the closed-table field
  applied through the GROUNDED table's own carrier (`grounded_table_row`, so a
  test-only row is neither produceable nor consumable by a probe) plus the
  minimal canonical reasoning state the normalizer needs, each captured beta
  source reapplied to ITS OWN carrier, and the originating Claude-Code
  classification so the egress makes the same `is_non_cc` call. `max_tokens` is
  left to `apply_probe_payload`'s probe default.
  Classification
  is welded ACROSS crates: the header literal and the presence predicate live
  once in `routectl_core::identity::anthropic`
  (`CLAUDE_CODE_SESSION_HEADER` / `has_claude_code_session`), and both the
  router's capture and the egress's `is_non_cc` call it. The probe also sets
  `routectl_internal.background_probe`, which changes NO bytes and excludes it
  from the egress's client-traffic classification census -- a probe counted
  there would move the genuine-CC / non-CC ratio by an amount proportional to
  probe scheduling. Welded by a real wiremock header capture
  (`tests/probe_beta_wire.rs`) and by classification + census tests in the
  providers crate. A payload refused for any
  retention bound is COUNTED (`payload_refusals_total`) and diagnosed once per
  incarnation rather than skipped silently; the counter is SNAPSHOT TELEMETRY --
  nothing renders it to an operator today. A plan that runs out without settling
  is tombstoned by the scheduler and records nothing else.
  `probe_scheduler_snapshot()` is PURE and `pub`
  (the reload boundary tests read it across the crate boundary);
  `carry_over_probe_scheduler_from` ATTACHES the scheduler and incarnation
  TICKET. SETTLEMENT of a re-check runs under the `LearningAdmission` taken
  before the dial (`probe_admission_at`): an ACCEPTED count clears the
  negative only through `probe_clear_ack.rs`, decided at writer admission
  (`admit_probe_clear`; a closed lifetime queues nothing and retries) -- the
  version asked about is stamped before the dial, a negative replaced while the probe was out gets no clear, and the job
  resolves only after the acknowledgement reports the `cleared` row durable and
  the incarnation-guarded removal applied; otherwise it is `Retryable` with no
  tombstone and `clear_persistence_failures_total` counts it. Before the gate
  spends a rate token, the pre-dial recheck re-reads the seat's lane
  (`probe_entry_lane`) and dials only when `probe_lane_carries` holds: the lane
  is still the identity's kind and its view carries the probed row. A rejection
  the parser attributes to the very field under test as UNSUPPORTED, within
  the probed lane's view (`probe_failure_class::rechecked_field_rejection`),
  refreshes the negative in place (`refresh_field_verdict_admitted`, refused
  once the lifetime closed), hands its row to the writer through
  `ProbeClearAcknowledgement::admit_refusal`, and spends the free step
- `src/router/probe_clear_ack.rs` -- the CRATE-BOUNDARY contract for persisting
  a re-check probe's result, on the `capability_health.rs` pattern: the async
  `ProbeClearAcknowledgement` trait the writer-owning crate implements
  (`acknowledge_clear`, plus `admit_clear`: the synchronous writer admission
  run under the registry guard, returning the durability wait, and
  `admit_refusal`: the best-effort row of a refused re-check, a
  `FieldRecheckRefusedEvent`), the
  consuming `Router::with_probe_clear_acknowledgement` builder over an `Option`
  `Router::new` leaves absent (absent reads as NOT DURABLE, so no build path
  clears a negative in memory only), and the carry-over attach. The router
  bounds each wait by `PROBE_CLEAR_ACK_TIMEOUT`; expiry reads as not durable.
  `Router::admit_probe_clear` decides a clear under one registry guard
  (lifetime check, incarnation check, writer admission) and
  `await_probe_clear` polls the returned `ProbeClearDurability` after it
- (providers) `anthropic_api::is_client_traffic` -- excludes background probes
  from this lane's translation metrics, the unified-quota shared claim/log state,
  and thinking-cache writes; response-local metadata unaffected. Rationale in module docs
- `src/router/probe_payload_capture.rs` -- what an admitted request contributes
  to a probe, and the ONLY path into the queue. A probe is a RE-CHECK, never
  discovery: `ProbeFieldCapture::of` takes the attempt's count-validated
  closed-table fields BEFORE pre-flight (an acting negative is what makes
  pre-flight drop the field), and `on_admitted_request` -- called by all THREE
  walks immediately before their outbound call -- queues a re-check only for a
  field the lane holds an ACTING negative on, on a kind `probe_lane_kind`
  admits (the shared `field_repair::attributable_field_lane` narrowed to a free
  token count: `anthropic-api`, or an Anthropic-family model on `bedrock`).
  The beta context comes from the per-target `attempt_req`. `&self` bookkeeping
  only: dials nothing, awaits nothing
- `src/router/model_access.rs` -- a model one Codex account may not use:
  `is_model_refusal` (whole-answer match), `can_learn_model_access` (own
  stored login with its own account id, `own_codex_login`), `learn_model_refusal` /
  `clear_model_access_on_success` under `under_current_login`, and the
  `forget_model_access_of_seats` / `_of_changed_entries` reload hooks;
  memory only, no ledger row
- `src/router/probe_seat.rs` -- `ProbeSeat`, `probe_seat_for`,
  `probe_entry_lane`, `probe_lane_carries`: which seat a probe
  identity's lane names (the first resolved model or pooled member egressing
  that provider entry with that upstream, carrying the seat's credential
  `account` so a parked account refuses the probe before its model gate),
  whether a rejection from it is attributable, and whether that lane's view
  carries the probed row
- `src/router/probe_failure_class.rs` -- one closed mapping off the SHARED
  `routectl_core` classifier: what a failure means for free validation. Fails
  closed; reasoning in module docs
- (router) the PROBE PUBLICATION GENERATION PROTOCOL, in
  `src/router/probe_publication.rs`. The shared monotonic `probe_incarnation_ticket`
  is the authority: a publication draws from it and stamps the drawn value on
  itself. `shutdown_probe_work`
  advances the ticket to a terminal generation NO router is stamped with BEFORE
  clearing, which supersedes every live router at once and cannot be undone -- a
  shutdown that advanced to a value some router then stamped would be an ABA that
  reopened the resurrection window. Publication and shutdown are
  SYNCHRONOUS. Additive
  `publish_probe_incarnation_into(&Arc<Self>, impl FnOnce(Arc<Self>))` stamps and
  then invokes the store callback BEFORE returning, so the stamp-before-store
  ordering is a property of the protocol rather than a convention two call sites
  remember; a closure rather than a publication token because this crate must not
  depend on the caller's swap primitive and a token's correct USE is again a
  convention. The plain sync `publish_probe_incarnation` / `shutdown_probe_work`
  stay public and unchanged for compatibility
- `src/router/probe_publication.rs` -- `publish_probe_incarnation`,
  `publish_probe_incarnation_into`, and `shutdown_probe_work`: the short SERIALIZED transitions that move the probe
  lifecycle forward; a publication also stamps the Router's learning lifetime
  (`stamp_learning_lifetime_for_publication`) before the store. Each takes the shared lifecycle transition for its whole
  ticket/stamp-retire-clear/store sequence, because the ticket alone orders the
  GENERATION but says nothing about whether the rest of a transition has run --
  two could otherwise interleave their steps, most damagingly a publication whose
  STORE lands after a shutdown already cleared. Shutdown marks terminal and
  advances the ticket BEFORE clearing, so a publication that has not started reads
  terminal and does nothing; a later plain publish is a no-op and the CALLBACK form
  does not invoke its callback at all, so no store reaches a daemon that has
  stopped. The clear goes through `ProbeScheduler::cancel_all_and_retire_to`, which
  sweeps AND raises the retirement floor to the terminal generation in ONE critical
  section: a shutdown restamps no router, so admitted traffic racing it still
  carries the OLD generation, and clearing without moving the floor would admit
  that activation into a table just swept. Two separate calls could not close the
  window from outside. The public callback contract is documented on
  `publish_probe_incarnation_into`: one non-blocking, non-panicking store, no
  lifecycle re-entry. Split
  from `probe_lifecycle.rs` for file size: that module owns per-incarnation WORK,
  this one owns the generation that work is valid under
- `src/router/probe_lifecycle_state.rs` -- `ProbeLifecycleState`, one short
  `parking_lot::Mutex` plus a terminal-shutdown bit, shared across replacement
  routers by carry-over (the publishing and shutting-down routers are different
  objects, so a per-router state would serialize nothing). NEVER held across an
  await -- which is what distinguishes it from the withdrawn blocking exclusion: the longest step under it is a bounded
  in-memory sweep, so publication and shutdown still wait on nothing that can be
  slow. LIVENESS IS STRUCTURAL: `begin_publication` checks the terminal bit INSIDE
  its own acquisition and returns `Option<LiveLifecycleTransition>`, the opaque
  field-less token `publish_within` is typed on -- so "checked terminal" and
  "published" cannot be two acquisitions, because the only producer of the token is
  the checking call. No accessor hands the bit out without it, which is what a
  split check-and-reacquire would need. `begin_shutdown` is separate because
  shutdown alone must proceed when ALREADY terminal (it is idempotent). RE-ENTRY IS
  REFUSED BEFORE THE MUTEX: a thread-local marker, checked ahead of any
  acquisition and cleared on the token's `Drop`, turns a store callback that calls
  back in into an immediate no-op instead of a deadlock on a non-reentrant lock
- `src/router/probe_pass.rs` -- `Router::run_probe_pass()` and
  `ProbePassSummary`: the driver-facing entry point for one probe pass, which
  runs the due free batch to completion and reports how many validators ran.
- `src/router/probe_test_support.rs` -- shared fixtures for the probe sidecars:
  one `build_router` behind the per-shape wrappers (base URL, breaker
  threshold, RPM limit, lane count, model beta floor),
  `plant_eligible_verdict`, and the provider doubles
- `src/router/scripted_provider_test_support.rs` -- `ScriptedProvider`, the
  depositing test provider shared by the wire-rejection, rejection-location
  and declared-edit revert sidecars
- `src/router/probe_scheduling_tests.rs` -- activation and lifecycle from the
  scheduler side, plus the pre-flight/activation composition
- `src/router/probe_activation_boundary_tests.rs` -- the admitted boundary,
  every mirrored refusal, and the end-to-end pre-flight-strips-then-activates
  composition with its unstripped positive control
- `src/router/probe_worker_tests.rs` -- what the worker executes, settles, and
  refuses to spend, including an exhausted plan tombstoning with no further dial
- `src/router/probe_payload_seat_tests.rs` -- the probe body, the pre-dial
  recheck, and the real-normalizer thinking/beta weld
- `src/router/probe_payload_bound_tests.rs` -- the modeled display-value
  whitelist (the whole of the value rule -- there is no separate byte ceiling),
  the per-source beta count / per-token bounds and the combined total, the
  CR/LF/comma refusal, pre-bound count refusal, per-source dedupe, and total
  retained bytes under the LARGEST ACCEPTABLE payload. Also pins that a
  test-only closed-table row can be neither captured nor applied by a probe
- `src/router/probe_attribution_parity_tests.rs` -- all FOUR field stages
  (reactive carry, pre-flight planner, probe activation, pre-dial recheck) must
  reach the SAME attributability verdict. A behavioral parity TABLE, one row per
  provider shape (admitting: the production Anthropic default, a remote mirror,
  and under `bedrock` a Mantle sub-lane; refusing: loopback, forwarded
  credential, a reload-removed entry), each row driven through every stage on its own
  fresh router. Catches a stage narrowing or widening its verdict on a fact the
  table VARIES: base URL, forwarded credential, entry presence, Mantle
  sub-lane. The Mantle row is the one a raw base-url read gets WRONG, since it
  sets no base URL and egresses to the Mantle endpoint its region derives; its
  fixture rebuilds the entry on the `cloud` carrier and runs production
  validation so the entry is one an operator could write, then pins the base
  as non-loopback so the row cannot collapse into the loopback row. The
  loopback row alone is still repaired, with nothing claimed.
  `the_mantle_sub_lane_is_attributable_and_reads_its_own_allowlist` pins that
  lane's attributed base and its view (`max_tokens` alone, not the direct
  sibling's re-check row), and
  `the_pre_dial_recheck_dials_only_where_the_lane_carries_the_row` pins
  `probe_lane_carries` (no dial on the Mantle lane or for a re-kinded
  identity; the direct lane dials as the control). Scope limits, stated in the
  module doc: a decision keyed on another entry fact needs a new discriminating
  row, and a local check merely RESTATING part of the shared set changes no
  verdict
- `src/router/field_preflight_action_tests.rs` -- `include!`d fragment of
  `field_preflight_tests.rs`: the pre-flight adopted-row action counter and
  the one-WARN-per-request contract
- `src/router/field_preflight_member.rs` -- `include!`d fragment of
  `field_preflight.rs`: learned drops of `payload_extras` settings, on any
  lane, and of a client's carried members, on a fidelity lane. A `field:` key
  no closed row names resolves to a carried-member Envelope drop; where its
  verdict acts, `plan_one_member` clears the envelope gates and removes
  the member at that exact position through the repair arm's own removal,
  declares the Remove on a fidelity lane, and records `member_path`. A chosen
  region (`is_chosen_region`) is left in. Never canaried.
- `src/router/field_preflight_provenance_tests.rs` -- `include!`d fragment of
  `field_preflight_tests.rs`: the authorization-provenance record. Plants a
  verdict whose provenance is DISTINGUISHABLE on every axis the record reports
  (F2 rather than F1, `Probe` rather than `Live`, a confirmation count above both
  quorums) so a swapped or constant-wired field is visible -- at the fixture
  defaults two fields read `live` and the count reads one, and every permutation
  would pass. Covers the record on an acting decision, its ABSENCE on three
  refusals at different gate depths (including a masked cell, whose facts ARE
  readable -- the arm that discriminates a record filled from a later read), its
  presence on a `canary_restored` decision, the settled last-outcome and the
  non-default `in_flight` posture, both tiers rendering all five fields, and a
  log-hygiene sweep with a positive control
- `src/router/field_preflight_persistence_tests.rs` -- `include!`d fragment of
  `field_preflight_tests.rs`: the capability-persistence gate on the planner.
  Its fixtures deliberately OMIT the host's durability opt-in and construct the
  Router the way production does, so what they exercise is the shipped fail-safe
  default rather than an installed `false`. Covers the refusal of a fully eligible
  verdict with a paired positive control on the same planting, the gate's order
  against the operator mask and against the evidence gates (each with a control
  showing what a healthy writer reports instead), reactive forward-and-repair
  staying available on the same suspended router (planted LAPSED, so pre-flight
  refuses it whatever the writer's health), and the
  end-to-end dispatched bytes through a real walk
- `src/router/field_preflight_isolation_tests.rs` -- `include!`d fragment of
  `field_preflight_tests.rs`: child-process isolation with a parent deadline
  for tests whose threads may not terminate
- `src/router/field_preflight_effort_tests.rs` -- `include!`d fragment of
  `field_preflight_tests.rs`: a resident effort verdict rewriting the egress
  effort to its stored level, thinking byte-identical and nothing created on
  an effort-only request, the effort surface's wire pointers, and the chain
  through learned levels (two hops, a lapsed hop, two verdicts naming each
  other, one declaration at the effort pointer)
- `src/router/field_preflight_order_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: which target of a chain serves a request that
  carries a field the first one refused, and the body each target is sent
- `src/router/field_answer_agreement_tests.rs` -- `include!`d fragment of
  `field_preflight_order_tests.rs`: the action and effect a read-only surface
  shows for a learned field refusal, against what dispatch does on the same
  router
- `src/router/field_repair_chain_later_attempt_tests.rs` -- `include!`d fragment
  of `field_repair_chain_tests.rs`: the whole body a second repair, a
  same-target retry and a fallback to another format each send
- `src/router/field_repair_one_call_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a refused `parallel_tool_calls` repaired,
  learned, expired and retested, its loss counts per target, the unchanged chain
  order, and an operator's value removed and learned like a client's
- `src/router/field_repair_config_value_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a refused `payload_extras` value on each format,
  what is remembered, undone, reported and counted as a loss
- `src/router/field_repair_config_place_tests.rs` -- `include!`d fragment of
  `field_repair_config_value_tests.rs`: which place of the finished body a
  refused name is, and several refused config values in one request
- `src/router/field_repair_unknown_parameter_tests.rs` -- `include!`d fragment
  of `field_repair_config_value_tests.rs`: `Unknown parameter` refusals on Chat
  and Responses, of a client's member, a field routectl wrote or a config
  setting, and beside a web search
- `src/router/field_repair_input_member_tests.rs` -- `include!`d fragment of
  `field_repair_config_value_tests.rs`: a refused member of a Responses message
  item or of its part, left out, learned and left out of the next turn
- `src/router/field_repair_parser_tests.rs` -- `include!`d fragment of
  `field_repair_tests.rs`: the `parser_unlocalized` / `field_named_no_row`
  counters and their class gate
- `src/router/field_repair_sibling_tests.rs` -- child module of
  `field_repair`: a settling request whose field identity a sibling holds
  repairs its own attempt but commits nothing; on a loopback target every
  sibling is repaired and none commits
- `src/router/field_repair_local_tests.rs` -- `include!`d fragment of
  `field_repair_chain_tests.rs`: a local target is repaired again on each
  request, and a walk that cannot settle holds no re-probe
- `src/router/field_repair_local_forget_tests.rs` -- `include!`d fragment of
  `field_repair_local_tests.rs`: a request repaired on a local target teaches no
  learner however it ends, while the breaker and a remote target behind it
  behave as usual
- `src/router/field_repair_responses_param_tests.rs` -- `include!`d fragment
  of `field_repair_tests.rs`: parameter refusals on openai-responses (a
  `temperature` refusal names no row; a refusal naming an operator payload
  extra removes it and learns the field)
- `src/probe_scheduler/queue_status_tests.rs` -- `include!`d fragment of
  `queue_tests.rs`: the aggregate last-settlement and next-retry-in fields
- `tests/preflight_behavior.rs` -- REAL-DISPATCH proofs that the pre-flight
  pipeline does what it claims, asserted on the BYTES a provider received rather
  than on a decision record (a planner that recorded an acting decision and
  dispatched the original body passes every record-level assertion). Covers an
  acknowledged eligible verdict actually rewriting the request, the two
  feature-ABSENT controls that make that non-vacuous (no resident verdict, and a
  resident-but-unacknowledged one, both of which must forward the client's field
  verbatim -- without them an unconditional strip would pass), the counter and the
  single request WARN moving on a real rewrite, and a lane activating on its first
  admitted request and running FREE validation. Lives in this crate rather than the daemon e2e suite
  for a structural reason the file states: pre-flight and probe activation both
  refuse a target whose base URL names a local hop, and every in-process HTTP mock
  binds loopback -- so a wiremock-backed daemon test would assert over a lane where
  the feature is CORRECTLY inert and would pass with the pipeline deleted. Same
  constraint, same workaround as `tests/probe_beta_wire.rs`: the real router on a
  remote-looking base URL behind a provider that answers in-process
- `tests/probe_beta_wire.rs` -- the OUTGOING `anthropic-beta` header a probe
  sends must equal the admitted request's, captured off a real wiremock request
  (client flags leading, the operator floor unioned after the provider's own
  `header_extras` betas). Two stages, because the router refuses to
  activate for a loopback base URL: the real router yields the two canonical
  requests, then a real `AnthropicApiProvider` emits headers from them
- `tests/synthetic_field_rows.rs` -- the synthetic rewrite and re-check
  field-repair rows reach a Router only through
  `Router::with_synthetic_field_rows_for_tests`. Built with `test-utils` on and
  `cfg(test)` off -- the shape of any build that unifies the feature -- it pins
  that a Router without the seam repairs nothing through the synthetic rewrite
  row (one attempt, the client's value untouched), with the seamed Router's
  rewritten retry as the positive control
- `tests/rejection_fixtures.rs` -- every file under
  `tests/fixtures/rejections/<dialect>/` is the `{note, status, lifted_type?,
  body}` shape `scripts/capture-rejection.sh` writes, under a dialect from its
  closed set, with a note that opens with its evidence tier (tier 1 names the
  dialect it was captured on, tier 2 cites a public URL, as vendor-documented or a
  quoted public report) and a body that is that
  dialect's error envelope (Anthropic `{type:"error",error:{type,message}}`,
  bedrock-runtime flat `{message}`, OpenAI `{error:{message,type,param,code}}`)
- `tests/effort_capture.rs` -- welds the effort rejection fixtures to their
  capture record `tests/fixtures/effort_capture.json` across the four request
  dialects (Messages, Invoke, Converse, Responses): status, verbatim message,
  note naming model and capture date, lane per directory, `request_shape`
  roots, and the sent effort level and thinking shape each read at its
  dialect's own wire path and no other
- `tests/pool_member_refusal.rs` -- a pool member with a missing or malformed
  credential reference refuses the build, one message naming every refused
  member with its own rule; a member the store refuses is kept as a
  placeholder seat, and no build event at any level carries the store's text
- `src/router/probe_terminal_state_tests.rs` -- tombstones, their own capacity
  bound, stale settlement, and the lane's last-outcome stamp
- `src/router/probe_breaker_tests.rs` -- breaker non-interference: a probe
  never credits or debits the lane's client-traffic breaker
- `src/router/probe_half_open_tests.rs` -- carried half-open ownership
  (including at `Router::admit`, where a probe's drop must not free a client's
  claim) plus the deferral and what a declined probe does not consume
- `src/router/recheck_backstop_tests.rs` -- a re-check-owned negative whose
  re-check job is tombstoned keeps acting until `expires_at +
  RECHECK_BACKSTOP`, then lapses into the generic re-probe (explicit
  forward-derived `Instant`s)
- `src/router/capability_health.rs` -- the CRATE-BOUNDARY contract for the
  capability-persistence gate: the `CapabilityPersistenceHealth` trait (one
  synchronous `capability_writes_durable()`, consulted per considered row on the
  dispatch path, so an implementation reads already-maintained state rather than
  probing storage) and the optional installation the Router holds. WHY IT GATES
  LEARNED PRE-FLIGHT: every escape hatch a pre-flight rewrite depends on -- the
  durable clear a disproving canary performs, the operator purge, the
  confirmation acknowledgment -- is a capability-event WRITE, so while those
  cannot be guaranteed a verdict that turns out wrong cannot be durably
  retracted (the in-memory suspension lasts only until restart, and the next
  boot's replay restores it). REACTIVE FORWARD-AND-REPAIR IS UNAFFECTED, which
  is the whole asymmetry: it acts only after an upstream rejection, so its
  evidence is in hand on the request it serves and needs no durable record.
  `Router::with_capability_persistence_health` is a CONSUMING builder over an
  `Option` `Router::new` leaves absent, and absent reads as NOT GUARANTEED --
  so a build path that forgot the wiring suspends pre-flight rather than
  permitting it. `Router::capability_writes_durable()` (crate-internal) is THE
  one predicate both the planner and the status surface ask. Carried across a
  reload by `carry_over_learned_from`, because both generations submit to the ONE
  writer whose health is one fact. `with_capability_writes_assumed_durable_for_tests`
  is a NAMED `cfg`-gated opt-in rather than a `cfg(test)` flip of the default, so
  the production and library-test defaults are one value and no test exercises
  the gate's absence by accident
- `src/router/capability_learn.rs` -- learned-capability observation, expiry,
  and snapshot: `CapabilityLearnEvent` (the ledger event),
  `observe_for_learning` (the 400/422 capture gate: kill switch + status +
  forwarded-credential + resolve, then delegates; the event's `remapped`
  field is always `false`, kept for the ledger shape), `commit_learned_observation`
  (the resolved-capability mint pipeline split out of it --
  request-membership, force_supported mask, probe-settle, per-request dedupe,
  the mint + phase-carrying learn WARN + `CapabilityLearnEvent` ride-along
  (`ride_out`, this module's one exit for a first refusal and a refused re-probe),
  and the F2-specific mint gates: an F2 feature-naming candidate mints ONLY on
  self-identifying evidence of a deterministic request fault --
  `f2_evidence_is_mintable`/`f2_class_is_deterministic` pure predicates -- and
  never when an F1 negative for the same capability was already seen earlier
  in this attempt chain via the cross-lane `LearnDedupeKey::F1Seen {
  feature_key }` marker; a same-chain-F1 F2 candidate is dropped with a
  suppression WARN + `f2_same_chain_suppressed_total` deduped cross-lane on
  the capability (`LearnDedupeKey::F2Suppressed`), the reverse F2-then-F1
  order self-heals; an F1 negative records F1Seen only once it ACTS (a
  self-identifying F1 on its first observation, an inferred F1 once
  corroborated -- a still-pending inferred F1 must not mask a stronger F2) and
  a re-probe that reconfirms a resident acting F1 (`settled_negative_phase`)
  counts too; acting mints bump the phase-split
  `learned_negatives_f1_total`/`_f2_total`),
  `settle_probe_rejection` (settles a `ProbeRejection` against the held
  re-probe; a backed-off negative rides out under `RECHECK_REFUSED`),
  `observe_bedrock_validation_drift` (WARN +
  `bedrock_validation_unmatched_total` counter, deduped once per request per
  target, when the matcher attributed no capability yet the rejection was a
  flat bedrock `ValidationException`), `observe_feature_naming_drift` (DEBUG +
  `feature_naming_unmatched_total` counter, deduped once per request per
  target, when a deterministic feature-carrying 400/422 against a provider
  that HAS a feature-naming table matched no template -- gated via
  `capability_matcher::has_feature_naming_table` so it never fires on
  tableless providers),
  `expire_learned_on_override_change`/`override_identity_for` (targeted expiry
  on override-cell change, only when the change applies to every nickname on
  the entry's lane; a one-nickname change is left to the per-target filter),
  `learned_capability_snapshot` (each row carrying the value restated for its
  incarnation) and `learned_seed_clear_snapshot` (the status read-model), and
  `learned_replay` (the crate-internal `&self` delegate handing
  the dispatch arm the `ReplayLearnRegistry` for its carry-slot claim). Every
  teaching entry point (`observe_learned_capability`,
  `observe_verified_capability`, `clear_learned_capability`, the mint) goes
  through `Router::learning_admission` and answers `Stale` with learning
  disabled or its lifetime closed
- `src/router/beta_report_learn.rs` -- learning from the engine's beta repair:
  `install_beta_assembly` (fresh `BetaAssemblyReport` slot per provider call)
  and `settle_attempt_success` (`beta:<flag>` negatives for the flags the
  repair withheld, a `BETA_ACCEPTED` verified positive for an accepted
  re-probe, under the probe's `LearningAdmission`; a closed one records
  nothing and releases the claim)
- `src/router/capability_observe.rs` -- response-evidence observer: the
  SUCCESS-arm mirror of `observe_for_learning`, run inline on the terminal
  successful NON-STREAMING response (the streaming arm hands its scope to
  `stream_evidence.rs` instead). `Router::evidence_scope_under(admission,
  req, sent, ...)` builds the attempt's `EvidenceScope` (public, not `Clone`:
  settles at most once) under the attempt's `LearningAdmission`: feature keys
  from the client's `req`, `DetectorContext` from the `sent` request, and
  `UntranslatedCapabilities` folding both the tool reasons and the egress's
  withheld controls (`take_withheld_capabilities`) out of detection, and
  (`of_attempt`) each hosted web search and freeform tool key by whether the
  body carried it;
  `Router::observe_response_evidence(scope, resp, EvidencePolicy { admit_suspect
  }, events) -> bool` reads a response against it (`false` when this
  Router's config refuses the scope). `CapabilityObserveEvent` (the additive
  `DispatchMeta.capability_observations` ride-along row: capability_key,
  evidence_class, direction, tier, source + state_key, provider_kind,
  request_features -- the columns a later warm-rebuild replays; NO ledger
  write, mirroring `CapabilityLearnEvent`), `observe_capabilities` (the
  `cfg(test)` scope-then-read entry the observer tests drive),
  `admit_observation` (stage-two admission with `now` +
  `EvidenceSource::Live`: `observe_positive` for a Verified positive,
  `observe_reporting_admitted` at `FailurePhase::F3`/`SignalTier::Inferred`
  for a suspected absence, which persists a still-pending first suspicion's
  row without WARN or metric; on an acting outcome emits a structured WARN -- token + state_key
  only -- bumps `RouterMetrics::verified_working_total`/`f3_suspect_total`,
  and rides the event out on `meta`; a same-verdict positive refresh bumps
  the counter only, so ledger rows scale with transitions, not traffic). Pure `DetectorContext` derivation
  helpers: strict-output via `derive_feature_keys` STRUCTURED_OUTPUT
  membership, `schema_required_keys` (top-level `required` from
  `output_config.format.schema` or a strict tool's `input_schema`),
  `forces_web_search` (bounded `tool_choice` directive read; a general force
  counts only when every offered tool is web search),
  `reasoning_requested` (`ReasoningConfig::requests_reasoning`),
  `cache_requested`
- `src/router/stream_evidence.rs` -- streamed response evidence:
  `StreamEvidence` (public, opaque), carried on
  `DispatchMeta::stream_evidence` from a successful streamed attempt that
  yielded an `EvidenceScope`; its clones share one take-once scope slot.
  `wrap` folds each Ok chunk (`EvidenceFold`: choice count, last
  finish_reason, merged usage, reasoning / tool-call / search-evidence flags,
  text only for strict output; one `STREAM_EVIDENCE_BYTE_CAP` budget covers
  the kept text, the last finish_reason and the serialized usage
  `server_tool_use`, charged before each is retained; a second choice or
  overflow spoils it) and records the natural end only when the inner stream
  returns None with no Err seen; `settle` reads the minimal response through
  `observe_response_evidence` on the caller's Router and returns whether the
  detectors read it (false when spoiled, unended, already taken, or refused
  by that Router's config)
- `src/router/stream_commit.rs` -- the streaming dispatch helpers
  `StreamAdapter` calls:
  `try_stream_with_first_content` (pre-content guard: buffers content-free
  leading chunks -- a `delta.role` opener, id/model metadata -- bounded by
  `MAX_PRECONTENT_CHUNKS` and the first-content timeout, until
  `is_content_bearing` commits the provider; chunks matching
  `precontent::is_empty_reasoning_only` do not count toward the cap and each
  consecutive run is buffered as one; carriage-only chunks
  (`precontent::is_carriage_only`) have their own bound,
  `MAX_PRECONTENT_CARRIAGE_CHUNKS`; its overflow and closed-before-content
  errors append `precontent::precontent_summary` of the buffered kinds; with
  the caller's `AttemptOpening` slot installed, its per-attempt `AttemptGuard`
  is offered each Ok pre-content chunk's `opening_usage` and committed at
  first content, without releasing any buffered chunk; a stream that closes
  before content is the answer when `precontent::ends_refused_or_cut`: it
  commits and yields the buffered chunks; pinned in
  `src/router/empty_ending_tests.rs`) and
  `wrap_with_breaker_accounting` over a `BreakerSlot` (settles a post-content
  error frame once through the shared `classify` + `breaker_outcome` rule, logging
  any `breaker_transition`; also the STREAMING quota seam, offering each Ok
  chunk to the armed `quota::feed::FirstChunkFeed`)
- `src/router/capability_owner_sweep.rs` -- `owns_learned_entry` (does this
  Router's config own a `RecordedLearnedEntry`) and
  `sweep_unowned_learned_entries`, which removes (through the generation
  barrier, addressing only the version recorded under the snapshotted kind)
  every lane-keyed entry whose provider entry this config dropped or
  configures under a kind other than the one the ENTRY recorded, resetting a
  dropped field verdict's canary state; same rule as boot replay via
  `capability_owner::owner_decision`. Run by `carry_over_learned_from` on
  every reload. `with_restated_value` fills the recorded row's `LearnedRegistryEntry.value` with the
  field verdict's value at the snapshotted incarnation, only for a row whose
  repair row writes one (every catalog key and every drop restates with none).
  `begin_moved_addresses(previous)`, run at a config reload's commit point,
  drops what was learned about each entry whose address changed or that is new
  (a `model_access` restriction is left to the reload) and returns the
  `MovedAddresses` the usage writer is handed
- `src/router/capability_purge.rs` -- operator-initiated purge of ONE
  `(StateKey, capability)` learned entry, as a TWO-PHASE protocol whose ORDER is the contract (a purge is
  a memory mutation plus a SQLite transaction, and the transaction must not be
  awaited under a registry lock, so it cannot be one step):
  `Router::reserve_learned_capability_purge` captures
  the entry and LEASES the key while LEAVING it resident and acting, returning a
  `PurgeOutcome` (`Reserved(ReservedPurge)` / `SeedLift(ReservedSeedLift)` /
  `Absent` / `Busy` / `Stale`, because "already gone" is not "the entry is
  held for now" (`Busy`: another purge's
  lease, an unsettled re-probe, or an admitted-but-unsettled boundary);
  `Stale` is retained vocabulary with no current producer;
  `SeedLift` is a seeded
  `beta:` cell with nothing resident and no marker yet, whose `cleared` row, at
  an incarnation reserved for it, commits before `Router::finalize_seed_lift`
  records the marker (none, returning `false`, when the provider entry got
  another address meanwhile), and `Router::abandon_seed_lift` records nothing);
  the caller commits `ReservedPurge::settlement`
  durably (`UsageHandle::admit_capability_batch` + `BatchReceipt::await_outcome`,
  never a best-effort send) holding NO lock; and only on a committed
  acknowledgement, or one superseded by an address change (which then removes
  nothing), does `Router::finalize_learned_capability_purge` remove the
  entry, release the lease, and emit the one content-free `purge` audit record.
  Every other outcome goes to `Router::abandon_learned_capability_purge`, which
  releases the lease, removes nothing, and logs
  `purge_abandoned`; `Router::audit_absent_purge` audits the no-op so an operator
  can tell it from a removal. `ReservedPurge::generation` carries the EFFECTIVE
  generation out of the reservation, so the settlement is stamped with the
  generation the removal runs under rather than a value sampled across a possible
  boundary. The provider kind that normalizes the registry key is derived
  HERE from the config tables (the lane's own provider entry first, then the
  runtime-key readings for a key that is not a lane; empty = identity
  normalization for a provider entry the operator has since removed) rather than accepted
  from the caller, so no caller can address a key the learn path never minted.
  That kind is also the registry key's kind half, so a purge clears the current
  owner's version only; another kind's stray version is left to the owner sweep.
  Learned entries only: never the override registry.
  `finalize_learned_capability_purge` also drops the purged key's resident
  canary/quorum state (`FieldCanaryRegistry::reset`, see `src/field_canary.rs`)
  when the removed key is field-namespace, the same reset a probe-settled
  clear performs -- otherwise a later re-learn of the purged identity would
  inherit a stale cadence, claim, or confirmation count from the incarnation
  the operator just removed
- `src/router/capability_cleared.rs` -- `CapabilityClearedEvent`, the additive
  `DispatchMeta.cleared_capabilities` ride-along row (state_key,
  capability_key, provider_kind -- the registry key of a resident negative a
  successful re-probe cleared in memory). Collected ONLY at
  `LearnedProbeGuard::settle_success` (a same-capability rejection refreshes
  with backoff, a drop records a transient error -- neither clears), threaded
  onto the meta at the `dispatch.rs` success arms so the usage-capture layer
  persists a `cleared` ledger row and a warm rebuild removes the same resident
  negative on boot rather than resurrecting it; NO ledger write here,
  mirroring `CapabilityLearnEvent` / `CapabilityObserveEvent`
- `src/router/cache_plan.rs` -- the pure-read auto-cache request plan and
  the transactional per-attempt placement it feeds (`cache_target_gates` ->
  `CacheTargetGates`, `apply_auto_cache_placement`, `place_front_marker`):
  `AutoCacheRequestPlan` (per-request frozen-floor / volatile-veto /
  global-switch gate plus the `front_slot: Option<FrontSlot>` anchor fact
  from `front_breakpoint_slot`, built once), `CacheInjection` (variants ->
  stable `strategy_str()` decision tokens, incl.
  `auto_skipped:no_placement_region` for a front marker with no anchor; the
  spellings come from `routectl_core::cache_decision`, not literals here) and
  `CacheDecision { front, terminal }` (the per-marker outcome pair). Byte
  identity is documented per-TARGET, not per-request: placement
  also reads the per-target `CacheTargetGates`. The
  placement CALL (`apply_auto_cache_placement`) stays in the dispatch
  walk
- `src/router/precontent.rs` -- content-free labels for chunks the
  streaming pre-content guard buffers: `is_empty_reasoning_only` (the
  uncounted single-choice thinking-liveness shape), `is_carriage_only` (a chunk
  whose only payload is same-dialect carried members, Chat chunk and choice
  members included), `precontent_kind` (role >
  empty_text > empty_reasoning > finish > usage > upstream_meta >
  empty_choices > other) and `precontent_summary` (ordered run-length
  list, e.g. `role, empty_reasoning, usage x2, finish`) appended to the guard's
  errors, pinned in `src/router/precontent_guard_tests.rs`;
  `ends_refused_or_cut` (every finished choice was refused, blocked or cut at
  the output limit) and `finish_reason_words` (the fixed words the
  closed-before-content error and log line name), pinned in
  `src/router/empty_ending_tests.rs`. Classification ignores the refusal mark
- `src/router/prefix_rewrite.rs` -- the pure prefix-rewrite detector:
  `fingerprint_prefix` (FNV-1a over system + tools + `messages[0..len-1]`,
  newest turn EXCLUDED because it grows every turn by construction, cache
  markers left out, reusing `fingerprint::fnv1a_hash`) plus `PrefixRewriteStore`, a bounded
  4096-session LRU behind a `parking_lot::Mutex` keyed by the inbound session
  key ALONE (not a (session, provider_kind, model) triple -- a fallback hop must
  not mint a phantom epoch) storing `(prefix_len, fingerprint, epoch, compactions)`.
  `observe` classifies a turn into `EpochEvent` {Stable=0, Rewritten=1,
  Reseeded=2}: a grown-or-equal prefix recomputes the fingerprint over the
  OLD region and reads equality as pure append / mismatch as an in-epoch
  rewrite (reseed + epoch++), while a SHORTENED prefix is recognized by
  length alone as the compaction shape (reseed + compaction count, never a
  rewrite verdict). Structurally disjoint from `usage_capture::is_cache_thrash`
  -- this module fingerprints bytes (cause) and never reads cache usage (symptom).
  Also owns the dispatch-path wiring: `Router::observe_prefix_epoch` (called
  ONCE per client request above the walk's chain loop, so no per-target state reaches
  the emission path and the detector can never influence marker bytes) stamps
  `DispatchMeta.prefix_epoch_event` and, on a rewrite only, emits the
  `cache_prefix_rewritten_in_epoch` INFO via `log_prefix_rewritten`
  (`PREFIX_REWRITE_EVENT`) -- salted session-key hash + prev/current lengths +
  epoch, deduped per-process by the `Router.prefix_rewrite_logged` latch. A
  request with no session key, or only a derived one, records no state and no line. The store's
  classification fingerprint runs OUTSIDE the LRU mutex (it serializes a whole
  request history) and the commit re-checks the baseline it compared against,
  re-running when a concurrent observation advanced it.
  `carry_over_prefix_epochs_from` SHARES both `Arc`s -- the store and the
  rewrite-line latch -- rather than copying entries, so an observation racing the router swap
  is neither lost nor reclassified against a stale baseline, and
  once-per-process holds literally across a reload
- `src/router/credential_park.rs` -- account credential park, router side:
  `CredentialAccounts` (the `Router.credential_accounts` map of
  `AccountCredential` records keyed by `seat_pool::credential_account`, so a
  park observed through one model refuses every model on the account; lock
  order is the account map before any `ProviderState` slot, never the
  reverse); `credential_account_for` / `direct_target_account` (the one
  account derivation for a target, keyed off the operator entry's forwarded
  fact) and `account_park` (copies the park out before any slot lock); parks
  an account when a terminal rejection (or a terminal auth refresh) carries a
  typed `UpstreamReason`, never for a probe or a forwarded credential (no
  account), and only in the credential generation the attempt was admitted
  under; `under_current_generation` runs a closure only while an account's
  generation is unchanged; the unusable-credential mark: `acquire_credential_generation`,
  `mark_credential_unusable` (applies only in the acquired generation),
  `credential_refreshed_in_generation` (a successful refresh starts a new
  generation and clears an expired mark) and `mark_unusable_on_refused_refresh`;
  `settle_seat_success` records the breaker success under the admission's
  breaker epoch and, in the same credential generation only, lifts the
  account's park under both locks, returning the epoch now held;
  `lift_credential_parks(accounts)` resets the named accounts (lifts the park,
  clears the unusable mark, advances the generation) returning one
  `AccountReset` each, `lift_oauth_credential_parks` restricts that to OAuth
  seat accounts (credentials reload) and `lift_entry_credential_parks(previous,
  next)` resets only the `[providers]` entry accounts whose entry was added,
  removed or changed across a config reload, skipping an account this Router
  holds as a placeholder seat; `note_ready_placeholders` answers once per
  account whether a placeholder's stored token became usable, and
  `known_pool_members` / `install_known_pool_members` let the rebuild that
  follows take over every other pool login unread; `log_gate_refusal` logs a
  park or unusable refusal at DEBUG and every other gate kind at WARN;
  `parked_seat_error` / `unusable_seat_error` build the
  `Error::LocallyUnavailable` refusal (`account_parked` with the remaining
  wait, `credential_unusable` with none), `refuse_placeholder_seat` logs and
  returns a placeholder seat's refusal for the walk to fold, and
  `merge_gate_refusal` folds a gate refusal into the
  chain's running error, keeping the first real error and, between local
  refusals, the higher-priority reason and the earliest known wait; the walk
  walks past a parked or unusable seat (`CREDENTIAL_PARKED_GATE_KIND`,
  `CREDENTIAL_UNUSABLE_GATE_KIND`) on every surface and ends a token count on
  a breaker or RPM refusal (`DispatchSurface::gate_refusal_walks`)
- `src/router/credential_park_slotless_tests.rs` -- `#[path]` sidecar: the
  account gate refuses a live park or unusable mark even for a state key with
  no model slot, and a slotless admission carries the account's credential
  generation so a reset fences its settlement
- `src/router/seat_transitions.rs` -- the seat-transition log lines: one WARN
  `seat_unusable` when a credential account becomes unusable (or its cause
  changes) and one INFO `seat_recovered` when a reset or a successful refresh
  clears the mark, each naming the pool and member with the pool's live
  eligible / configured counts; logged at the mark / reset API only
- `src/router/outcome_rule.rs` -- the failure-outcome rule, built around
  `decide(&Failure, policy, reset_hint, &RequestWalk) -> Disposition` (scope,
  `BreakerOutcome`, `SameProvider { No, Retry { sleep_floor } }`, the
  request-scoped `Exclusion`s from `exclusions_for` (a model-scoped context
  window excludes the upstream id, `Exclusion::Upstream`; any other model
  scope the `[models]` entry), the recognized `ScopeRow`, `Next { Walk,
  Terminal }`; `Disposition::after_breaker` drops a retry once the seat's
  breaker reads open, `without_retry` drops it after a failed renewal,
  `is_passing_login_failure` names the failure that lets every surface move on
  to the next target, `record_on` writes the retry, exclusions and row onto the
  walk and counts an endpoint- or model-scope failure as request-caused). The scope comes from a recognized `ScopeRow`, else a typed credential
  reason (account), else a native 400/422 (the target when it refuses the
  model for one account, model when it names a model limit, else endpoint),
  else the target; only a retryable target-scoped failure on
  a completion retries the same target, under the request-wide class cap;
  `[retry.classes]` only narrows; a probe never retries, is fenced to its
  chain run and never dials the failed seat again. Also owns
  `INLOOP_RETRY_AFTER_CAP`, `rate_limit_reset_hint` (clamps an
  `Error::Upstream.retry_after` to the configured ceiling; a zero hint is
  `None`), `retry_cap_for`, `breaker_outcome(err, class, reset_hint,
  is_probe) -> BreakerOutcome { None, Debit, Park }` (a native 400/422 never
  debits, a probe's native 429/529 leaves the breaker alone, park only a
  non-probe hint above the cap), and the class-decoupled `class_debits` set
  (`pub` and re-exported at the crate root, so the `/status/config` panel
  reports each class's `debits_breaker` from this ONE definition); tests in
  `outcome_rule_tests.rs` and `outcome_rule_decide_tests.rs`
- `src/router/breaker_transition.rs` -- the INFO transition lines
  `breaker_opened` / `breaker_parked` / `breaker_closed` (event token and
  sanitized, quoted `state_key`, plus `cooldown_ms` on a park), emitted by `runtime_gate`, `credential_park`
  and `stream_commit` when a settle changes the circuit's state
- `src/router/runtime_gate.rs` -- breaker/RPM gate + probe-slot admission
  RAII: `admit_client`/`admit_probe` (take the target's credential account;
  `admit_locked` checks the account's unusable mark, then its park, first, so
  either refuses before the slot is locked with no RPM token or half-open
  claim spent, then runs the model gate under the park;
  `admit_slotless_account` applies the same account gate to a target with no
  model slot; every refusal is an `Error::LocallyUnavailable` carrying its
  `EligibilityReason` and known wait; admission returns the half-open
  ownership guard, which also carries the account's credential generation
  read in the same critical section; `admit_dispatch`/`admit_probe_dispatch`
  survive only as test seams resolving the account from a state key), the
  `record_failure_opened`/`park_provider`
  breaker-accounting methods, `apply_breaker_outcome` (applies a
  `BreakerOutcome`, returning whether a debit opened the breaker plus the
  `breaker_effect` label), `force_open_breaker`/`breaker_open_for`, the
  `ProbeSlotGuard`/`ProbeAdmission` (carrying the granting
  `LearningAdmission` and `ProbeClaimId`; a closed-lifetime settlement only
  releases the slot, `emit_closed_probe_settlement`)/`LearnedProbeGuard`/`ProbeAdmissionSet`
  RAII guards (`LearnedProbeGuard::settle_refused` settles a same-capability
  rejection into a `SameCapabilitySettlement`: `Applied`, `Stale`, `HoldLost`
  when the request no longer holds the re-probe, or `NoMatch`;
  `LearnedProbeGuard::release_untested` lets one go that was not tested;
  `ProbeSlotGuard::release`/`owns_slot` free only an owned
  slot; `ProbeSlotGuard::settle` picks release or disarm from the applied
  `BreakerOutcome`; Drop-settles the probe slot on every outcome incl. cancellation), and
  `emit_probe_settlement`/`is_probe_request`
- `src/router/state_slots.rs` -- runtime-state slot ownership: `SlotOwner`,
  `claim_state_slot`, `state_slot_refusal`; the per-slot tuning stamp
  (`stamp_tuning` / `tuning_for`) every dispatch deadline reads; and the
  request-limit counts by model (`count_for_limit`, `request_limit_status`)
  with the place the limit is set in, read from those stamps
- `src/router/placement_record.rs` -- the pace placement record and its
  counters: `PlacementRecord` (`to_value` renders the `extra.placement`
  JSON: `rule` `pace_v1`, `event`, `arm`, `seat`, `trigger` on a move),
  `PlacementEvent`, `PLACEMENT_RULE`, and the router-instance
  `PlacementCounters` (births by arm, moves by trigger, cap-forced moves)
- `src/router/tool_change_repair.rs` -- the mid-conversation tool-change
  repair: `is_tool_changes_rejection` (the exact Bedrock refusal of
  `tool_addition` / `tool_removal` blocks), `carries_tool_changes`, and
  `strip_and_declare` (the stripped retry's request edit). The engine's
  `ToolChangeProposer` proposes it; `learn_repaired_tool_removal` mints the
  `tool_changes` negative only after the stripped retry succeeds
- `src/router/search_repair.rs` -- leaving a hosted web search out of a turn
  that runs without it: `leave_out_search` (every search tool wherever the
  client declared it, and allowed-tools entries naming one),
  `leave_out_and_declare`, `requires_search`, and `sent_search_keys` and
  `removable_search_keys`, which the proposers read. The strip hook uses it before
  sending, `try_leave_out` after a refusal
- `src/router/allowed_list_routing_tests.rs` -- `#[path]` sidecar: a list of
  allowed tools from the router to the body, when its search is removed and when
  a target refuses the call it demands
- `src/router/search_repair_tests.rs` -- `#[path]` sidecar: what is removed
  and where the removals are declared
- `src/router/stored_logins.rs` -- the logins a router dispatches on that are
  not stored or whose file cannot be read: `read_logins` asks
  `SecretStore::stored_login` for each at build, `Router::install_login_readings`
  and `Router::settle_stored_logins` keep the account marks in line with them. A
  login found gone starts a new credential generation, so an outcome still in
  flight from it is stale. Tests in `stored_logins_tests.rs`
- `src/router/sticky.rs` -- sticky seat ordering + capacity snapshots:
  `sticky_seat_order` / `sticky_seat_placement` (resolve session pin ->
  gather non-mutating per-seat `capacity_snapshot_for` reads -> read pace
  standings for the upstream model only when a pick is made, a birth or a
  move -> `seat_pool::sticky_least_loaded_order` -> apply the pin write),
  `keyless_seat_order` (a keyless request placed as a birth, no pin),
  `birth_standings` / `seat_standings` (per-seat `Standing`s, EMPTY for a
  dormant pool), `gather_capacity_snapshots`, `record_placement` (the
  `PlacementRecord` of a won birth or move, counted once; none for a dormant
  pool) and `apply_sticky_outcome` (writes only through the conditional
  `StickyPins::claim_if_absent` / `repin_if`, returning the `PinWrite` this
  turn won: `None`, `Born`, `Moved`, or `Adopted` when a concurrent turn of
  the same conversation wrote first)
- `src/router/transcript_defect.rs` -- a tool pairing defect as a per-request
  provenance fact on the complete, stream and count_tokens walks:
  `record_transcript_defect` (validates once, stores
  `RoutectlInternal::transcript_defect`, forwards the transcript unchanged),
  `egress_pairing_refusal` (only a Gemini target refuses locally,
  `tool-pairing`, and the walk moves on), `is_transcript_rejection` (an
  upstream request-fault rejection on a defective transcript, any status in
  `rejection_parser::REJECTION_STATUSES` (400, 422), read before any lift:
  `AttemptLearning` consults no learner on any of the three walks; like any
  400/422 it is never retried and `outcome_rule::decide` excludes its scope,
  so the walk reaches only another endpoint or model), and
  `Router::observe_transcript_rejection` (counts it once per target as
  parser-unlocalized)
- `src/router/transcript_defect_dispatch_tests.rs` -- child module of
  `learn_engine_location_tests.rs`: a mispaired transcript on complete,
  stream and count_tokens (forwarded, Gemini refuses and the walk moves on, an
  upstream 400 / 422 is neither repaired nor learned from unless it names an
  edit routectl declared, which is undone and the same target retried once;
  otherwise it excludes its endpoint and the walk reaches only another origin)
- `src/router/walk_state.rs` -- request-scoped walk state (`RequestWalk`:
  same-target retries spent, exclusions, the recognized scope row, skips per
  scope, request-caused failures, what each model's request limit did with the
  request; `would_admit` answers `admits` without tallying), the five
  `Exclusion` identities (endpoint, `[models]` entry, `Upstream { upstream,
  window }` covering every target sending that wire upstream id except one
  declaring a strictly larger context window, chain run, runtime-state key),
  `WalkTarget` (carries the target's wire upstream id and declared window) and
  `endpoint_key`, the one endpoint-identity derivation (normalized origin of
  the provider entry's egress or forwarded base, else `provider:<name>`) and
  `RequestWalk::log_summary`, the INFO `walk summary` line; tests in
  `walk_state_tests.rs`, `walk_summary_tests.rs` and `walk_upstream_tests.rs`
- `src/router/walk_upstream_tests.rs` -- `#[path]` sidecar of
  `walk_state.rs`: which targets an upstream-id exclusion covers under every
  nickname, the strictly-larger-window spare, and the upstream id and window
  a `WalkTarget` reads off its chain target
- `src/router/failure_scope_walk_tests.rs` -- `#[path]` sidecar of
  `dispatch_loop.rs`: how far one failure reaches across a whole request on a
  pool -> passthrough -> pool chain over two origins (upstream calls and
  breaker failures counted per seat), the request-wide same-target retry
  budget, what an all-excluded walk returns, and that an excluded target takes
  no RPM token, half-open slot or skip tally
- `src/router/probe_detection_tests.rs` -- `#[path]` sidecar of
  `runtime_gate.rs`: which requests are availability probes and that the
  detection reaches the failure decision
- `src/router/window_gate.rs` -- proactive context-window gate, the SECOND
  chain filter pass (called from `chain::dispatch_chain_for_request`
  immediately after `filter_chain_for_request`, so the ordering makes "last
  surviving target" mean last after the hard capability drops):
  `filter_chain_by_window` skips a target whose configured
  window (read via `ResolvedModel::context_window_tokens`, the accessor
  `/v1/models` discovery shares) clearly cannot hold
  `token_estimate::estimate_total_tokens`
  AS CORRECTED by the target's own learned per-lane factor (`calibration`, via
  `opening_lookup`'s shared `lane_calibration_factor`; the
  corrected figure is a LOCAL here, deliberately out of reach of every other
  estimate consumer, and an uncorrected lane
  compares the raw estimate byte-identically), keyed on the integer
  `exceeds_window(estimate, reserve, window)` predicate: skip when the
  estimate plus the output reserve (`output_reserve`: the request's
  `max_tokens`, else the target's configured `max_output_tokens`, else the
  egress default fill where the egress must send one, else 0) plus the
  fixed `HEADROOM_TOKENS` (1024, absolute rather than a window fraction,
  deliberately not an operator knob) exceeds the total window. Under the
  `[window_gate]` kill switch, whose OFF path
  returns before any estimate exists. Never empties the chain and has NO
  empty-chain error path (the deliberate contract difference from
  `feature_filter`): a chain of one, a target with no configured window,
  and an all-overflowing chain each keep their targets. Owns the
  `SkipWarnThrottle` per-process last-WARN-epoch stamp
  (`SKIP_WARN_INTERVAL_SECS`) bounding the skip WARN to one line per interval
  across requests, while `RouterMetrics::window_gate_skips_total` stays the
  exact skip count
- `src/runtime_state.rs` -- per-state-key (bare nickname, or `nickname#member`
  for a pool seat) token-bucket RPM limiter + circuit breaker state machine,
  seeded by `from_gate` and retuned in place by `retune`; the nickname's slot
  also holds the model's `LimitCounts`; a breaker epoch advances on every
  breaker transition, and every settlement (`record_success_closing`,
  `record_failure_debit`, `force_open_in_epoch`,
  `release_probe_slot_in_epoch`) applies only under the epoch its admission
  carried; `force_open` parks the breaker for an explicit reset hint,
  bypassing the consecutive-failure threshold; `capacity_snapshot_under(&self,
  now, park, unusable)` is the non-mutating read (`capacity_snapshot` and
  `gate_status` survive as test-only shorthands with no park or mark;
  `CapacitySnapshot` = projected RPM headroom + `CircuitPhase` {Closed, Open,
  HalfOpenReady} + `is_dispatchable`) for least-loaded seat selection -- it
  shares the leak arithmetic with `refill_tokens` (via `projected_tokens`) so
  the two cannot drift, and never claims the half-open probe slot the way a
  `try_dispatch`-based read would. `first_opened_at` (observation only,
  surfaced as `ProviderGateStatus::first_opened_elapsed`) dates an outage from
  the circuit's opening from closed, unmoved by failed probes. A credential
  park (`CredentialPark`: `UpstreamReason` + deadline,
  `CREDENTIAL_PARK_BACKSTOP` = 1 h) is NOT held by `ProviderState`: it lives
  on the account's `AccountCredential` (park + generation + the `Unusable`
  mark {`UnusableCause` NotLoggedIn / Unreadable / Expired / Revoked, since};
  `park_until` / `park_in_generation` / `clear_in_generation` -> bool
  (generation matched) / `mark_unusable` -> `MarkOutcome` /
  `refreshed_in_generation` -> `RefreshSettlement` / `reset` ->
  `ResetOutcome`, the generation advanced by every `reset` and successful
  refresh so earlier evidence cannot re-park, mark or un-park the account),
  and the model gate takes it as an input (`admit_under_park`,
  `capacity_snapshot_under`, `gate_status_under`; `CapacitySnapshot::reason`
  names the highest-priority `EligibilityReason`, and
  `CapacitySnapshot::outage_remaining` the time left in a live park or an open
  breaker's window, `None` when the end is unknown). An unusable mark refuses
  with `GateDecision::CredentialUnusable`, a live park with
  `GateDecision::CredentialParked { reason, until }`; a lapsed park shares the
  slot's single half-open re-test with a lapsed cooldown, so each model slot
  on a lapsed account re-tests once.
- `src/search_choice_tests.rs` -- one `tool_choice` through routing and the body
  a Claude or an OpenAI target is sent: both demand the search or neither does,
  save for the differences listed with a reason
- `src/seat_naming.rs` -- THE naming convention for OAuth account entries and
  their pool, pure over a `Config` (never the credential store): `pool_name`
  (plain provider-family name), `account_entry_name` (`<family>-default` /
  `<family>-<label>`), `seat_secret_ref`, `plan_pool_materialization` (every
  name one family's seats take, with `already_present` / `pool_exists` so
  re-deriving over its own output is a no-op), `plan_new_seat` (the typed
  resolver: which `accepts_new_logins` pool serves `oauth://<provider>` and
  what entry a new seat takes), `growth_pools_for_family`. Exact mapping or
  refuse -- `SeatNamingError` {UnusableToken, ReservedLabel,
  DuplicateGeneratedName, EntryNameTaken, PoolNameTaken, AmbiguousPool}, never
  a lossy normalization, because login reconciles against existing config by
  `oauth://` ref, which is only correct while every login of a seat derives the
  same names from the same inputs
- `src/request_limit.rs` -- how a model's request limit treated the last five
  minutes: `LimitCounts` (in the model's own `ProviderState` slot) and the
  `RequestLimitStatus` / `RequestLimitPlace` of `Router::request_limits`
- `src/load_failure.rs` -- why a configured model has no provider after a
  build: `ModelLoadFailure` {model, provider_entry, cause} and the closed
  `LoadFailureCause` (root re-exports; kept on `Router::load_failures`; no
  error text, path or credential value), plus the crate-private
  `BuildFailure` that carries the cause beside a provider build's error
- `src/pool_build.rs` -- the typed outcome of compiling a `[pools.<name>]`
  block: crate-private `PoolOutcome` {seats (built or placeholder, shared by
  Arc), placeholders}, `PoolPlaceholder` (member key, kind token,
  `UnusableCause`, credential account) and `PoolReport` (pool, models routed
  at it, configured vs usable member counts, placeholders) with `is_degraded`
  / `is_unavailable`. Nothing here carries a store error string or credential
  path
- `src/seat_pool.rs` -- pool dispatch glue: `SeatTarget` (built by
  `SeatTarget::new`, which precomputes the seat's credential `account()`, or
  `SeatTarget::placeholder` for a member with no provider, `is_placeholder`),
  the
  seat state-key grammar (`seat_state_key` / `split_seat_state_key` /
  `check_state_key_name`), `seat_identity`, `credential_account` (the park's
  account key: the OAuth seat identity, else the `[providers]` entry name
  behind the separator, `None` for a forwarded credential) with
  `is_entry_account`, the fixed fill-first walk (`fill_first_order`) and
  the sticky least-loaded seat selection (`sticky_least_loaded_order` ->
  `SelectionOutcome` {`Birth`, `Stay`, `Repin { home, trigger }`,
  `DeferNoHealthy`}: a pinned home stays unless `placement::move_trigger`
  names a lasting outage, and a move ranks the siblings as a birth does), and
  `StickyPins`, the bounded LRU pin map whose dispatch writes are the
  conditional `claim_if_absent` / `repin_if`
- `src/state_key.rs` -- `StateKey`, the learned-store lane (provider entry,
  upstream): one constructor and one first-`#` parser over the serialized
  `provider_entry#upstream` ledger `lane_key`; no `Display`, only the
  sanitized `for_log`. Distinct from the runtime breaker `state_key`
- `src/cookie_jar_test_support.rs` -- (`cfg(test)`) `ScratchJar`: a private
  scratch cookie-jar path for lib tests that build openai-responses
  providers, directly (`provider`) or through the factory (`options`), with
  the drop-time save off
- `src/wire_check_env.rs` -- `resolve_wire_check_params(env)`: the
  wire check's one environment override, `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN`
  (a positive `u32` replaces the 1-in-100 rate; any other set value is
  `SampleRateEnvError`, which never renders the value), returning
  `ResolvedWireCheckParams` with its `SampleRateSource` and the startup INFO
  `log_status`; `serve` resolves it once and
  `Router::with_wire_check_sample_one_in` applies the rate (the full-params
  setter is test-only), carried across reloads by `carry_over_metrics_from`
- `src/wire_check_state.rs` -- `WireCheckState`, the live wire check's
  process-lifetime state shared by `Arc` across hot reloads: the sampler
  (`admit`: first `first_n` per (lane, client version), at most 8 versions
  per lane, then 1 in `sample_one_in`; `WireCheckParams`, whose `Default`
  is the consts `DEFAULT_FIRST_N` 8 / `DEFAULT_SAMPLE_ONE_IN` 100 /
  `DEFAULT_WINDOW_SECS` 86400), the closed-label counters
  `rc_wire_loss_total{lane,path_class}` / `rc_wire_check_total{lane,outcome}`
  / `rc_request_refused_local_total{lane,reason}` with last-seen seconds, a
  content-free findings ring of 128 entries per kind (loss, rejection;
  `WireFinding`, `FieldRepairOutcome`), and the path-only WARN deduped per
  (lane, path) in a separate set per kind; plus the response leg's per
  learned-lane transit tally (`record_transit`: a finished comparison bumps
  `checked`, one with findings also `changed` and each finding's path; at most
  `TRANSIT_LANE_CAP` 256 named lanes then one `TransitLane::Other` bucket,
  `TRANSIT_PATH_SLOTS` 64 Space-Saving path slots per lane naming the
  `TRANSIT_PATH_CAP` 16 most changed, the rest in `other_paths`) and
  `started_ms`, the state's build stamp (the daemon start, since the state is
  carried across reloads). `Router::wire_check_snapshot` and
  `Router::wire_transit_snapshot` (-> `WireTransitSnapshot` of
  `LaneTransitRow`s) read it without mutating
- `src/feature_keys.rs` -- feature-key derivation for the alias-chain
  pre-filter; walks `ToolDef::Other(v)["type"]` strings through
  `canonical_tool_key` (strips date suffixes, e.g. `_20250305`, and keys the
  bare `computer` type as `computer_use`; `computer_toolset` keeps its own key)
  so `[capability.overrides.<spec>].unsupported` can match capability-class
  regardless of vendor versioning; the learn side's tool-type and openai-param
  paths in `capability_matcher.rs` key through the same function; `ToolDef::Custom` (user-defined tools) and a Chat
  freeform tool do not contribute
  tool-type keys. ALSO emits the request-derived `structured_output` key
  (appended after tool-type keys) when the request needs constrained decoding
  -- decided by routectl-core's `capability::requests_structured_output`, the
  same predicate the egresses read for their withheld-control report;
  `derive_feature_keys(tools, provider_extras, response_format)` is pure.
  `derive_history_feature_keys` yields `TOOL_CHANGES` for a system turn
  carrying a `tool_addition` / `tool_removal` block (`is_tool_change_block`).
  Also `tool_choice_force` (the one syntactic forced-`tool_choice` predicate,
  `ToolChoiceForce::{AnyTool, Named}` across the Anthropic / OpenAI / Converse
  shapes) and the `FORCED_TOOL_CHOICE` key it grounds (re-exported from
  routectl-core's well-known list), which
  `router::field_repair::request_feature_keys` appends; `forces_web_search`
  reads the same predicate. `search_need` -> `SearchNeed` (`Required` / `Only`
  / `Optional`) is what a request needs of its hosted web search on one
  target, the one reading the chain filter and the repair share; what the
  choice says is routectl-core's `choice_leaves_only_search`.
  `search_delivery` -> `SearchDelivery` (`Sent` / `Withheld`) is what one
  target's body does with the search tools behind a key; `freeform_withheld`
  says the same of a freeform tool or a forced choice (`FREEFORM_KEYS`).
  `request_can_yield` says whether a request that uses a capability can yield
  its key at all
- `src/log_hash.rs` -- `salted_log_hash`: per-process salted hash
  (`OnceLock<RandomState>` + `BuildHasher::hash_one`, no new crate dep) for
  logging a caller-controlled value as a correlation token. Stable within one
  run so an operator can group lines, unpredictable across runs so a logged
  hash of a guessable input (a client keying its session by email or
  username) is not dictionary-invertible. Deliberately NOT
  `fingerprint::fnv1a_hash`, which is unsalted, so equal bytes hash
  equally in every process; nothing may persist or cross-restart compare
  a value from here
- `src/learned_capability_admission.rs` -- the learning admission lifetime:
  `LearningAdmission` (generation plus the learning lifetime a Router was
  published at, minted where work is admitted), `LearningClosed`, the
  registry's `close_learning_lifetime` (run at publication of a Router with
  learning disabled, under the `generation` write lock), and the stamped
  teaching doors (`observe_admitted`, `remove_keyed_admitted`,
  `record_probe_outcome_admitted`, `refuse_probe_admitted` -> `ProbeRefusal`:
  `BackedOff`, `HoldLost` or `NoNegative`, ...) that refuse a closed stamp inside the
  same critical section as the mutation, plus `with_open_admission` for
  canary state kept beside the registry. A refused probe Success or
  same-capability settlement still releases its slot. `begin_addresses` ->
  `AddressChange` closes the lifetime too and drops the entries and seed-clear
  markers of provider entries that got another address
- `src/learned_capability_probe_clear.rs` -- the field-verdict operations a
  re-check settles through, keyed by the minted `FieldVerdictKey`:
  `field_verdict_presence_in_generation` (resident stamp, absent, or unreadable
  under a purge lease), `admit_field_verdict_clear` (the clear decided under a
  `LearningAdmission` and handed to the writer in the same guard), the
  incarnation-guarded `remove_field_verdict_at_incarnation` (the drain of an
  admitted clear, lifetime-exempt) and `refresh_field_verdict_admitted` (hands
  the refreshed negative's row to the writer in the same guard).
  All run on the guarded READ primitive: neither retiring the version a durable
  clear names nor refreshing the resident one produces a new version, and
  minting one would orphan the canary state keyed on the old incarnation
- `src/learned_capability.rs` -- ONE instance is shared across Router
  generations (a reload attaches, never copies), which the generation barrier and
  the retunable tuning both follow from. The resident identity is
  `RegistryKey { state_key, provider_kind, feature_key }` (lane-first
  ordering): the kind of the write that created an entry is part of its key,
  so every read and write selects its own kind's version, versions under
  different kinds coexist, and an outgoing Router's in-flight read or write
  after a kind-flip reload neither acts for nor removes the current kind's
  facts. Nothing on the read or write path removes another kind's version;
  that happens only in the reload owner sweep, on a change of the provider
  entry's address and at boot replay, and a stray
  version counts toward the cap until then. `owned_snapshot(current_kind)` is
  the display read (only each lane's current-kind version; a row recorded under
  the empty kind is never returned), `owned_recorded_snapshot` the same rows
  with kind and incarnation so a value can be attached per lifecycle,
  `owned_snapshot_with_standing` those rows with whether each acts and whether a
  request holds its re-probe, from one
  shared acquisition;
  `recorded_snapshot` / `RecordedLearnedEntry` carry the kind and the entry's
  `incarnation` for the owner sweep and the boundary restatement;
  `RecordedLearnedEntry::into_entry` returns the surface row
  (`LearnedRegistryEntry`, whose `value` is the one value slot); `generation` / `advance_generation` /
  `commit_boundary_transition` (promotes the pending generation; removes no
  entry or marker, so `pruned` is always 0), the `*_in_generation`
  entry points returning `GenerationOutcome` (the generation is a persistence stamp:
  `Stale` comes from a closed learning lifetime, not from an older generation)
  -- `Applied` carries the EFFECTIVE persistence generation chosen under the SAME
  guard as the read or mutation, so an event's stamp cannot drift from the state
  it describes -- observe,
  positive, read, verified read, keyed remove, expiry, probe settlement -- all
  routed through the private `guarded_keyed` helper, which takes `entries`
  (WRITE, for both a read and a mutate intent, so a purge reservation taking
  the same two locks in the same order can never interleave) then
  `purge_leases` (READ) in one acquisition, refuses a keyed operation against
  a leased key (`GenerationOutcome::Reserved`), reserves the entry's next
  incarnation BEFORE calling `op` so an exhausted counter mutates nothing
  (`Intent::MutateHeld` reserves none for an entry whose re-probe its claim no
  longer holds), and
  hands `op` the write guard's map directly alongside the held lease set so
  nothing it calls needs to re-acquire either lock. Every observe door
  (negative, positive, accepted beta, field verdict; gated or ungated) is a
  typed shim onto ONE private writer, `learn`, taking the public `LearnKey
  { state_key, feature_key_raw, provider_kind }` (root re-export), the
  evidence (public `NegativeEvidence { tier, phase, source, evidence_class }`
  or a private positive kind), a gate and a screen choice; a screened
  target (the negative and positive doors) runs the field-namespace check
  before any lock (refused as `GenerationOutcome::FieldNamespace`, reserving
  nothing; `screened_positive` maps it to `PositiveOutcome::Refused` on the
  ungated positive doors), while minted field-verdict identities and test
  plants pass unscreened; then the generation
  check, lease refusal, mutation, seed-clear lift and count capture in one
  `guarded_keyed` section. Every mutating operation
  also has an `_in` inner variant (`observe_in`, `observe_positive_in`,
  `record_probe_outcome_in`, `expire_keyed_in`, `remove_keyed_in`) that acts
  only on a supplied `&mut HashMap` and never reacquires `self.entries` --
  `guarded_keyed` calls these directly under its own guard, and the
  public/rebuild/test wrappers acquire `entries` once and delegate. Holding
  the generation READ lock ACROSS the entries work makes validation and the
  operation it guards one atomic step (a check-then-lock shape would let a
  boundary or a purge lease land between the two).
  Lock order is documented on the `generation` field and is the same
  everywhere: `generation` -> `learning_lifetime` -> `pending_generation` ->
  `entries` -> `purge_leases` -> `seed_clears` -> `tuning`, with
  `address_marks` a leaf taken only under `entries` (the lifetime and
  its stamped doors live in `learned_capability_admission.rs`; the checked
  form of the shared helper is `guarded_keyed_checked`). Seed-clear markers
  (`seed_cleared`, `seed_clear_snapshot` / `SeedClearMarker`) sit beside
  `entries`, outside both caps, bounded instead by the installed
  `BetaSeedScope` (`set_seed_scope`; only a seeded cell is marked): a seeded
  `beta:` key's replayed `cleared` row (`replay_cleared`), probe-success clear
  or finalized purge records one, an acting learned negative lifts it, and
  the reload owner sweep drops unowned ones, an address change drops the moved
  entry's, and the boot
  restatement re-appends the surviving ones as `cleared` rows past its fresh
  tombstone. A path needing
  only a subset still takes what it needs in that sequence, including
  `effective_persistence_generation`, the hand-rolled `Debug` (which SNAPSHOTS all
  four values in order and drops every guard before formatting -- reading them
  inline took `entries` first and held it across the builder, a real deadlock
  against the commit, since a `Debug` on a shared registry is reachable from any
  tracing or panic path), and `with_boundary_cut(submit, admitted) ->
  BoundaryCut<T>` (`#[must_use]`): derives the next persistence generation under
  its guard, refuses a second admitted boundary (`Busy`), an exhausted counter
  (`Exhausted`), or a submit that reported failure (`Rejected` -- no receipt
  allocated, no pending installed, no settlement obligation) before any state
  change. `Taken` exists ONLY after a successfully admitted batch and carries an
  opaque `BoundaryReceipt` (fields private; accessor `generation()` only for
  tombstone stamping and diagnostics). The caller MUST commit or rollback a
  `Taken`; `Rejected` / `Busy` / `Exhausted` carry no receipt and no obligation.
  `commit_boundary_transition(&receipt) -> BoundarySettlement` and
  `rollback_pending_generation(&receipt) -> BoundarySettlement` present the
  receipt at settlement: `StaleReceipt` when it does not match (a different
  boundary was settled already, including the ABA case where two boundaries
  derive the same persistence generation after a rollback -- the receipt's opaque
  monotonic ID distinguishes them). `BoundarySettlement` is `#[must_use]` so
  `StaleReceipt` cannot be silently ignored. `advance_generation` is
  test-only; every other transition goes through the cut + receipt settlement
  path, which the daemon itself never takes on a live registry. Test-only lock-acquisition hooks record the
  acquisition order, so the ordering tests fail on a rearrangement instead of
  merely timing out. `effective_persistence_generation` returns the pending
  generation when a boundary is in flight, otherwise the active one; it is what
  every event producer reads to stamp its row.
  Also: `negative_lapsed(expires_at, recheck_owned, now)` is THE lapse rule
  (re-exported at the crate root beside `RECHECK_BACKSTOP`, a fixed 48h, and
  `NegativeState`, so an out-of-crate reader applies the same rule): an
  ordinary negative lapses at `expires_at`, one whose
  key only the free re-check recovers (`negative_recovers_only_by_recheck`, read against
  the registry's `field_repair_table`) only `RECHECK_BACKSTOP` later, so a
  re-check that never answers cannot pin it forever.
  `LearnedEntry::has_lapsed` applies it on every read, and every snapshot row
  carries the key's ownership as `LearnedRegistryEntry.recheck_owned` so
  display surfaces (`capability_precedence::LearnedInput::from_entry`) apply
  the same rule.
  Also: `retune` / `decay` /
  `inferred_window` / `max_entries` (hot-reloadable behind the same lock; applied
  by `Router::apply_capability_tuning` from `carry_over_learned_from`).
  Also: bounded in-memory capability-truth registry
  keyed `(state_key, normalized feature_key) -> LearnedEntry`,
  verdict-discriminated by `EntryVerdict` (a `Verified` VerifiedWorking
  positive vs a learned `Negative`) so positives and negatives coexist on
  distinct keys. Each entry carries a `SignalTier`, an observation count,
  `expires_at`, the re-probe `claim: Option<ProbeClaimId>` (an identity minted
  per grant, so a stale holder's release leaves a later claim held; the
  snapshot still reports it as `in_flight`), plus a `FailurePhase` + `EvidenceSource`
  attribution threaded through every contract surface -- the snapshot row
  (which also exposes the derived read-model `Verdict` via `read_verdict`,
  consistent with `Verdict::from_parts`), export (which carries the raw
  `EntryVerdict` for an identical round-trip), and the
  `RoutingDecision::RouteAway { signal, phase }` variant. Mint paths take
  `source` from the caller (`observe`/`observe_positive` carry an
  `EvidenceSource` param; every live call site passes `Live`). Negative acting
  rule: a self-identifying signal counts as unsupported at 1 observation, an
  inferred signal only at >=2 observations inside the decay window (the
  F3-suspect negative reuses this exact path with `FailurePhase::F3` +
  `SignalTier::Inferred` -- no new threshold). `observe_positive` admits a
  VerifiedWorking positive: acts on 1 observation, never decays (`is_expired`
  excludes it), never claims a re-probe slot, never backs off, and NO-OPs when
  a negative with routing authority resides; a live advisory F3 suspicion is
  superseded by a positive `PositiveOrder` shows is later, and by a negative
  with routing authority (`negative_is_advisory`, the one advisory rule); such
  a suspicion leaves a negative with routing authority unchanged
  (`observe_entry_in`, `ObserveOutcome::SuppressedByNegative`; tests:
  `src/learned_capability_authority_tests.rs`).
  `PositiveOutcome` separates a verdict transition (`Recorded`, fresh insert)
  from a same-verdict refresh (`Refreshed`); only `Recorded` is persisted.
  Write-path recency: a fresh negative observation REPLACES a resident
  VerifiedWorking. The dispatch gate `acting_negative_for` is keyed on
  (verdict, phase, source) via `acting_decision`: `Verified` and acting
  F3+Live -> `Allow` (F3+Live is advisory-only, visible in the snapshot but
  routes nothing); acting F1/F2 and F3+Probe -> `RouteAway`.
  `is_verified_working` answers whether a resident verified positive owns a
  key. Expiry is
  lazy and gates single-flight probe admission; `record_probe_outcome` clears
  the entry on a probe success, refreshes it with a capped exponential backoff
  on a reject, and releases the re-probe slot on any other outcome
  (under `ClaimRelease::Held(id)` a reject or release acts only while that claim
  holds the slot). `replay_refused_recheck` applies the same backoff on
  ledger replay, but only to a row later than the entry's `last_seen`; any
  other counts the observation alone. `settle_replayed_times` moves entries
  replayed on a clock that runs ahead onto the process's own.
  `snapshot`/`export`/`import`/`clear` surface and seed the registry; a
  1024-entry cap evicts the oldest `last_seen` first, after a per-(lane, kind)
  beta-flag bound (`MAX_BETA_ENTRIES_PER_LANE` = 32) that evicts only that
  lane's unleased beta entry with the fewest `observations` (the latest
  `first_seen` among equals, so a burst of new single-observation flags
  churns among itself), on every insert path; when every beta entry on
  the full lane is leased, the new key is refused instead
  (`ObserveOutcome::Refused` / `PositiveOutcome::Refused`, WARN
  `reason=beta_lane_cap_leased`) so nothing exceeds the bound or reaches the
  global cap. Constructed via `new` or
  `from_capability_config` (decay / inferred-window from the `[capability]`
  hours + the shared `DEFAULT_MAX_ENTRIES` cap) -- the shared sizing path for
  both the router build and the doctor's read-only one-shot ledger rebuild;
  `LearnedCapabilityRegistry` is a public export for that reuse. Also exposes
  `negative_state -> NegativeState{Absent,Acting,Lapsed}`, the read-only decay
  view that never claims the probe slot -- the method is crate-internal,
  consumed by the sibling `learned_replay` lifecycle, which runs its own
  admission discipline; the `NegativeState` type is re-exported at the crate
  root for `negative_state_in_generation` callers
- `src/learned_replay.rs` -- the reasoning-replay learned lifecycle layered
  over the registry. Crate-internal surface: nothing here is re-exported from
  the crate root, so the whole lifecycle is reachable only from the router's
  own dispatch arm. `ReplayLearnKey::new(&StateKey, provider_kind, artifact
  scheme)` builds the `(scheme_tag, target_lane)` identity: the lane half is
  the target's `StateKey` (`provider_entry#upstream`, shared with every other
  learned fact) and the capability key is `reasoning_replay:<artifact
  scheme>` -- the caller-supplied model string never enters a key, so every
  nickname on one endpoint shares ONE learned truth. `ReplayLearnRegistry::
  admit_provisional_as(key, admission, now) -> ReplayAdmission` is
  the per-pair single-flight claim (its settlements teach only while the
  `LearningAdmission` is open): `Admitted(guard)` means carry the artifacts
  (unknown or lapsed pair, no other probe outstanding), `Acting` / `Carried`
  mean strip, `Stale` falls back to the no-verdict path. The guard is the two-phase learn --
  `commit` persists the negative and returns the `CapabilityLearnEvent`
  emission row ONLY after the stripped repair succeeded, `clear` drops the
  entry when the carry itself succeeded and returns a `CapabilityClearedEvent`
  when a resident negative was removed (rides out on the meta so a warm rebuild
  cannot resurrect it), and an unsettled `Drop` (plus a test-only explicit
  `release`) frees the slot without learning. Together those cover the four
  decay settlements: lapse -> one carry, success -> clear, same rejection ->
  refresh, unrelated error -> release unchanged
- `src/beta_capability.rs` -- sole owner of the beta-flag capability namespace
  (`beta_capability_key`, `beta_flag_of`, `capability_key_is_beta`) and
  `BetaSeedScope`, plus `beta_override_key` (a beta key with its flag
  ASCII-lowercased, any other key unchanged: the form override cells and their
  lookups key on, so overrides match client flags case-insensitively) and
  `operator_betas` (the provider + model `header_extras["anthropic-beta"]`
  floor, read by the dispatch overlay, the pin predicate and the factory
  beta-floor warnings), and `refuses_beta_bag_key(egress_kind, upstream)`, the
  Converse representability check `CellContext` folds into the precedence
  seam; the
  module is crate-internal, the root re-exports `capability_key_is_beta`,
  `beta_override_key`, `BetaSeedScope`, and (test-utils) the constructor
- `src/beta_seed.rs` -- `BEDROCK_BETA_SEED` / `BEDROCK_SEED_PROVIDER_KIND`, the
  shipped prior of client beta flags a `bedrock` target withholds absent a
  stronger verdict; `shipped_scope` (root: `shipped_beta_seed_scope`);
  `seed_state(scope, provider_kind, flag, marker_present) -> Option<SeedCell>`
  (root: `beta_seed_state`) decides a cell's seed state once, and
  `seed_state_for_key` (root: `beta_seed_state_for_key`) is the same for a
  capability key
- `src/field_capability.rs` -- sole owner of the envelope-field capability
  namespace (crate-internal): `field_capability_key` mints a bounded key from a
  qualified dotted path, `capability_key_is_field_verdict` is the namespace
  test
- `src/field_verdict.rs` -- the envelope-field verdict lifecycle layered over
  the learned registry, the concrete sibling of `learned_replay` rather than a
  generic over both (the two identities share no field, and only this one
  carries a mint-suppression predicate). Crate-internal.
  `FieldVerdictKey::new(lane: &StateKey, field path, provider_kind) -> Option`
  builds the identity on the same learned lane catalog capabilities key on, minting its capability half through `field_capability` so a
  path that namespace refuses yields no identity at all, and refusing a lane
  whose capability-key normalization would REWRITE the minted key (the Stage 1
  exclusion, enforced without changing the shared normalizer).
  `FieldVerdictRegistry::admit_provisional_as(key, target_base_url,
  admission, now) -> FieldAdmission` (`admit_provisional` takes a bare
  generation at the current lifetime) (`Admitted(FieldRepairGuard)` / `Contended` /
  `Acting` / `Refused`; variants documented on the enum) is the single-flight repair
  claim, and `admit_repair_as` its form for a repair that wrote a learnable
  value, which also admits over an acting verdict holding another value; it
  reads the decay state through `negative_state_in_generation`, so the
  generation is validated atomically with the state the claim rests on, and the
  guard carries the EFFECTIVE generation that read returned.
  `rebuilt_on(learned)` rebuilds the facade onto a (possibly new) shared
  registry carrying the in-flight set by `Arc::clone`, so a repair outstanding
  across a reload still blocks the replacement facade's admission -- a fresh set
  there would admit a duplicate repair for an identity a live guard holds.
  The guard is the two-phase learn -- `commit` persists the verdict through
  `observe_in_generation` and returns `Option<CapabilityLearnEvent>` ONLY after
  the repaired retry succeeded, `clear` drops a resident verdict through
  `remove_keyed_in_generation` when the field was accepted and returns a
  `CapabilityClearedEvent`, and `release` (plus an unsettled `Drop`) frees the
  slot without learning. `FieldVerdictRegistry::clear_accepted` is the
  slot-less clear for a field a request proved accepted outside any guard it
  holds, sharing the guard's removal body. `verdict_value` and `verdict_values`
  (many, from one read) answer the value stored for an incarnation. Both settlements take their event's
  `persistence_generation` from their own `Applied` outcome, so the row sorts
  after a boundary the daemon is committing rather than being dropped as older
  than it. A settlement is refused only by a purge lease, a closed learning
  lifetime or an exhausted incarnation sequence, never by an older generation.
  `commit` does NOT touch the canary confirmation count: the `Applied`
  outcome it reads off `observe_in_generation` is in-memory admission through
  the generation barrier, not a durable writer acknowledgment, so reconciling
  a confirmation count off it alone would let a later eligibility check treat
  a verdict as confirmed before its event write ever landed. That
  reconciliation is `FieldVerdictRegistry::acknowledge_durable_confirmation(key,
  generation, incarnation, observations, now) -> bool`, THE production writer of
  the confirmation half, closing the live-acknowledgment gap: it validates the
  event's own generation (via `field_acting_facts_in_generation`) and its
  incarnation against the live acting row BEFORE delegating to
  `FieldCanaryRegistry::acknowledge_confirmation`, so an event describing a
  catalog revision the daemon left, or a lifecycle a purge-and-relearn
  superseded, advances nothing and returns `false`. Reached from
  `Router::acknowledge_durable_field_confirmation`, which the daemon's
  `handlers/capability_ack_drain` calls on a COMMITTED capability-event row --
  which is what makes a newly confirmed reactive repair pre-flight eligible
  within the same process, with no restart.
  `preflight_authorization(key, generation, now) ->
  Option<PreflightAuthorization>` is the READ-ONLY
  predicate the
  pre-flight planner (see `src/router/field_preflight.rs`) consults instead of
  `admit_provisional`: resident and ACTING under the generation, NOT
  canary-suspended, plus at least
  `MINIMUM_CONFIRMATIONS` (1, `pub(crate)` so `config::schema`'s anonymous
  `const _` floor assertion can read it by PATH -- that visibility is
  load-bearing; RAISING it above `ENVELOPE_QUORUM` is a build failure, while its
  exact value is pinned by
  `the_three_quorum_values_are_exactly_one_one_and_two`) acknowledged
  confirmations whose incarnation equals the ACTING entry's OWN
  incarnation (via `LearnedCapabilityRegistry::field_acting_facts_in_generation`
  and `FieldCanaryRegistry::snapshot`), so a count left over from a
  since-relearned incarnation can never back the current verdict. It RETURNS
  that incarnation, the confirmation count it was decided from, AND the
  PROVENANCE and CANARY POSTURE of that same pair -- `phase` and `source` out of
  the one guarded read, `canary` and `canary_last_outcome` out of the one
  snapshot, the posture derived through `fidelity_status::canary_posture` so a
  decision record and a status row cannot disagree. All five travel together
  because the pre-flight decision record reports which evidence permitted a
  rewrite, and a caller re-reading any would report a state that moved after the
  authorization (the `cfg(test)` `preflight_eligible` discards them all): a canary
  claim and its later settlement must carry the same incarnation the
  authorization was validated against, so reading one separately afterwards
  could name a lifecycle the decision never checked -- and a transform class's
  own quorum (`field_repair::TransformClass::required_quorum`, i.e.
  `config::ENVELOPE_QUORUM` or `config::PREFIX_QUORUM`) is a threshold on that SAME
  count, so a caller re-reading it would answer "is there an acting verdict" and
  "does it carry enough cycles" against two states that never coexisted. One
  snapshot backs the eligibility floor and every class's gate alike. The
  suspension check is
  read FIRST among the canary facts -- a disproved verdict is still resident,
  still acting and still confirmed until its durable clear lands, so nothing
  else in the predicate would refuse it. The acting
  incarnation is read TWICE, and authorization requires it unchanged after the
  confirmation was observed: the two reads take different locks, so a clear,
  purge, lapse or relearn landing between them would otherwise yield a decision
  assembled from two states that never coexisted. A compare-recheck, not a lock
  -- a change landing after the return is fine, because the caller's decision is
  per-attempt and fails open. The window is exercised deterministically through
  a `cfg(test)` interposition seam (`eligibility_interpose`) whose production
  body is empty. It claims no slot and consumes nothing, which is why a
  pre-flight rewrite and the reactive repair never compete for one guard. Note
  a `field:` key is catalog-INDEPENDENT, so the barrier admits it from any
  generation -- this predicate is generation-TOLERANT for that key class by
  design, not generation-blind.
  `record_canary_confirmation(key, claim, admission, tier, status, features, now)` and
  `record_canary_disproof(key, claim, admission)` are the canary's two persisting
  settlements, reusing the SAME guarded `observe_in_generation_with_observations`
  and `remove_keyed_in_generation` calls `commit` / `clear` make so a canary and
  a reactive settlement cannot diverge in what they record or remove. Neither
  claims a single-flight repair slot -- the caller already holds the identity's
  canary claim, and `admit_provisional` hands out no guard on an ACTING verdict
  by construction, which a canary only ever runs on. BOTH take that claim BY VALUE,
  so each is one registry-owned operation the router never reaches through to
  finish: the confirmation because it needs the incarnation its own observation
  mints, the disproof because its removal names only the identity and would
  otherwise clear the row of the lifecycle that REPLACED the tested one
  (`CanaryClaimGuard::settle_disproved_if_current` reports ownership from the same
  critical section that suspends pre-flight and charges the alarm, and a
  superseded claim touches nothing, the slot included -- freeing it would release
  the claim a live canary of the CURRENT lifecycle holds). The inconclusive
  settlement still runs through
  the guard's own `settle`, which is correct -- it authorizes no durable write.
  A confirmation re-observes the row and so mints a NEW incarnation for the same
  verdict, and `settle_confirmed_and_carry` releases the claim and moves the
  resident state onto the minted incarnation under one lock acquisition, so the
  release and the carry are never separately observable. The observation that
  MINTS the incarnation necessarily precedes that section, so a window remains in
  which the row is minted and canary state has not moved; a request planned in it
  carries the old incarnation and is refused by the monotonic checks below rather
  than being allowed to write. Keyed off the incarnation the canary was planned
  at, and gated on `owns_current_incarnation` BEFORE the observation, so a
  straggler neither refreshes the row's decay nor increments its `observations`.
  The count is carried, never incremented: only a durable writer ack may raise
  it. The IN-FLIGHT count is ZEROED rather than carried, because every guard still
  outstanding was opened against the superseded incarnation and drops
  incarnation-scoped -- carrying the number would leave a total no drop can ever
  decrement. A refused confirmation (Stale / Reserved / Exhausted) settles
  INCONCLUSIVE instead, preserving `modified_since_confirmation` for a later
  disproof to charge -- a confirmation that did not persist vouches for nothing.
  See `field_verdict.rs`'s own `record_canary_confirmation` doc for why a
  stranded incarnation TERMINATES a request rather than merely slowing it.
  The disproof drops the identity's canary state ONLY on a removal that actually
  removed a row: both a REFUSED removal and an APPLIED one that found nothing
  resident leave it, because dropping it would lift the suspension the settlement
  just set while the row it describes may still be acting. That retained
  suspension is STICKY and a relearn does NOT lift it -- learned incarnations are
  per-entry and start at zero, so a relearned row typically returns on the same
  incarnation and the monotonic admission reads it as current, reseeding nothing.
  It is lifted by dropping the state: a clear that applies, a completed operator
  purge, a change of the provider entry's address (`forget`), or a restart's cold
  rebuild. The eligibility predicate deliberately does
  NOT compare incarnations on the suspension branch -- a stale snapshot already
  fails its confirmation check, so the comparison would be dead logic.
  An operator purge lease on the guard's own key refuses `commit`/`clear` the
  same way through the shared `purge_leases` guard the lease reserved --
  `Reserved`, not `Stale` -- releasing the slot and mutating and emitting
  nothing, so a purge in flight and a repair settling the same identity never
  race each other's write.
  `loopback_target_suppresses_minting` is the
  suppression predicate: keyed on the target base URL alone, never the
  configured kind and never a non-default-base heuristic. Local means a
  loopback address in any spelling, an unspecified wildcard address, the
  RFC 6761 `localhost` name or its subtree, or an exact match against the
  closed set of stock hosts-file aliases; names are compared on whole labels
  with all terminal dots trimmed, and it fails toward suppression for a
  non-http(s) scheme and for a base naming no host (including a malformed
  address literal). Classification is SYNTACTIC and bounded: it resolves
  nothing, so an arbitrary DNS name pointing at a local address is
  deliberately outside the contract -- no resolver enters dispatch. Inferring
  an address from a name's SHAPE was tried and removed as wrong in both
  directions; the anti-regression test pins those names as remote
- `src/field_verdict_tests.rs` -- `include!`d unit coverage of the verdict
  lifecycle: minting and clearing, the pre-flight eligibility predicate across
  the quorum and the canary outcomes, and the refusal of a canary-disproved
  identity in the window before its durable clear lands
- `src/field_verdict_value.rs` -- the value a field verdict applies and its
  persisted codec (root: `VerdictValue`). `VerdictValue::{Shape(&'static
  str), Ceiling(u32)}` encodes to the ledger's `upstream_token` as
  `shape:<token>` / `ceiling:<u32>`; `decode(token, ValueSlot)` is STRICT
  against the code-owned row's closed set (`ValueSlot::Shape(members)` /
  `Ceiling`) -- unknown or mismatched prefix, non-member shape, non-canonical,
  zero or out-of-range ceiling, empty or non-ASCII -> `None` plus a WARN
  (`field_verdict_value_malformed`) and `malformed_total()`. A decoded shape is
  the row's own `&'static` member, never the stored text. A rewrite or ceiling
  commit (`FieldRepairPlan::commit_pending` -> `FieldRepairGuard::commit`) carries
  `Some(Shape)` / `Some(Ceiling)` on `CapabilityLearnEvent::value`, and
  `routectl-cli`'s `capability_ack_drain` writes it to `upstream_token` (NULL
  for a drop). `FieldValueStore` holds each identity's resident value keyed
  by the incarnation it was recorded at (`value_at`, `values_at` for many under
  one lock, `latest`, `record`, `forget`): a lookup naming any other lifecycle answers nothing.
  `canonical_ceiling(digits)` exposes the ceiling codec rule to the rejection
  parser
- `src/field_canary.rs` -- per-`FieldVerdictKey` canary and confirmation-quorum
  state, shared behind an `Arc` alongside `FieldVerdictRegistry`'s own
  in-flight set. STATE ONLY, one `Mutex<HashMap<FieldVerdictKey, CanaryState>>`
  under one lock per identity per critical section: no new table, schema
  version, or parallel store, since every field is either reconciled from the
  learned row's own `observations` counter or is request-local coordination a
  cold boot correctly starts empty. `acknowledge_confirmation(key,
  incarnation, observations)` is the sole write path for the confirmation
  count, and it exists for a caller holding a DURABLE writer acknowledgment
  for `observations` -- not the in-memory `Applied` outcome
  `FieldRepairGuard::commit` (see `src/field_verdict.rs`) reads. Its production
  caller is `FieldVerdictRegistry::acknowledge_durable_confirmation`, which
  validates the event's generation and incarnation against the live acting row
  first; the MONOTONIC incarnation admission here is NOT redundant with that
  check, since the caller validates against the LEARNED row while this validates
  against the resident CANARY state, and a straggler can be current by one and
  superseded by the other. The cold-rebuild seed below remains the other writer,
  for a boot that replays an already-acting verdict.
  `snapshot(key) ->
  Option<CanaryStateSnapshot>` is the read side, consumed by
  `FieldVerdictRegistry::preflight_authorization`; `snapshots_at` answers many
  lifecycles under one lock, each only with its own state.
  `CanaryOutcome` is three-valued -- `Confirmed` (same rejection plus a
  successful repaired retry), `Regressed` (the unrepaired field was accepted,
  so the verdict is disproved), `Inconclusive` (anything that proved neither) --
  and `settle_canary` routes each to a DIFFERENT set of state, which is why the
  routing lives here rather than at the call site: `Confirmed` restarts the full
  interval and zeroes `modified_since_confirmation` (those requests are now
  vouched for), `Regressed` sets `preflight_suspended` and TRANSFERS that tally
  into the monotonic `disproved_requests_total`, `Inconclusive` reschedules the
  interval and moves neither. `preflight_suspended` is what stops a disproved
  verdict routing traffic in the window before its durable clear -- which can be
  refused -- and only `reset` lifts it. Two counts, deliberately not one:
  `outstanding` falls on each guard's `Drop` (requests applying the repair right
  now), `modified_since_confirmation` does not (requests the verdict has modified
  since it was last confirmed) -- conflating them would report roughly zero
  affected requests for every verdict. `outstanding_unconfirmed_total()` sums the
  latter across every resident identity and `disproved_requests_total()` reads the
  lifetime alarm; both are surfaced through `Router::field_repair_counters` (see
  `src/router/field_verdict_observability.rs`). The alarm lives OUTSIDE the
  per-key map because a disproved verdict's own state is dropped by the clear
  that follows it, and it counts REQUESTS AFFECTED rather than canary attempts.
  `tick_cadence` reports DUENESS rather than a bare trip, and the distinction is
  what stops a later closed-table row being starved: the countdown resets on the
  trip but the `due` flag is STICKY, cleared by exactly one event -- a successful
  `claim_canary`. So a trip whose claim is unavailable (an earlier interval's
  canary still in flight, or a request whose sole settlement slot a sibling row
  owns) leaves the identity due for the NEXT eligible request instead of
  postponing re-verification by a further full interval, which for a
  consistently-denied row would be indefinitely. `due` rides the
  `CanaryStateSnapshot` so a caller can read it without holding the lock.
  `tick_cadence`, `begin_modified_request` (RAII `ModifiedRequestGuard`,
  saturating rather than wrapping since neither count is divided into anything),
  and `claim_canary` (RAII `CanaryClaimGuard`, whose every effect -- settlement
  AND release, including the unsettled `Drop` path -- is scoped to the
  incarnation the claim was taken at, so a claim superseded by a reload retires
  only its own state and can never free the slot a live canary of the new
  incarnation holds) all route through `admit_incarnation`, which makes
  incarnation transitions MONOTONIC: a NEWER caller reseeds the slot wholesale (a
  fresh lifecycle inherits no cadence, claim, or confirmation count), an EQUAL one
  continues against it, and an OLDER one is a straggler that mutates NOTHING.
  Direction matters because the three write paths are reachable by a request
  planned before a confirmation carried the identity forward: a direction-blind
  reseed let such a straggler reset the live lifecycle's confirmations, tally,
  claim, and cadence. Refusal is reported so the planner fails open -- `tick_cadence`
  returns not-due and `begin_modified_request` returns `None`, both of which make
  the request forward unchanged rather than apply a repair nothing would account
  for, and `claim_canary` returns `None` so a straggler is never admitted
  alongside the live canary. `seed_from_rebuild(key,
  incarnation, confirmations, due_immediately)` is the cold-rebuild entry
  point `Router::seed_field_canaries_from_ledger` (see `src/router/mod.rs`)
  calls for every resident `field:` entry right after
  `capability_rebuild::rebuild_capabilities_into` replays the ledger; it
  always replaces resident state wholesale (a rebuild is itself an
  incarnation-defining event) and forces the cadence countdown to `1` --
  the very next eligible request -- when the rebuilt entry is already acting
  (routing traffic away), rather than making a live route-away wait a full
  cadence cycle before its first post-boot canary. `reset(key)` drops all
  resident state for a key, called from both a probe-settled clear
  (`FieldVerdictRegistry::clear`), a canary disproof
  (`FieldVerdictRegistry::record_canary_disproof`), a completed operator purge
  (`Router::finalize_learned_capability_purge`, see
  `src/router/capability_purge.rs`) and an address change
  (`FieldVerdictRegistry::forget`), so a later re-learn of the same identity
  never inherits a stale cadence, claim, or confirmation count from an
  incarnation that no longer exists
- `src/field_canary_tests.rs` -- `include!`d unit coverage of the registry's
  state machine in isolation from dispatch: the cadence arithmetic, the
  three-way settlement routing, the two counts' differing decrement rules and
  their saturation, and the incarnation scoping that keeps a superseded claim
  from releasing a live one. Several tests are written as named mutation checks,
  each documenting the edit that turns it red
- `src/probe_scheduler/mod.rs` -- `ProbeScheduler` over one
  `Mutex<SchedulerInner>` (the job table, terminal tombstones, retirement floor,
  and counters), plus `Job`/`JobPhase` and every state
  transition: activate, lease, settle/release, reschedule, defer, tombstone,
  retire, cancel. `in_flight()` is the ONE reading `lease_due` and the snapshot
  both use, so `PROBE_MAX_CONCURRENCY` bounds real simultaneous background work.
  An exhausted plan is tombstoned for the incarnation. `retire_before` KEEPS a
  retired IN-FLIGHT row while
  dropping queued and backing-off ones: a live upstream operation must keep
  occupying its slot across a reload, or the replacement router's next lease
  admits work on top of it and real load exceeds the ceiling
  with no counter showing it. The retained row is non-leasable (the raised
  `retired_below` floor already refuses it) and is swept by `release` when its
  lease settles or drops, reported STALE so it cannot reschedule, tombstone into a
  retired incarnation, or report a spent free step. `cancel_all` clears in-flight
  rows too, and the asymmetry is deliberate: after a shutdown there is no later
  admission for an under-count to mislead, and the caller must not wait on an
  upstream. `release` is MODULE-PRIVATE (the descendant `lease` reaches it; a
  sibling forging it would free a slot whose operation is still running -- measured: at `pub(super)` a planted sibling
  call compiles, module-private makes it `E0624`).
- `src/probe_scheduler/lease.rs` -- the RAII `ProbeLease` guard a worker holds
  while a free operation runs, and `ReleaseOutcome` (`Stale` vs
  `Committed { free_spent }`, the settling critical section's own answer to "did
  advancing the cursor run the plan out"). `ProbeLease::new` is `pub(super)` with
  private fields, so only the scheduler's leasing critical section can mint one.
  Split out of `mod.rs` for file size; names and surface are unchanged.
- `src/probe_scheduler/debug.rs` -- the hand-written, field-less `ProbeScheduler`
  `Debug` (`ProbeScheduler { .. }`): it renders nothing from the job table and
  never takes the scheduler lock. `Job` and `SchedulerInner` implement no `Debug`.
- `src/probe_scheduler/schedule.rs` -- the `SchedulerInner` methods that move one
  job's schedule: `defer_without_charging_attempt` (bounded by
  `PROBE_MAX_DEFERRALS`, evicting without a tombstone), `reschedule_or_abandon`
  (the single place a retry is scheduled, so no path can schedule an unbounded
  one), and `tombstone` (bounded, idempotent, raising an incarnation-level
  SATURATION marker rather than failing open when capacity is exhausted). Split
  from `mod.rs` for file size; still `SchedulerInner` methods under the scheduler's
  one lock, so no locking or surface changed.
- `src/probe_scheduler/bounds.rs` -- the queue, concurrency, timeout, backoff,
  attempt, deferral, and tombstone-capacity limits as code constants.
- `src/probe_scheduler/vocab.rs` -- the closed validator / outcome /
  settlement / activation tokens, `ProbeSchedulerSnapshot`, and
  `validator_plan` (`[CountTokens]` for a count-token lane, otherwise empty,
  which activation refuses).
- `src/probe_scheduler/payload.rs` -- `ProbePayload` and every capture-time
  refusal. `PROBE_MODELED_DISPLAY_VALUES` restricts the probed value to the
  vocabulary the egress models (`summarized` / `omitted` / `updates`); the rule
  is a denial-of-probing guard rather than a memory one, since a settlement is
  terminal for the incarnation and an unmodeled value would let one client's junk
  tombstone the lane for every other client. It also SUBSUMES the byte ceiling
  that used to sit beside it: every accepted value is one of three fixed
  literals, so a length check on the field was unreachable and is gone. Ceilings
  on the beta half:
  `PROBE_BETA_MAX_COUNT_PER_SOURCE` / `PROBE_BETA_MAX_TOKEN_BYTES` (per source)
  and `PROBE_BETA_MAX_TOTAL_BYTES` (combined across both). Stores the client and
  operator beta sets SEPARATELY -- the egress composes them at different
  points (the client set leads the header, the operator set is unioned after
  the configured betas), so a union reapplied to either carrier would send a
  header the admitted request did not -- plus the originating
  Claude-Code classification as a BIT (presence is all `is_non_cc` reads, and a
  scheduler has no business holding a session id across a queueing delay). The
  count bound is read off `len()` BEFORE any per-token work and dedupe runs
  through a `BTreeSet`, so a pathological input costs one length read rather
  than an O(n^2) scan. A payload is retained only by a tracked JOB, so total
  retained payload bytes are bounded by `PROBE_QUEUE_DEPTH` times the
  per-payload sum. `is_retainable_beta` REFUSES (never sanitizes) a token
  carrying a comma, CR, LF, or any control char: the egress joins betas into one
  comma-separated header, and a rewritten token is a different flag.
- `src/probe_scheduler/test_support.rs` -- shared fixtures for
  `probe_scheduler/queue_tests.rs` (queue mechanics),
  `probe_scheduler/plan_tests.rs` (the validator plan and its refusal), and
  `probe_scheduler/concurrency_tests.rs` (parallelism, deferral occupancy).
  - `src/probe_scheduler/retirement_tests.rs` -- an `include!`d fragment of
    `concurrency_tests.rs`: a retired in-flight row stays counted and blocks a
    new lease until its lease settles, a DROPPED lease on one returns its slot
    too, and shutdown clears in-flight rows where retirement keeps them. Named
    mutation check: removing the in-flight retention reds the first two.
- `src/capability_rebuild.rs` -- boot warm-rebuild of the learned registry
  from the persisted capability-event ledger. Owns the `CapabilityLedgerReader`
  dependency-inversion trait
  (`tombstone` + `read_events` + `clock_lead`, the concrete reader lives in the
  binary that bridges the usage crate), the router-side `CapabilityEventRow`
  (`#[non_exhaustive]`, built through `new`, carrying `observed_at: Instant`
  plus the RAW persisted verdict/phase/source/tier/evidence-class tokens so
  replay parses them open-set-tolerant), the `ReplayTombstone` boundary
  descriptor (`rowid` + stamped `catalog_version`/`overlay_revision`), and the
  `CapabilityRebuildSummary` tally. `should_replay(event, tombstone) ->
  ReplayDecision::{Replay, SkipBoundary}` is the pure replay-boundary seam:
  `SkipBoundary` at-or-before the tombstone rowid (unconditional, every key
  class); every post-tombstone row replays whatever revision it carries,
  except a row under `MODEL_ACCESS`, a key kept in memory only. The frozen stamps
  every event and tombstone carries are `FROZEN_CATALOG_VERSION` /
  `FROZEN_OVERLAY_REVISION` (root re-exports). `rebuild_capabilities_into(reader, registry,
  providers)` -- `providers` is the current `[providers]` table the owner
  check holds each lane-keyed row to -- replays
  survivors in append order (ascending rowid, so negative-then-cleared is
  deterministic): the source token is parsed once and
  threaded into the shared admission so probe and live rows run the SAME arms
  -- `verified` -> `observe_positive(source)` (requires a recognized evidence
  class, else skip + DEBUG), `broken` -> `observe(tier, phase, source)`, or
  `replay_refused_recheck` for a `RECHECK_REFUSED` row whose key holds an acting
  negative with routing authority,
  `suspect` -> `observe(tier, F3, source)` (requires phase `f3` AND a
  recognized evidence class -- the live path always mints suspect at F3 with a
  class, so both fail closed on mismatch), `cleared` -> `remove_keyed` (drops
  the resident negative so a probe-settled clear does not resurrect across
  restart; a probe-sourced clear reaches the same source-agnostic removal
  arm), a probe-source row bumps the by-source `replayed_probe` tally
  alongside its by-verdict counter, `skipped_revision` is a retained
  tally that stays 0, unrecognized verdict/source/tier/phase ->
  skip + DEBUG (the caller's aggregated INFO carries the tallies), never panic. Each post-boundary row is first mapped to the
  current vocabulary (`capability_vocab::map_to_current`, the row carrying
  `vocab_version` via `with_vocab_version`); an unmappable row bumps
  `skipped_vocab` and never reaches an arm; a row in any namespace whose lane
  key does not parse as a `StateKey` bumps `skipped_lane` (before the owner
  check); a lane-keyed row that fails
  `capability_owner::owner_decision` against the `providers` table the caller
  passes bumps `skipped_owner`; a field-namespace row no field-repair guard
  could have written (namespace reached only after normalization, or a non-live
  source on any verdict but `cleared` -- a re-check probe's clear is
  probe-sourced) bumps `skipped_namespace`. A field row whose repair row writes a value
  decodes `upstream_token` strictly (`VerdictValue::decode`); a refused token
  replays as a plain negative and bumps `degraded_value`.
  `rebuild_capabilities_with_values` also returns `ReplayedFieldValues`
  (`value_for`, `attach`) for the caller that owns the value store. A missing
  tombstone replays nothing (fail-closed; the caller writes the fresh boot
  tombstone)
- `src/capability_owner.rs` -- the one pure owner predicate
  `owner_decision(lane, recorded_kind, providers) -> OwnerDecision`
  (`Owned | EntryRemoved | KindChanged | KindUnrecorded`): a learned fact
  belongs to its lane's `[providers]` entry only while that entry exists under
  the recorded kind; an empty recorded kind is unowned. Shared by boot replay
  (`skipped_owner`) and the hot-reload owner sweep. It sees no address:
  `address_digests(providers)` gives each entry's address digest and
  `moved_addresses(previous, next)` the entries whose address differs or is
  new, which the reload and the ledger read use to leave out facts learned
  elsewhere. `recorded_kind_decision(recorded, current)` is the
  kind-only half the registry's acting lookups apply to each resident entry
- `src/capability_matcher.rs` -- the single shared closed-set resolver mapping
  a use-time upstream rejection to the CANONICAL capability it names, in the
  request-capability namespace (`derive_feature_keys` vocabulary) so learn
  capture, the act-side route-away/strip lookup, and probe same-capability
  settlement all meet on identical keys.
  `resolve_requested_capability(provider_kind, err, cf) -> Option<(FeatureKey,
  SignalTier, FailurePhase)>` is the sole entry point (re-exported at the
  crate root for the capability-probe surface); the third element attributes a
  detection phase (the wire-token arms are `F1`, the feature-naming arm is
  `F2`). Three arms off `FailureClass`: a `FeatureUnsupported` classification
  is self-identifying -- for `openai-compat` the class token is an
  `error.code` (NOT a capability) and `/error/param` is a WIRE param name
  (also not the request key), so it maps the param onto the request-capability
  namespace through a CLOSED set: the `OPENAI_PARAM_TRANSLATIONS` table
  (`response_format` -> `structured_output`) for wire params the request side
  keys differently, plus a passthrough for a param that -- after
  `feature_keys::canonical_tool_key` + `normalize_capability_key` -- is ALREADY
  a `WELL_KNOWN_CAPABILITY_KEYS` entry (a typed built-in an upstream rejects
  by `type`); a param outside that closed set, or a missing param, yields
  `None` (EXCEPT the closed `OPENAI_PARAMLESS_ROUTE_AWAY` set --
  `unsupported_country_region_territory` -- whose paramless geo/region block
  keys on the code token itself). `OPENAI_PARAM_TRANSLATIONS` is the extension
  point for new provider body surfaces. Other providers (Bedrock) carry a
  field path in the token and normalize it directly. The `anthropic-api`
  `BadRequest` arm, after the feature-naming arm, tries
  `match_anthropic_tool_rejection` (the Bedrock `extract_unsupported_tool_type`
  extractor keyed through `rejected_tool_type_capability`), then
  `match_anthropic_exact_phrase` (`ANTHROPIC_EXACT_PHRASES`, byte-exact,
  both `SelfIdentifying` F1), then the inferred whole-phrase table
  (`ANTHROPIC_INFERRED`); the `openai-responses` arm has its own
  table whose replay-rejection row is PREFIX-anchored (the real message ends
  in a variable enumeration of accepted content prefixes) and resolves to
  `REASONING_REPLAY`, never `THINKING` -- the lane rejects a replayed
  artifact, not reasoning itself. The `bedrock` `BadRequest` arm instead
  reads a FLAT `{"__type","message"}` AWS envelope via its own top-level
  `bedrock_flat_field` reader (distinct from the nested
  `upstream_error_field`, same `MAX_ERROR_BODY_BYTES` cap) and runs the
  message through an anchored-template engine (`extract_bedrock_capability`):
  each `BedrockTemplate` (`prefix`, `suffix`, `TokenKey` step) extracts one
  token that must pass `routectl_core::is_safe_token`; its step turns the
  token into a key for a `SelfIdentifying` signal -- `TokenKey::ToolType`
  (`tool_type_key`, open: the type minus its date suffix, the key
  `derive_feature_keys` emits for that `tools[]` type) or
  `TokenKey::Translated` (normalize via `normalize_capability_key`, then a
  CLOSED translation table). The arm gates on
  `is_bedrock_validation_exception` (the lifted, namespace-stripped
  `upstream_type == "ValidationException"`) BEFORE the message read: the
  captured must-not-learn rejections (bad model id, unknown beta flag) share
  the learnable rejection's exact flat shape, so only the lifted discriminator
  may unlock a match. The gate compares through
  `routectl_providers::aws_exception_type_is` against the crate's
  `VALIDATION_EXCEPTION_TYPE`, so a discriminator arriving still namespaced
  (an intermediary that bypassed the provider lift) matches identically to the
  bare token instead of being silently missed. `BEDROCK_VALIDATION_TEMPLATES` are grounded in captured
  400s (`tool type '<type>' is not supported for this model`, open tool-type
  step, so `web_search_20250305` -> `web_search` and an unseen type learns
  with no table edit; `<field>: Extra inputs are not permitted`, closed
  `BEDROCK_TOKEN_TRANSLATIONS` step) -- a rejected wire field name with no
  row stays dormant; new keys fall to `action_for`'s `RouteAway` default. The trimmed message loses at most one Converse
  wrapper (`routectl_core::strip_converse_errors_prefix`) before any leg
  reads it, so templates, extractors and phrases match InvokeModel and Converse alike.
  When no template matches, two hand-written extractors read the
  middle-anchored tool-type rejections (`match_bedrock_tool_rejection`):
  `extract_pydantic_tool_tag` (`tools.<1-5 digits>: Input tag '<type>' found
  using 'type' ...`; the `tools.` head keeps the `messages.*` tag rejection
  out) and `extract_unsupported_tool_type` (`'<model>' does not support tool
  types: <type>. Did you mean one of ...`, exactly one type); both parse the
  whole head, fail closed on any deviation, and key through `tool_type_key`.
  When neither matches, `BEDROCK_VALIDATION_PHRASES` is
  checked by exact equality on the whole unwrapped message; one row maps
  the forced-`tool_choice` rejection to `forced_tool_choice` (the same phrase
  is an `ANTHROPIC_EXACT_PHRASES` row for the first-party lane), another maps
  `output_config.format: Extra inputs are not permitted` to
  `structured_output` (a phrase, not a field row, because Bedrock
  normalization collapses every `output_config.*` path to `output_config`).
  A guardrail test requires every closed row's target to be producible by a
  named canonical request's membership vocabulary. `pub is_bedrock_validation_exception` also lets the
  learn site flag drift when a real `ValidationException` matched no template.
  A third F2
  FEATURE-NAMING arm handles a `BadRequest` whose nested `error.message` names
  the offending feature explicitly: `match_feature_naming` runs the message
  through the same anchored-template engine shape
  (`extract_feature_naming_capability`, `(prefix, suffix)` + a CLOSED
  translation table, `SelfIdentifying` signal at `FailurePhase::F2`) against
  per-provider tables (`ANTHROPIC_FEATURE_NAMING_TEMPLATES` / `_TRANSLATIONS`)
  that also ship EMPTY, so F2 never fires on real traffic until grounded; it
  is tried before the inferred arm so a self-identifying feature name outranks
  inferred prose. `pub has_feature_naming_table(provider_kind)` reports
  whether a provider carries an F2 table, letting the learn site fire
  feature-naming drift only for a provider whose (empty) table matched
  nothing. Both nested body reads share one `upstream_error_field` extractor
  capped at `MAX_ERROR_BODY_BYTES`. Every other class / provider /
  malformed-or-oversized body yields `None` -- no other classification arm
  learns, and unresolvable rejections never learn (this closed-set +
  no-learn-on-unknown replaces the removed cross-namespace capture gate)
- `src/override_registry.rs` -- operator capability-override read-model, built
  from `Config` at `Router::new` (rebuilt on reload since reload constructs a
  fresh Router) and held on `Router` (accessor `Router::override_registry`).
  `OverrideRegistry::build` flattens `[capability.overrides.<spec>].unsupported`
  -> `RouteAway` and `.force_supported` -> `ForceSupported` into one map keyed
  `(target_spec, normalized_capability_key)` -> `OverrideVerdict`. Keys
  normalized via `routectl_core::capability::normalize_capability_key` with
  the target's provider kind, then a `beta:` key's flag lowercased via
  `beta_override_key`, so a stored override meets a normalized lookup and
  beta flags match in any case (a pair differing only in case lands in one
  cell, so `validate_capability_overrides` rejects it as contradictory).
  `resolve(provider, nickname, cap, kind) -> Option<OverrideVerdict>` consults
  the model-scoped cell, then the provider-scoped cell (model wins).
  `validate_capability_overrides` (wired into
  `factory::collect_config_validation`, so `serve` load and `config check`
  both see it) fails a config where one `(target,
  capability)` cell carries contradictory `RouteAway` + `ForceSupported`
  verdicts, naming the cell and both sources; identical duplicates pass.
  `snapshot()` returns rows. The routing consult that reads this model lives
  in `router.rs`. `split_target_spec(spec) -> (provider, Option<nickname>)`
  is the ONE first-colon-only parser for the two-tier grammar (a nickname may
  itself contain `:`); `provider_of_spec` and the beta-floor warnings
  delegate to it so no site can read a spec differently
- `src/capability_display.rs` -- the panel-only display tokens a read-only
  surface renders for a capability cell: `FORCED_SUPPORTED` /
  `FORCED_UNSUPPORTED` / `VERDICT_MIXED` / `VERDICT_UNREPRESENTABLE` and the
  source tags `SOURCE_{PIN, REPRESENTABILITY, OVERRIDE, LIVE, PROBE, SEED}`, which `capability_precedence::resolve_display` picks among,
  plus the learned evidence grades `EVIDENCE_{PENDING, ADVISORY,
  AUTHORITATIVE, VERIFIED}`. `capability_label(key)` is the one
  plain-language name a surface shows for a capability key (an approved
  sentence-case label for each well-known key, closed-table field path and
  effort level; any other key, every beta flag included, reads as itself with
  its underscores spaced). A sibling table test pins each tier's display
  projection
- `src/capability_precedence.rs` -- the one pure precedence resolution for a
  `(target, capability)` cell. The tier order `pin > representability >
  override > learned > seed` lives once, in the private `PRECEDENCE`
  list; the dispatch stages and the display mode both walk it, `Layer`'s
  `Ord` is its position there, and a const assertion keeps the operator
  tiers leading it. Staged so a decided cell
  never reaches the claiming learned read: `resolve_operator(pinned,
  override_verdict, CellContext) -> Stage { Decided(Resolution) |
  Open(OpenCell) }`, then `resolve_open(learned: Option<LearnedInput>, seed,
  OpenCell) -> Resolution`. `Resolution` has two axes, `Wire { Send |
  Withhold | Strip | Adjust }` (`Adjust`, a refused request field removed or
  changed, in display mode only) and `Routing { Keep | Tail | Drop }`, plus `layer`
  (`Layer::as_str`: `pin` / `representability` / `override` / `learned` /
  `seed`), `supported`, `as_str` (the `ACTION_*` tokens) and
  `hard_exclusion_eligible`. A pin decides a beta key outright (send) and on
  a feature key only rules out strip. `LearnedInput::{from_reading,
  from_entry}` adapt a dispatch read or a snapshot entry;
  `CellContext::{new, for_lane}` build the cell facts (kill switch, beta key,
  droppable, representable), and `dispensable` marks a cell whose request runs
  without the capability; `operator_pins_capability` is the one pin
  predicate. `RefusalEffect` (`Edited` / `MayMove` / `Due`, read by
  `Resolution::refusal_effect`, display mode only) is what a learned refusal
  does to a request where the router's `RefusalAnswer` confirms it, or that it
  is due for a re-test. Owns
  `SeedCell` and the `ACTION_*` tokens
- `src/capability_precedence/display.rs` -- the display mode of the seam:
  `resolve_display(DisplayInputs) -> Resolution` walks `PRECEDENCE` once,
  returns the same winner as the staged resolution, fills `overridden` (the
  next tier with an opinion), and picks the signal a read-only surface shows
  (`Resolution::display_{layer, verdict, supported, source}`: the strongest
  tier HOLDING a signal, so an advisory or uncorroborated learned negative,
  or any learned signal with the kill switch off, still shows while
  the action comes from the deciding tier); `display_evidence` grades a shown
  learned signal with the `capability_display::EVIDENCE_*` tokens (`None`
  when another tier's signal is shown). Pure: no probe admission, no
  `in_flight`, no metric
- `src/capability_vocab.rs` -- map-on-read for the persisted capability-event
  vocabulary: stored rows are never rewritten; replay maps each row's tokens
  forward from its `vocab_version` (NULL = `LEGACY_VOCAB_VERSION` 1) to
  `CURRENT_VOCAB_VERSION` through the pure per-step `VOCAB_STEPS` rename table
  (`VocabStep { from, renames: [Rename { field, from, to }], retire_all }`,
  `to: None` retires a token, `retire_all` every row of that version).
  `map_through(row, steps, current)` is the generic seam (table-driven tests
  run a three-version ladder); `map_to_current` applies the production ladder,
  whose v1 -> v2 step retires every v1 row (v1 keyed lanes by nickname, v2 by
  `StateKey`). An unknown version (outside `1..=current`, or a ladder gap), a
  retired version, or a retired token is a `VocabSkip` and the
  row is skipped WHOLE, never partially decoded; `rebuild_capabilities_into`
  counts it in `skipped_vocab`
- `src/capability_strip.rs` -- the strip-vs-route policy plus the single
  request interceptor. `action_for(feature_key) -> CapabilityAction` is the
  const-style policy table: essentials
  (`structured_output`/`computer_use`/`web_search`) and the catch-all `_` are
  `RouteAway` (fail-closed -- an unmapped key is never auto-stripped), while
  the seeded droppables `advisor -> Strip(ToolParam)`, `context_management
  -> Strip(BetaFlag)` and `tool_changes -> Strip(HistoryBlocks)` are stripped
  in place. `strip_plan` is the per-key
  transform, able to remove a capability across MORE THAN ONE surface (`tools`
  type, `anthropic_beta` token, `provider_extras` body key) --
  `context_management` spans the `context-management-2025-06-27` beta token
  AND the `context_management` body key; `advisor` strips only its grounded
  tool shape (no beta token is fabricated). `reasoning_replay ->
  Strip(AssistantReasoning)` has NO `strip_plan` row by design: its transform
  is lane-directional, so it lives in `router/replay_repair.rs` instead of
  here. `StripInterceptor` skips that key -- it is not a
  key-only transform -- and is not yet wired to a dispatch repair branch.
  `strip_beta_tokens(feature_key)`
  exposes the beta surface so the dispatch layer's operator-floor-pin guard
  can route away when a stripped token would be re-added downstream.
  The droppable namespace lives in ONE `STRIP_ACTIONS` const table of
  `(key, StripKind)` rows: `action_for` resolves its `Strip` verdicts through
  it and `strippable_keys()` / `is_strippable(key)` (crate-internal: the
  module is `pub(crate)`) enumerate it, so config validation's accept set
  auto-extends in the same edit that adds a droppable and no second list can
  fall behind.
  `effective_action_for(feature_key, essential)` is `action_for` as
  the operator's `[capability] essential` list modifies it: a listed key
  becomes `RouteAway`, everything else keeps the baked verdict. Stateless and
  tightening-only; `action_for` itself stays a pure baked table because the
  interceptor documents purity, and an essential-flagged key routes away
  upstream of dispatch so it never reaches the interceptor.
  `StripInterceptor` (impl of `RequestInterceptor`) applies the transform
  under a snapshot -> strip-in-sorted-key-order ->
  narrow-post-strip-check -> rollback discipline over a per-attempt clone: it
  de-dups/sorts `StripContext.keys` so output is order-independent and
  byte-stable across identical inputs, normalizes an emptied `tools` list
  back to `None` after a
  tool-surface strip (never serializing `tools: []`, which Anthropic / Bedrock
  Invoke reject with a 400), and on a strip-created hazard restores the
  touched surfaces and returns `Outcome::Reject` for the caller to route away.
  `validate_post_strip(req, stripped_tools)` guards two hazards, and only when
  the strip actually touched the tools surface (`stripped_tools`) so a
  pre-existing invalid request -- e.g. a mandatory `tool_choice` over no tools
  before this run -- is never misclassified as a rollback: a dangling forced
  `tool_choice` naming a removed tool, and a mandatory `tool_choice` over
  now-empty tools (`tool_choice_is_mandatory` matches Anthropic `any`/`tool` +
  OpenAI `required`/`function`; `tools_are_empty` treats
  `None`-after-normalization or an empty list as empty). `Outcome` =
  `Unchanged`/`Stripped`/`Reject`; the dispatch hook lives in
  `router/feature_filter.rs::apply_strip_interceptor`

### Tests

- `tests/factory.rs` -- secret-store-backed provider construction across all
  four provider kinds
- `tests/factory_context_management_warning.rs` -- coverage for the
  `context_management` + `history_reasoning != "preserve"` consistency WARN
  emitted by `build_resolved_models` (fires once when inconsistent; silent
  otherwise)
- `tests/router.rs` -- coordinator for the router integration test binary:
  shared mock-`Provider` fixtures plus `#[path]` wiring of the per-scenario
  submodules under `tests/router/` (`default_alias`, `dispatch_fallback`,
  `dispatch_meta` (also the requested-model echo on complete and stream),
  `gate_per_attempt`, `retry`, `runtime_policy`); one binary covering fallback-chain semantics and
  runtime-gate behavior
- `tests/learned_capability_loop.rs` -- coordinator for the learned-capability
  loop end-to-end binary: shared upstream/router fixtures plus `#[path]`
  wiring of the scenario submodules under `tests/learned_capability_loop/`
  (`real_envelope`, `learn_and_decay`, `never_learn`, `learned_tail`,
  `streaming`, `bedrock_new_beta`, `anthropic_beta_withhold`,
  `anthropic_beta_repair`); one binary
- `tests/learned_capability_loop/bedrock_new_beta.rs` -- a beta flag
  routectl has never seen crosses a real Bedrock lane (Invoke and Converse)
  against a mock bedrock-runtime: sent verbatim, repaired after the named
  rejection, learned as one `beta:` negative, withheld on the next request;
  plus operator-override and floor+client dedup controls
- `tests/learned_capability_loop/anthropic_beta_withhold.rs` -- an
  `unsupported = ["beta:<flag>"]` override keeps the flag off a real
  anthropic-api lane's `anthropic-beta` header (own-OAuth, exact Anthropic
  host resolved to a mock), for non-CC and genuine-CC requests, with the
  floor and client order intact
- `tests/learned_capability_loop/anthropic_beta_repair.rs` -- the committed
  Mantle beta-rejection capture on a real anthropic-api lane: the engine
  re-sends without the named flag, learns one `beta:` negative, and the next
  request withholds it before the wire
- `tests/live_learned_capability.rs` -- live-network smoke of that loop
  against the real openai-compat provider at `ROUTECTL_LIVE_BASE_URL`;
  `test = false` behind `live-integration`, so it runs only when named
- `tests/delta_config.rs` -- pins the delta-config contract through real TOML
  loads: one `[retry.classes] <class> = <n>` count changes only that class
  and every other class keeps its baked default via `resolved_class`; Vec
  fields replace whole; map fields merge per-key; an empty class table equals
  absent. Test-only --
  the semantics live in `class_policy`/serde, not a merge module
- `tests/codex_identity_build.rs` -- single-test binary pinning that
  `build_resolved_models` installs the configured `codex_version` into the
  process-global resolved identity (set-once OnceLock; isolated binary so no
  other test contends for the slot)
- `tests/codex_identity_probe_reject.rs` -- single-test binary pinning the
  unvalidated direct-build path (probe/doctor config load skips
  `validate_codex_version`): an illegal `codex_version` does not panic,
  rejects to the pinned identity, and emits the fallback WARN
- `tests/codex_identity_reload_pending.rs` -- single-test binary walking boot
  -> changed-reload -> same-value re-install: boot INFO fires once, a refused
  re-install with a different value WARNs pending-restart (no false INFO), and
  a same-value no-op stays silent
- `tests/codex_identity_contained_build.rs` -- serial binary pinning that the
  factory gives the codex session and installation ids only to a managed
  codex login on chatgpt.com: it mints the installation id once and adopts it
  on the next build, while the env-bearer chatgpt, api-key and mantle lanes
  read no session id, create no id file and stamp none in the body
- `tests/codex_identity_refused_entry.rs` -- single-test binary pinning that a
  direct build the provider plan refuses leaves the process-global codex
  identity unset, so the next accepted entry installs its own version
- `tests/forwarded_auth_terminal_log.rs` -- structured-log safety for the
  forwarded-credential terminal path: an upstream 401/403/429 on a forwarded
  target surfaces verbatim (no refresh, no fallback) with a bounded,
  credential-free log shape (pre-dates the codex-identity work; listed here to
  close a tests-inventory gap)
- `tests/config_folder_defaults.rs` -- single-test binary: with
  `XDG_CONFIG_HOME` and `HOME` unset, relative or empty, the `[usage]
  db_path` and `[mitm] cert_dir` defaults are empty paths (never relative to
  the cwd); an absolute `XDG_CONFIG_HOME` is the positive control
- `tests/provider_entry_flat_shape.rs` -- the flat `[providers.X]` entry:
  an unknown key is refused despite the flattened runtime policy, the
  flattened keys parse, `cloud` refuses unknown keys, and `base_url` plus
  `cloud` is refused by key name; each with a clean control
- `tests/provider_roles_round_trip.rs` -- one row per provider role (base
  URL, managed pool, cloud-code seat, Bedrock and Mantle over a temp AWS
  profile): each parses, validates, builds against a scripted store,
  serializes and reparses to the same providers table; row count asserted
- `tests/cloak_relocation_refusal_fallback.rs` -- a cloak relocation refusal
  on the own-OAuth seat falls back with the pristine canonical request and
  leaves that seat's breaker closed, also under a raised `[retry.classes]`
  bad-request retry cap (one attempt, empty capability registry); a debiting
  control opens it
- `tests/status_class_source.rs` -- a status's failure class comes from the
  built-in table plus `[retry.classes]` only: same-provider retry, fallback
  and the committed-stream breaker settle by the built-in class, each path
  with a positive control that does move it
- `tests/cross_lane_sampling_strip.rs` -- cross-lane fallback hop onto the
  own-OAuth Anthropic seat: the first hop receives the caller's sampling
  verbatim and fails fallbackably, the OAuth hop ships a sampling-free body
  with `stop_sequences` intact, the canonical request is unmutated, and one
  DEBUG strip event correlates to the dispatching request id. Carries a span-aware
  capture layer (the shared testkit capture is event-only)
- `tests/cross_lane_system_fingerprint_fallback.rs` -- Gemini -> OpenAI
  Responses fallback against mock upstreams: system-content filtering on each hop
- `tests/context_window_same_upstream.rs` -- the real Responses provider
  against mock upstreams: an in-stream context-window `response.failed` skips
  every later chain entry on the same upstream id, another id serves, and
  when every entry fails the context-window refusal is returned
- `tests/cross_account_replay_strip.rs` -- the real Responses provider on the
  Mantle lane against mock upstreams: a refusal of another account's encrypted
  reasoning is answered once without it, whole and streamed, and teaches
  nothing
- `tests/precontent_carriage.rs` -- the real Responses and Anthropic providers
  against mock upstreams: a stream with more carriage-only chunks before first
  content than the metadata cap commits for a same-dialect client as it does
  for a client of another dialect
- `tests/translation_drop_per_request.rs` -- translation-drop and lane-seen
  counters advance once per client request across a same-target retry, a
  learned beta repair, a fallback hop and two concurrent requests; the global
  drop delta equals the request's observation-slot count
- `tests/openai_compat_token_source.rs` -- a factory-built openai-compat
  provider reads an `oauth://` token per request, reads an `env://` ref once
  at build, refreshes a managed login once on an upstream 401, and answers a
  rejected credential from the store

## routectl-auth

- `src/lib.rs` -- crate root; the public facade. `memory_store`,
  `secret_capture`, `secret_ref`, and `store` are crate-internal modules
  surfaced only through root re-exports: `MemoryStore`, `SecretRefProblem`, `SecretRef`,
  `CredentialRef`, `SecretScheme`, the `env://` display surface
  (`env_name_for_display`, `secret_uri_for_display`, `NOT_AN_ENV_NAME`,
  `NOT_AN_ENV_NAME_SHOWN`), `SecretStore`, and the secret-capture surface (`ManagedSecretStore`,
  `SecretCaptureError`, `SecretCaptureResult`, `default_secret_dir`,
  `env_ref`); feature-gated re-exports of `LocalProbe`, `LoginOptions`,
  `OAuthError`, `OAuthStore`, `OAuthStoreProjectCache`, `OpenOutcome` under
  `oauth` (incl. the `RefreshOutcome` / `DefinitiveCause` refresh-check
  vocabulary, the `ForcedRefreshError` that `force_refresh` returns, and the
  `PeekedAccessToken` / `PeekedCredential` peek outcomes),
  and the unconditional `CredentialProbeFailure` and `StoredLogin`. Carries
  `#![warn(missing_docs)]`
- `src/store.rs` -- `SecretStore` async trait (get/set/delete, and
  `credential` for a token read with its stored login identity, and the
  `on_auth_failure` / `on_credential_rejected` hooks) for credential
  providers, plus `probe_credential` returning a text-free
  `CredentialProbeFailure` {NotLoggedIn, Unreadable} and `stored_login`
  returning `StoredLogin` {Present, Missing, Unreadable} without a refresh
- `src/secret_ref.rs` -- `SecretRef` enum (`env://`, `file://`, `oauth://`,
  `literal:`) plus URI parser; public `SecretScheme` (root re-export), the
  scheme allowlist (`ALL`, `classify`, `as_prefix`, `as_token`, `From<&SecretRef>`)
  every leak-safe ref label renders from (router build, effective view, seat
  pool; cli `config`, `doctor`, `provider add`), an off-list ref rendering as
  `unknown`; plus `CredentialRef` (root re-export), the parse of a provider's
  one `credential` string into a `SecretRef`, `aws://profile/<name>`,
  `aws://chain` or `forwarded`, with a closed `scheme_label` vocabulary;
  plus `is_env_name` (crate-internal: the portable env var name) and the
  `env://` display rule `env_name_for_display` / `secret_uri_for_display`
  (a name prints as written, anything else as `NOT_AN_ENV_NAME_SHOWN`), which
  `SecretRef`'s Debug also uses
- `src/memory_store.rs` -- default in-process `SecretStore` resolving
  env/file references at read-time (`literal:` rejected); an unset var is named through
  `env_name_for_display`. `MemoryStore::validate` runs the same resolver as
  `get` without logging and returns only the payload-free `SecretRefProblem`
  (`Unresolved` / `Empty`)
- `src/atomic_write.rs` -- unconditional (not behind the `oauth` feature)
  `write_0600_atomic(path, bytes)`, and the crate-internal
  `write_0600_atomic_via` for a caller that names the temp file's prefix: the ONE
  temp-file + fsync + rename + force-`0o600` + parent-dir-fsync (unix only)
  sequence
  shared by every routectl-auth secret writer (the OAuth credentials store and
  the secret-capture primitive). FORCE-sets `0o600` (unlike routectl-router's
  mode-PRESERVING `config.toml` writer -- a secrets file has one correct mode
  a routectl writer always asserts); `ensure_dir_0700` self-heals a widened
  parent-dir mode on every call; after an error `path` holds the old content,
  or the new one when only the flush of the parent directory failed
- `src/secret_capture.rs` -- crate-internal (surfaced via the lib.rs facade),
  unconditional "value/env -> ref" secret-capture primitive.
  `ManagedSecretStore` (owner-only `0700` secrets dir; `open` is fail-closed
  on a non-directory / group-or-world-accessible / unwritable dir and never
  downgrades the posture; `ref_path` percent-encodes the secret name to a
  single traversal-proof filename component; `put` captures a value to a
  `0600` `file://` via `atomic_write` then re-reads-and-byte-verifies,
  removing the file on mismatch), `env_ref(var)` (verifies the var resolves
  non-empty NOW -> `env://` ref, stores nothing), `default_secret_dir()`
  (`secrets` under the shared `routectl_core::config_dir` folder, sibling of
  `credentials.json`; errors when no folder resolves), and
  `SecretCaptureError`/`SecretCaptureResult` (`#[non_exhaustive]`, mapped to
  `Error::Auth` at the CLI boundary via `From`). Consumed by `provider add`;
  source-preference policy (prompt vs env auto-detect) lives in the CLI, not
  here
- `src/oauth/mod.rs` -- crate-internal entry for the OAuth 2.0 PKCE subsystem;
  defines `OAuthError` and re-exports `OAuthStore`, `LoginOptions`,
  `run_login`, `known_provider_ids`, `is_known_provider`, token types, plus
  `credentials_default_path()` for a caller that opens the store at an
  explicit path (hermetic in tests) and still needs the production one;
  `serde_error_summary` renders a JSON parse error as class + position only;
  `OAuthError::for_request` maps an I/O, permission, damage or schema failure of
  the credentials file to the error its caller gives
- `src/oauth/types.rs` -- on-disk schema: `CredentialsFile`, `TokenRecord`
  (incl. optional `session_id` and optional `cloud_project_id`),
  `AccountInfo`, `SecretToken` (Drop-zeroized, redacted Debug),
  `SCHEMA_VERSION`, `unix_now`; the three record types have hand-written
  `Debug` showing only presence flags, counts, timestamps, the schema
  version and a fixed token-type label; `seat_key(provider, label)` composes
  the credentials-map key (bare provider for the default seat,
  `provider#label` otherwise), `seat_description(seat)` names a seat key in
  operator messages (the key when it prints exactly, else a provider-only
  phrase), `TokenRecord::expiry` / `is_due` / `is_expired` / `is_locally_usable`
  are the one reading of a token's life (due five minutes before its expiry,
  or half its life when that is shorter; an unknown life counts as an hour),
  and `CredentialsFile::seats_for_provider` enumerates a provider's
  seats (default first, then sorted labels)
- `src/oauth/file_io.rs` -- atomic load and update of `credentials.json` under the
  shared `routectl_core::config_dir` folder (`default_path` errors when no
  folder resolves); load is TOCTOU-safe (fstat + `0o600`
  enforcement on Unix); `update_under_lock` re-reads and rewrites the file
  under its sibling lock file, trying for `LOCK_WAIT_LIMIT` (5 s) and taking
  the cache write guard for one try at a time, so a lock held by another
  process holds up no reader of the cache (`OAuthError::Locked` after that);
  `load_for_cache` reads under the same guard; a write serializes to pretty
  JSON and delegates to `atomic_write::write_0600_atomic_via` with a temp name of
  its own (temp file + fsync + rename + force-`0o600` + parent-dir fsync on
  unix) -- every writer fault surfaces as `OAuthError::Io`; an update that could
  read the file first removes the temp files of killed saves
  (`remove_leftover_temp_files`), also when it then writes nothing
- `src/oauth/network_fence.rs` -- `cfg(any(test, feature = "test-utils"))`:
  `fence` makes an HTTP client resolve no host name and use no proxy,
  `refused_hosts` lists the names it was asked for; the store's client and the
  CLI's usage poll client use it (re-exported from `oauth::testing`)
- `src/oauth/pkce.rs` -- PKCE verifier / SHA-256 challenge / CSRF state;
  `OsRng`-sourced, Drop-zeroized, constant-time state compare
- `src/oauth/login.rs` -- login flow driver: PKCE bundle, axum callback
  sub-app on loopback, `webbrowser` launch, `--print-url` headless fallback,
  120s timeout; `LoginOptions.label` writes the exchanged record under
  `seat_key(provider, label)` so a labeled login adds a seat without
  overwriting the default
- `src/oauth/rate_limit.rs` -- per-source-port + listener-wide sliding-window
  rate limit on the loopback callback server (turns sustained 400-spam into
  429)
- `src/oauth/store/mod.rs` --
  `OAuthStore`/`Inner`/`SeatCooldown`/`SeatRefresh` (per login: its refresh
  lock, the renewed token that waits for the credentials file, its current
  failure)/`LocalProbe`/`OpenOutcome` shared types
  and the `PeekedAccessToken` (`Ready | NotReady | Missing`) /
  `PeekedCredential` (redacted `Debug`) peek outcomes
  + open/lifecycle:
  `open`/`open_or_degraded`/`open_default`/`open_default_degradable`
  (start-and-degrade contract),
  `path`/`http`/`read_record`/`load_error_cause`, `unreadable_logins` (the cause
  of the last read of the file)/`has_read_its_file`, HTTP
  client build, `LoadError` (a degraded store's cause and path-free text);
  declares the `crud`/`issued`/`refresh`/
  `renewal_failure`/`seat` submodules (and
  the test-gated `scripted` seam)
- `src/oauth/store/crud.rs` -- token-record CRUD + cloud-project-id cache
  adapter: `peek_account_id`/`peek_session_id`/`peek_cloud_project_id`,
  `peek_access_token` / `peek_credential` (never refresh or write; `Ready`
  only for a token that is not due) and `reload_generation`,
  `set_cloud_project_id`, `clear_cloud_project_id_if_matches`
  (compare-and-clear only when the stored id matches, disk-first under
  `update_under_lock`; missing/differing is a no-write `Ok(false)`),
  `write_record`/`remove_provider`/`credential_keys`/`probe_local`/`list`/`logout`,
  and `probe_all_local` (read-only `probe_local` over every
  `known_provider_ids()` id, in that order; the one probe gatherer `init`,
  `doctor` and the server reload read)
- `src/oauth/store/issued.rs` -- `IssuedToken` (per held token: on trial,
  replaced, rejected, how often its renewal was finally refused, a refusal
  whose requester had left; no token value) and the `TokenCache` that keeps it
  beside the record, with `LastChange` {Others, Own, OthersUnreported}: who
  changed the file last, which tells a reload of this store's own save from any
  other; `cache_file` is
  the one function that writes the cache, and it ends the cooldown and the
  noted failure of a login it changes
- `src/oauth/store/refresh.rs` -- per-seat single-flight refresh:
  `force_refresh(provider, label)` targets one seat (drives `routectl refresh
  --label`) and fails with `ForcedRefreshError` {`error` naming the seat and no
  command, `relogin: Option<DefinitiveCause>`},
  `refresh_if_due(provider, label)` -> `RefreshOutcome` {NotDue,
  Refreshed, Transient, Definitive(`DefinitiveCause` NotLoggedIn / Revoked),
  HeldBack (the process is stopping; says nothing about the login)}
  for the background seat driver. `renew_due` (ahead of expiry) and
  `recover_rejected` (after an upstream's rejection; takes a newer login from
  the file first, `take_newer_login`) both end in `renew`, the one place that
  makes a token call: at most one per login and client request, on a task of
  its own (`call_and_commit`), so it is finished and saved when its requester
  leaves, and entered in `under_way` until then. A final refusal is shared by the requests that held the token, and
  one nobody heard is left for the next caller (`take_refusal`); every other
  failed call starts the cooldown. A failed save starts none: the renewed login
  is held in memory (`hold_unsaved`), and outside `serve` the caller gets the
  error. `commit_refresh`
  drops the rotation only when the seat's disk record holds another grant
  or is gone, via `same_grant`, and keeps the seat's locally kept fields
  via `with_local_fields`. `reload_from_disk` takes the cache write
  guard before the disk read and returns the seat keys whose
  stored record the reload added, removed or changed, via `changed_seats`,
  plus those `adopt` took from the file since the last reload
  (key strings only), and ends every cooldown. `reload_after_file_event` ends
  none when the file holds what this store wrote last, unless the read before
  it had failed; `reload_from_disk_keeping_pauses` ends only those of replaced
  tokens and returns `ChangedLogins` {records, grants}. Also the cooldown
  bookkeeping, and the transient-vs-terminal error classifier
  (`refresh_failure_error`: `Error::Credential` only for a refused grant)
- `src/oauth/store/renewal_failure.rs` -- each login's current failed renewal
  (`RenewalFailure`: since, `RenewalFailureReason`), written by the
  renewal task and by a caller that takes a refusal without a call, and read
  by the status surfaces through
  `OAuthStore::renewal_failures`
- `src/oauth/store/unsaved.rs` -- the renewed logins the file does not hold yet:
  `OAuthStore::keep_running` (set by `serve` alone), `meet` (the one rule for
  who wins where the file meets the cache), the later save, `save_before_exit`
  (the last try of a stop), and `renewed_unsaved`, which tells the reload
  coordinator of such a login. Tests in `unsaved_login_tests.rs`, and in
  `own_save_tests.rs` for which reload ends a cooldown
- `src/oauth/store/under_way.rs` -- the renewals that run now, token call and
  save, and how far a stop has come, as one value. From `begin_stop` on
  (called by `serve` at the signal) only a client request starts a renewal;
  from `give_up_requests` on (at the drain deadline) none starts, and it
  returns those under way in the same step. `renewals_ended` waits for them.
  Tests in `under_way_tests.rs`
- `src/oauth/store/scripted.rs` -- scripted refresh seam, compiled only under
  `cfg(any(test, feature = "test-utils"))`: `ScriptedRefresh`,
  `ScriptedRefreshFlow` (re-exported from `oauth::testing`),
  `OAuthStore::open_with_scripted_refresh_for_tests`,
  `set_cooldown_clock_for_tests`
- `src/oauth/store/seat.rs` -- `SecretStore` impl for `OAuthStore`: resolves
  labeled seats by `seat_key`, `list_seats` enumerates one ref per stored seat
  for a bare `oauth://<provider>` ref (a store INVENTORY primitive -- no
  routing path calls it, since a bare ref resolves to the default seat alone
  at v4), `get` renews a due token;
  both 401 hooks go through `recover_rejected`; `usable_after` lets a request
  go out with the stored token when its renewal failed for a passing reason
  and at least 10 seconds are left;
  preserves an existing `session_id` across token rotation (the codex provider
  flow mints the fresh `session_id` on first OAuth exchange);
  `seat_ref_from_key` inverse of `seat_key`; `probe_credential` tells a missing
  login apart from an unreadable one, and during a stop, when it can start no
  renewal, goes by what is stored and noted; `stored_login` answers from the loaded
  record, expired or not, without a refresh; `resolve_error` adds the
  `routectl login` hint to a missing default seat only (a labeled seat gets no command)
- `src/oauth/providers/mod.rs` -- `OAuthFlow` trait + `lookup` registry +
  `known_provider_ids` (anthropic, codex, xai, antigravity) and
  `is_known_provider` (what `lookup` accepts); `AuthParams`,
  `token_parse_error`, and `token_status_error`/`safe_token_error_code`
  (body-free token-endpoint error mapping); also the token-endpoint mechanics
  every provider flow shares (`pub(super)`): `TokenEndpoint` with
  `check_token_url` (https, no userinfo, exact host, no non-default port),
  `send_token_request` (checks the built request's URL, which must equal the
  parsed endpoint URL, before executing),
  `read_capped_body` (`MAX_TOKEN_BODY_BYTES`, 64 KiB, enforced while
  streaming; UTF-8 only),
  `decode_token_response`, `error_kind_label`, and `decode_jwt_payload`
  (unverified payload decode, hints only)
- `src/oauth/providers/anthropic.rs` -- claude.ai OAuth flow:
  `claude.com/cai/oauth/authorize` + `platform.claude.com/v1/oauth/token`,
  `anthropic-beta: oauth-2025-04-20`, manual-paste redirect support
- `src/oauth/providers/codex.rs` -- OpenAI ChatGPT/Codex OAuth 2.0 PKCE flow
  (public client, JWT-derived expiry, lazy refresh-token rotation)
- `src/oauth/providers/antigravity.rs` -- Google/Gemini OAuth 2.0 PKCE flow
  backing `routectl login antigravity`; mints the `oauth://antigravity`
  credential used by the Gemini cloud-code egress; `invalid_grant` on refresh
  status-gates to `RefreshExpired`
- `src/oauth/providers/test_loopback.rs` -- test-only `oauth://test-loopback`
  flow, compiled under `cfg(any(test, feature = "test-utils"))` and resolved
  by `lookup` but absent from `known_provider_ids`; lets dependent crates'
  tests dispatch a seeded managed token to a loopback mock; both token legs
  return an error with no network call
- `src/oauth/token_scope.rs` -- task-local record of one client request: per
  login the token it was given and whether its one token call is spent, when
  the request began, and whether it is an availability probe
- `src/oauth/project_cache.rs` -- `OAuthStoreProjectCache`: a
  `CloudProjectCache` (trait in routectl-core) backed by the OAuth store;
  `get` delegates to `SecretStore::peek_cloud_project_id`, `put` to
  `set_cloud_project_id`, `clear_if_matches` to
  `SecretStore::clear_cloud_project_id_if_matches`, persisting the resolved
  Cloud Code project id into the credential record

### Tests

- `tests/secret_resolution.rs` -- `SecretRef::parse` happy/error paths plus
  `MemoryStore` env/file resolution, `validate` agreement with `get` (no value,
  no log), and FIFO / symlink `file://` refs handled without blocking
- `tests/codex_refresh_tracing.rs` -- refresh-flow tracing coverage for the
  codex (chatgpt-oauth) provider; drives the public refresh path against a
  test-owned loopback sinkhole (the pinned token host resolved to it, so no
  request reaches the real token endpoint) for the pre-POST event, and the
  response decoder through the success and 401-`refresh_token_expired`
  paths, asserting the contractual structured fields (status,
  `new_refresh_token_present`, sha8) emit without leaking token values
- `tests/xai_refresh_tracing.rs` -- the same tracing coverage for the xAI
  OAuth refresh flow, with the same loopback sinkhole for its token host
- `tests/network_fence.rs` -- holds that a renewal in an integration-test build
  asks for no provider host, against a recording loopback proxy

## routectl-usage

Usage-accounting crate: a bounded-channel producer (`UsageHandle`) feeding a
  single background writer thread that persists one row per routed request to
  a local SQLite DB. The hot path never blocks/awaits/panics; overflow,
  closed-channel and disabled-gate drops are counted, not surfaced.

- `src/lib.rs` -- crate root and public facade: the producer handle, record
  types, writer (`UsageWriter`/`ShutdownOutcome`/`QueueAtDeadline`), DB opens and migrations,
  the read-side query surface and cost estimation; see its `pub use` list
- `src/record.rs` -- `UsageRecord` (one field per WRITTEN capture column, the
  v18 request-observation fields, the v19 per-reason skip counts, the v20
  walk counts and the v21 `cache_write_tokens` / `cache_write_lifetimes`
  write total and per-lifetime split included; new captures leave the legacy
  `cache_write_5m` / `cache_write_1h` unset)
  and the closed `Outcome`,
  `Operation` and `Harness` enums with their `as_str`/`FromStr` wire tokens
- `src/capability_event.rs` -- the unified `capability_events` ledger write
  shape: `CapabilityEvent` (plain-type fields keeping the crate a leaf --
  `ts`, NORMALIZED `lane_key` / `capability`, open-set `verdict` / `phase` /
  `source` / `tier` tokens, nullable `evidence_class` / `upstream_token`,
  `catalog_version` / `overlay_revision` boundary stamps, `evidence_class`
  carried verbatim -- the rebuild fails closed on a `verified` / `suspect` row
  without a recognized class, so a restatement that dropped it would be skipped
  at the next boot), the
  `CapabilityEvent::tombstone(ts, catalog_version, overlay_revision)`
  boundary-marker constructor (tombstone verdict, empty lane / capability, no
  phase/source/tier/evidence), and `insert_capability_event` (append-only
  bound-parameter `INSERT`, all 13 columns bound -- including the nullable
  `provider_kind` / `vocab_version` -- no dedup) plus
  `insert_capability_events_atomic(conn, &[CapabilityEvent])` (the whole slice
  in ONE `unchecked_transaction`, appended in slice order so the caller
  controls rowid ordering -- either every row commits or none does, because a
  boundary tombstone whose survivor restatements were dropped evicts the very
  verdicts the batch was preserving); the crate-internal
  `TOMBSTONE_VERDICT` literal (`pub` in a private module, not re-exported;
  also used by `migrate.rs` and the writer) mirrors the read side's own copy
  in `query/capability.rs` (agreement pinned by the round-trip test)
- `src/capability_ack.rs` -- the ACKNOWLEDGED SINGLE capability-event write: one
  ordinary event whose outcome the caller awaits. `CapabilityEventWrite`
  (`Committed` / `SupersededByBoundary` / `SupersededByPurge` /
  `SupersededByAddressChange` / `WriteFailed`,
  with `is_durable()` the ONE predicate every consumer asks and `as_str()` the
  closed log token; no timed-out variant, for the same reason `BatchCommit` has
  none), `AcknowledgedCapabilityEvent` (the row + its `EventStamp` + the one-shot
  ack sender), `CapabilityEventReceipt::await_outcome`, and
  `UsageHandle::admit_acknowledged_capability_event(event, generation,
  incarnation) -> Result<CapabilityEventReceipt, CapabilityEventWrite>`
  (non-blocking admission, so a saturated channel is reported rather than
  awaited). ONE consumer: a learned envelope-field verdict may rewrite client
  requests before any rejection only once its event write is DURABLE, because
  every way that verdict can be retracted (a disproving canary's clear, an
  operator purge, a later confirmation) is itself a capability-event write -- so
  the router advances pre-flight eligibility on the acknowledgment and nowhere
  else. NOT the boundary batch beside it: this establishes nothing, so it passes
  the SAME boundary-generation check and per-key purge floor a best-effort event
  passes, through the writer's one shared `persist_capability_event` body rather
  than a copy of it. A committed single `cleared` event raises its key's purge
  floor exactly as a batch clear does, before the acknowledgement is sent, so a
  delayed negative at the cleared incarnation is refused; a repeated clear AT
  the floor is admitted (durable), an older one is not. A refused admission is CLASSIFIED by the channel's
  own reason through `UsageHandle::note_capability_refusal` -- the ONE shared
  classifier every capability-write class uses -- so a full channel lands on
  `capability_events_dropped_full` and a closed one on
  `capability_writer_unavailable`. Both resolve to one OUTCOME here (a caller's
  action is identical: the row is not durable) while the counters keep the
  distinction capability-persistence health reads and an operator needs
- `src/capability_address.rs` -- which address each provider entry's capability
  rows were learned at: the per-entry `meta` record (digest and cutoff row id,
  `read_address_records`, `AddressRecord::admits`), the `AddressBook` of changes
  not stored yet, shared by handle and writer, and
  `UsageHandle::{confirm_addresses, begin_addresses}`
- `src/capability_batch.rs` -- the ACKNOWLEDGED atomic capability-event batch,
  the crate's batch non-best-effort write. `BatchCommit`
  (`Committed{rows}` / `Unavailable` / `ChannelFull` /
  `WriteFailed` / `Superseded`, every row learned before its provider entry got
  another address -- every non-commit is a NAMED outcome so a caller can hold
  its old state rather than proceed on an unpersisted boundary),
  `CapabilityBatch` (rows + the one-shot ack sender, carried as a single
  `WriterMessage` so the batch keeps its place in the writer's append order),
  `UsageHandle::admit_capability_batch(events, generation) ->
  Result<BatchReceipt, BatchCommit>` (non-blocking admission, so the caller can
  submit while holding the registry guard) plus `BatchReceipt::await_outcome`
  (async, no timeout), and the synchronous
  `commit_capability_events_blocking(events, generation)` for callers off the
  runtime. Admission is bounded (a full
  channel is refused without queueing) and a refusal is now COUNTED through the
  shared `note_capability_refusal` classifier -- previously it incremented nothing,
  which was the hole: this is the path a purge, a canary's durable clear, and the
  boot tombstone all take, so a refusal here is exactly what capability-persistence
  health exists to notice and it was invisible to it. An ADMITTED batch is never
  abandoned by timeout: there is no timed-out variant, because answering while
  the queued transaction can still commit would let the boundary move behind a
  caller that kept its old state. Dropping the receipt abandons the wait (the
  shutdown path) without wedging the writer. `handle_over_channel` /
  `handle_with_closed_channel` are `#[doc(hidden)]` test seams for the
  unanswered- and closed-channel cases the real writer cannot produce (an
  unavailable writer has no normal-lifecycle route: `shutdown` leaves the
  channel open while a handle holds a sender clone), and `WriterMessage` is
  re-exported `#[doc(hidden)]` beside them so a caller supplying its own channel
  can name what flows over it. THE durable-commit seam the operator purge route
  uses: a purge reports success only after `Committed`. `CapabilityBatch` also
  carries the `incarnation` a `cleared` row establishes as its key's PURGE FLOOR,
  which the writer records in a NON-EVICTING per-key map (an LRU was a
  correctness hole: an evicted floor re-admits a delayed pre-clear event and
  re-appends the negative the clear removed; the map holds one entry per
  distinct key any committed `cleared` row named in one process lifetime, live
  drain clears included, with no fixed cap)
- `src/cost.rs` -- pure leaf-safe cost estimation:
  `estimate_cost(&UsageRecord, &Rates)` and the aggregate-token entry point
  `estimate_cost_tokens(input, output, reasoning, cache_read, &cache_writes,
  &Rates) -> Option<CostBreakdown>` with `cache_writes` the tokens per
  lifetime seconds, each priced at its own `Rates.cache_write_per_mtok` entry
  (the record path converts its `Option<u64>` fields to `i64`, merges its
  lifetime split with the legacy 5m/1h fields as 300 s / 3600 s, and
  delegates; per-dimension `tokens *
  rate / 1e6`, `None` when the rate table is fully unpriced, `Some(0.0)` when
  priced with no tokens; reasoning priced only when `Rates.reasoning_per_mtok`
  is set -- the caller sets it to the output rate for a disjoint-reasoning
  provider (Gemini's `thoughtsTokenCount`) and leaves it unset for providers
  that fold reasoning into output, so reasoning is never double-counted);
  `Rates` is a usage-owned mirror of the router `PricingConfig` so the crate
  stays a leaf
- `src/handle.rs` -- `UsageHandle` (cheap `Clone` producer): `try_send` (never
  blocks/awaits/panics -- safe from `Drop`), `try_send_capability_event` (the
  same best-effort discipline for a unified-ledger
  `CapabilityEvent`), shared lock-free
  `UsageCounters` (enqueued / dropped_full / dropped_closed / persisted /
  write_errors / prune_errors plus the capability-event trio capability_events_enqueued /
  capability_events_dropped_full / capability_events_persisted, and the five
  `account_readings_*` history counters, and the in-hand flag: `begin_handling_message`
  returns the crate-internal `HandlingMessage` guard that clears it on drop, unwind included,
  and the shutdown drain reads it through `is_handling_message`), which also
  carry the mutex-guarded `AddressBook` (see `src/capability_address.rs`); `try_send_account_readings`
  hands one observation's history rows to the writer, best effort; it
  logs nothing itself, returning a refused one as `RefusedAccountReadings`, which
  the caller logs through `warn`
- `src/ledger_gap.rs` -- `GapTracker`: the writer thread's record of lost
  request rows not yet in `ledger_gaps`: queue-full drops (`QUEUE_FULL_CAUSE`)
  and failed inserts (`WRITE_ERROR_CAUSE`, one row per distinct request start);
  `record_lost_write`, `persist_new_losses`
- `src/query/mod.rs` -- read-query facade: owns the shared row/error types
  `QueryError` (`Sqlite` + `Interrupted`, the latter distinguishing a fired
  query deadline from a real DB fault, + `InvalidBucket` for a time-bucket grid
  that violates its width/count invariants, + `UnmatchedLifetimes` for cache
  writes read under a key the aggregate did not return) and its hand-written
  `From<rusqlite::Error>`, which is what makes `Interrupted` (a fired deadline
  OR a set cancel flag) reachable from EVERY query function without any of
  them taking a deadline parameter;
  `GroupKey` at the fine `(model, provider, upstream, alias, provider_kind,
  seat, source)` grain (`provider_kind` is a COST dimension, not a display one: it
  carries the kind PERSISTED with the row so each era of a re-kinded provider
  prices by what it was, and a surface reporting at the kind-agnostic grain
  coalesces the partitions back together after pricing; `seat` is the
  persisted credential identity, never derived from `provider`; `source` is the
  row's `CredentialSource`, `None` on the reads that do not decide it), `AggRow` and
  re-exports the whole read-side surface from its submodules so every symbol
  stays at `routectl_usage::` unchanged. Also the `inference_rows!` predicate
  every inference-population reader splices in to exclude token-count rows,
  `below_watermark!` (the `+rowid <= ?5` term every grouped-read statement
  carries, kept out of index selection by the unary `+`), `read_filters!`
  (the one row predicate every grouped-read statement shares: window `?1`/`?2`,
  inference rows, alias `?3`, provider `?4`, model `?6` against
  `COALESCE(model, requested_model)`, watermark `?5`; a bucketed statement
  binds width `?7` and anchor `?8` after them; a weld test pins every statement
  to it), `ttft_eligible!` (the TTFT row population the mean, max and
  percentiles share), and
  `cache_write_total_expr!`, the one both-era write-total expression (the v21
  total, else legacy 5m + 1h) behind `AggRow::cache_write_tokens` /
  `cache_write_present`
- `src/query/deadline.rs` -- the connection-level read limit shared by the
  ledger readers: `ReadLimit` (an absolute deadline plus a `CancelFlag`; a bare
  `Instant` converts into one with a never-set flag), `CancelFlag` (one-way,
  clones share it; a crate-internal `child` is set whenever its parent is, so a
  read stops its own slices without setting its caller's flag), and
  `DeadlineGuard::install(&mut UsageDb, impl Into<ReadLimit>)`, a progress
  handler that interrupts the running statement once either fires and is
  detached on drop
- `src/query/aggregate.rs` -- aggregate + breakdown queries over the requests
  table; exports `aggregate`, `errors_by_class` (flat per-group failure-class
  breakdown, same window predicate + group key as `aggregate`, sums to
  `AggRow::errors`), `latest_quota_by_seat` (newest quota-bearing row
  PER `seat`, eligibility `quota_status OR quota_utilization` non-NULL, NULL-seat
  rows kept as their own bucket; one seek per seat over the v22 partial
  `(seat, ts_start)` index via a recursive seat walk, the predicate shared with
  the index DDL through `quota_rows!`), `QuotaSnapshot` (carries `seat` +
  `provider_kind`, the discriminator for the vendor-shared `quota_*` columns),
  `earliest_ts_start` (`MIN(ts_start)` at or after a caller-supplied lower bound,
  `None` when no row qualifies, so a caller can anchor an unbounded window off
  the oldest IN-WINDOW row instead of the epoch). Also
  holds `QUERY_AGG_SQL` / `SERIES_AGG_SQL` + `FineRow` (crate-internal): the
  grouped-query statement and its bucketed twin, both assembled from the same
  `query_agg_select!` / `query_agg_from_where!` / `agg_group_by!` `concat!`
  macros over this module's base column list, so no statement can drift past the
  shared row mappers -- the series statement is the SAME select plus one trailing
  `(ts_start - ?8) / ?7 AS bucket` column (`?7` width, `?8` anchor) and
  `, bucket` on the GROUP BY. `Grain` (`Base`, or `Client`, which adds the
  client as the last column) picks the statement pair (`aggregate_statements`,
  `error_class_statements`). The crate-internal `ReadWindow` (window,
  alias / provider / model filters, grain, rowid watermark, bucket anchor; `params` /
  `bucketed_params`) is the one bind set `read_fine_rows`,
  `read_error_classes`, the lifetime read and the timings read share, each checking the
  `ReadLimit` per row; `error_rows!` is the one error predicate behind
  `AggRow::errors` and the class reads; it is `error_index_rows!`, the predicate
  of the v22 error-rows index, without the requests never sent
  (`never_sent_outcome!`, which `not_sent_total` counts); `sent_latency!` is
  the one latency expression, NULL for those requests, behind every latency
  figure
- `src/query/credential_source.rs` -- `CredentialSource` (`managed_login`,
  `configured_credential`, `client_provided`, `unknown`) and
  `credential_source_expr!`, the one SQL expression that decides it per row
  from recorded evidence (attempts, provider, seat, the forwarded marker in
  `extra`, `operation`), never from current config; NULL for a row with no
  attempt or provider and no priceable usage. `fine_key!` (`query/mod.rs`)
  puts it in the key of the grouped aggregate, lifetime and error-class
  statements, and a constant NULL in the two `/status/usage` statements
- `src/query/grouped.rs` -- the grouped, priced, limit-bounded aggregate:
  exports `query(db, &QuerySpec, price, limit)` (`limit` a `ReadLimit` or a
  bare deadline `Instant`) plus `QuerySpec`,
  `GroupDim`, `RowCost`, `QueryResult`, `QueryGroup`, `QueryMetrics` /
  `QueryTotals`, `SourceUsage`, `MissingPrice`, `CostStatus`, `EquivalentStatus`, and the time-series types `BucketSpec` /
  `QuerySeries` / `SeriesBucket`. `GroupDim` is THE one grouping list every
  usage reader offers (`model`, `alias`, `provider`, `seat`, `client`; `ALL`, `as_str`,
  `parse`, `grain`, NULL reading as `(unattributed)`, a NULL client as `other`), shared by `routectl
  usage --by` and `/status/query`. `QuerySpec::group_label` is the one rule
  every reader labels a fine row by: under `seat` a persisted seat wins, a
  seatless row is labelled by its `CredentialSource` (`#<provider>` for a
  configured credential, `CLIENT_PROVIDED` for the client's own), else
  `(unattributed)`. The read (`slices.rs`) returns raw fine
  rows at the `(model, provider, upstream, alias, provider_kind, seat, source)` grain
  (plus the client under `client`)
  with alias/provider/model filters as BIND params (`model_filter` matches the
  served model, or the requested one on a never-dispatched row); the fold prices each fine row
  through the caller's closure BEFORE upstream is dropped (on the calling
  thread, after the slices merge), rolls to the coarse `GroupDim` (sums
  additive, MAX-across-MAX, ratios kept as numerator/denominator pairs),
  derives the display metrics as `Option` (absent, never 0, when no row was
  eligible), and folds totals from the same accumulators (under `client`, totals
  and buckets are priced from the rows merged back across clients). `QueryMetrics`
  carries per-set `errors_by_class` (summing to `errors`), the
  `cache_read_present` / `server_tool_present` / `cache_write_present`
  presence counts, `client_disconnect_pre_dispatch`, `ttft_avg_ms` /
  `ttft_max_ms` / `latency_avg_ms` / `latency_max_ms` (a request-weighted
  mean and an observed maximum; latency over the requests sent to a provider,
  absent when there are none), the exact nearest-rank `ttft_p50_ms` /
  `ttft_p90_ms` / `ttft_p99_ms` / `latency_p50_ms` / `latency_p90_ms` /
  `latency_p99_ms` (from `timings.rs`, same populations as the means),
  `throughput_tok_s` as summed
  generation output over summed generation time, `ctx_avg` / `ctx_peak` over
  fresh input plus cache read plus cache write, a token-weighted
  `cache_hit_pct` over the requests that reported a cache read,
  `missing_price_dimensions` (sorted, deduplicated labels
  the pricer reported), `missing_prices` (the distinct `MissingPrice`
  {fine model, dimension, `config_key`} pairs behind them; this crate leaves
  `config_key` `None` for the caller to fill), and
  `cache_write_unknown_tokens` (summed cache writes with no reported
  lifetime). Under the alias grouping each `QueryGroup` also carries
  `requests_by_model` (sent requests per fine model; `serde(skip)`, not on
  the wire). `QuerySpec::bucket` switches on the bucketed
  statement: each bucket is priced over its own rows and the groups over the
  same rows merged across buckets first, so groups are the whole window's
  with or without a series and the additive counts reconcile by construction
  while costs need not; the caller-resolved grid is
  re-checked here (`width_ms > 0`,
  `count` in `1..=1000`, and the last bucket start computed in `i128` so it
  cannot overflow the dense fill) as this crate's trust boundary, and a row whose
  bucket index falls outside the grid is refused before it reaches either
  accumulator -- all as `QueryError::InvalidBucket` rather than asserted; absent
  buckets densify
  through the same `finish` an empty group takes, while a window matching no row
  at all yields an EMPTY series rather than a thousand synthetic zeros. Cost
  enters only via the closure, so the crate stays a leaf; the limit is
  installed through the shared `DeadlineGuard` (`query/deadline.rs`) under a
  child cancel flag, is checked per row in the Rust loops, surfaces
  as `QueryError::Interrupted` and is detached on every exit path, unwinding
  included; a cost sum that an extreme configured
  rate overflowed to non-finite is a VALUE outcome (`cost_usd: None` +
  `unpriced`), never an assert, because the fold is network-reachable and the
  release profile aborts on panic. `RowCost` is `Subscription(Option<f64>,
  Vec<String>)` / `Priced(f64)` / `PricedPart(f64, Vec<String>)` /
  `Unpriced(Vec<String>)` / `Estimated(Option<f64>, Vec<String>)` / `NoUsage`,
  the label lists naming used dimensions with no rate. `Subscription` is a
  managed login, the next three a configured credential, `Estimated` the
  client's own or an unknown credential (in neither cost field, counted as
  unpriced) and `NoUsage` a row with no source. `PricedPart` (the covered
  dimensions' estimate) adds to the priced
  subtotal and also counts as unpriced, so its set reads `CostStatus::Partial`.
  The subscription arm's API-equivalent value (the whole row's, or a covered
  subtotal when labels are present) is folded into a SEPARATE
  `equivalent_usd` / `any_equivalent` accumulator pair and surfaced as
  `QueryMetrics::equivalent_cost_usd`, never in `priced_usd`: `cost_usd` is the
  estimate at API prices for configured-credential requests alone, and each
  channel degrades to absent on non-finiteness without touching the other.
  `QueryMetrics::equivalent_status` (`EquivalentStatus`: `none` with no
  subscription row, `complete`, or `partial` when any subscription row named a
  dimension with no rate) says whether that value is whole, so no reader infers
  completeness from presence. `QueryMetrics::credential_sources` keeps, per
  `CredentialSource` of the row's key, its requests and its estimated dollars,
  so its amounts sum to every priced dollar once.
  `QueryResult`/`QueryGroup`/`QueryMetrics`/`CostStatus`/`EquivalentStatus`/`QuerySeries`/`SeriesBucket`
  derive `Serialize`: the metric field names ARE the `/status/query` wire
  vocabulary, absent `Option`s serialize as explicit `null` (never skipped,
  `series` included), and `CostStatus` / `EquivalentStatus` rename to the
  same lowercase tokens `as_str` returns
- `src/query/slices.rs` -- the grouped query's read: takes a `MAX(rowid)`
  watermark bound into every statement, reads a window whose span from its
  earliest row is a week or more in four parallel `ts_start` slices (each on its
  own read-only connection, thread and progress guard; the first slice on the
  caller's connection), cancels and joins every slice on the first failure, and
  merges the raw fine rows and side maps by `(fine group, bucket)` (`FineRow` /
  `AggRow` destructured in full), plus each slice's `timings.rs` samples, for
  `grouped.rs` to price and fold; `MergedRead::across_clients` merges a
  client-grain read back to the base grain
- `src/query/timings.rs` -- exact nearest-rank p50 / p90 / p99 of TTFT and
  sent-request latency per display group, series bucket and window: one
  per-row statement per slice beside the aggregate (same transaction, window, filters and
  watermark), values concatenated across slices, then selected; `grouped.rs`
  stores the figures on each `QueryMetrics`
- `src/query/cache_lifetimes.rs` -- per-lifetime cache-write sums for pricing:
  `aggregate_with_cache_lifetimes` (the source-split aggregate plus each fine row's
  `CacheWriteLifetimes`: tokens per lifetime seconds, unknown remainder, invalid
  split flag) and the crate-internal
  `read_lifetimes` / `attach_all` pair `query`
  merges into its fine rows (bucketed on the series path). The statement
  returns one row per ledger row with a positive write total (no SQL grouping;
  read from the covering index at the base grain) and each
  raw split is parsed and folded per fine group in Rust; `attach_all` merges the
  aggregate's legacy 5m/1h column sums as the 300 s / 3600 s lifetimes and
  answers `QueryError::UnmatchedLifetimes` when an entry matches no row. The
  unpriced `aggregate` never runs it
- `src/query/observation.rs` -- `observation_totals(db, from, to)` ->
  `ObservationTotals`: a window's summed per-request observation counts plus
  its `ledger_gaps` totals (`has_gap()`). Tests: `observation_tests.rs`
- `src/query/reduction.rs` -- lossless-minifier (context-reduction) outcome
  read query; exports `reduction_summary` + `ReductionSummary` (per-decision
  request histogram over the OPEN `reduction_decision` token vocabulary plus
  the four summed raw counters). Restricted to `reduction_decision IS NOT
  NULL` so pre-column history and no-target rows never dilute the histogram; a
  NULL counter inside a decided row contributes 0. `est_tokens_saved()` is a
  read-time derivation (`bytes_saved / 4`), deliberately never a field and
  never persisted, so `reduction_bytes_saved` stays the single source of
  truth. VALIDITY: ratios and cost claims off this summary hold only for
  windows the usage channel dropped nothing in (service-side `dropped_full` /
  `dropped_closed` / `write_errors` flat); a nonzero `strings_rejected`
  signals a minifier defect, not traffic headroom
- `src/query/cache_decision.rs` -- cache-breakpoint decision read query over the
  v16 columns; exports `cache_decision_summary` + `CacheDecisionSummary`
  (per-region decided/emitted pair plus the `prefix_epoch_event` breakdown).
  Each region reports a decided/emitted PAIR rather than a rate: `COUNT(col)`
  skips NULLs, so pre-v16 rows are excluded from the denominator instead of
  counting as declines. The `auto_emitted` token and the three `PREFIX_EPOCH_*`
  values are BOUND parameters, so a renamed token or renumbered constant cannot
  silently desync from the SQL. The `auto_emitted` literal is a
  leaf-preserving MIRROR of `routectl_core::cache_decision`, pinned by the
  `usage --detail` tests in routectl-cli, which write rows with core's const
- `src/query/stream_extra.rs` -- `for_each_stream_extra` + `StreamExtraRow`:
  visits every streaming row of one ingress dialect in a half-open window,
  oldest first, handing back its persisted provider/kind/model/upstream, outcome and raw
  `extra` text without interpreting it (a non-text `extra` is rendered as
  text, never dropped), so a caller that classifies producer diagnostics
  counts malformed rows instead of losing them. Tests: `stream_extra_tests.rs`
- `src/query/calibration.rs` -- token-estimate calibration evidence read for
  the router's boot warm rebuild; exports `read_calibration_samples_since` +
  `CalibrationSampleRow`. Admission mirrors the live write row for row --
  `outcome = 'ok'`, both `calib_*` columns NOT NULL (the pair is admitted or
  refused as a unit), `provider_kind`/`upstream` NOT NULL -- because a rebuild
  that admitted more would let a restart replay rows live traffic never
  recorded. `upstream` is the wire id the request was sent with, the same
  value the live lane write keys on; the served nickname (`model`) is neither
  read nor filtered, so a renamed nickname's history stays on its lane, and a
  forwarded-credential row carries no evidence pair; `session_id` is
  deliberately NOT filtered (the live path
  records a keyless request too). Newest-N cap with a `rowid` tie-break,
  returned oldest-first so a replay lands in arrival order
- `src/query/capability.rs` -- capability-ledger read queries for the  warm-rebuild replayer; exports `read_capability_events_after(conn,
  after_rowid, limit)` (rows with rowid > `after_rowid`, ordered by `rowid`
  ALONE and capped at `limit` -- the inner `rowid DESC` + `LIMIT` takes the
  NEWEST eligible window and the outer `ASC` hands it back oldest-first.
  Append order is authoritative: `ts` is wall-clock, so an NTP correction or
  clock rollback can make a later-appended row carry an earlier stamp, which
  under `ts` ordering would invert a settled negative-then-cleared pair and
  resurrect the cleared negative. The newest window is what describes current
  state, including survivor restatements a boundary batch just appended) and
  `latest_tombstone(conn)` (the
  highest-rowid tombstone's boundary key + stamped revision, or `None`) with
  their row types `CapabilityEventRow` (rowid + all columns as `Option` per
  the nullable-by-DDL schema) and `TombstoneRow`; holds a private
  tombstone-verdict literal mirroring `capability_event.rs`
- `src/writer.rs` -- `UsageWriter`, the single writer thread: opens the DB (`start`)
  or takes an open that already ran (`start_opened`), a no-op drain after a
  failed one, drains the opaque `WriterMessage` channel into
  `requests` / `capability_events` / `account_readings`, stores pending
  provider address changes ahead of each message, records `ledger_gaps`,
  and `shutdown` -> `ShutdownOutcome` (`TimedOut { queue: QueueAtDeadline }` is
  `Empty`, `Abandoned(n)` with n = queued writer messages plus the one in hand, or
  `Unknown`; `queue_at_deadline` computes it and `log_drain_timed_out` logs INFO for
  `Empty`, WARN otherwise); see its module doc
- `src/test_support.rs` -- behind `cfg(any(test, feature = "test-utils"))`, for
  this crate's and the CLI's tests: `drain_writer` stops a writer and fails
  naming the cause (a handle still alive, a writer still working after
  `WRITER_HANG_LIMIT`, a panic, lost records), `drain_writer_with_losses`
  returns the `Losses` for a test that loses records on purpose, and
  `start_writer` / `prepare_ledger` start on a copy of one empty ledger made
  once per process
- `src/account_reading.rs` -- `AccountReadingRow` (one `account_readings`
  history row; `report()` derives `windows` / `no_windows` from whether it
  carries an `AccountReadingWindow`) and the token enums
  `AccountReadingSource`, `AccountReadingReport`, `WindowLengthClass`,
  `WindowStarted`, whose `as_str` values are the table's CHECK tokens; also
  `store_account_readings` / `persist_account_readings` -> `HistoryWrite`:
  the highest reading per account, window, series and 5-minute slot, one
  observation in one transaction
- `src/cache_writes.rs` -- `cache_write_columns(total, lifetimes) ->
  CacheWriteColumns`, the one builder of the v21 `cache_write_tokens` /
  `cache_write_lifetimes` bound values (a split with no total takes its sum;
  canonical JSON keyed by decimal seconds in numeric order; a split above the
  total is stored as reported); the writer binds only its output
- `src/db.rs` -- `UsageDb`, `open`, `open_readonly`, `open_readonly_fastfail`,
  `OpenError`: usage-DB connection open (writer and read-only), and the copy
  made before a schema step: `copy_aside` writes
  `<file>.pre-v<N>-<YYYYMMDDTHHMMSSZ>.bak` with the SQLite backup API (as
  `.partial`, verified, renamed to a name nothing has); `prune_copies` keeps
  `COPIES_KEPT` = 2, the new copy always and otherwise the newest by the name's
  stamp. A symlinked
  ledger is resolved to its target for the copy and the path
  `OpenError::VersionTooNew` names. Also `restore_steps`, the restore text
  both `VersionTooNew` errors carry
- `src/upgrade.rs` -- `open_with`, the writable open behind `open`: when a
  schema step is due on an existing ledger it takes SQLite's exclusive lock
  (waiting up to `UPGRADE_WAIT`), reads the version again, checks the room,
  copies, runs the ladder, prunes, and closes that connection to give the lock
  up. `Attempt` / `Stage` are the points its tests act at
- `src/free_room.rs` -- `free_room(dir)`, the bytes this user can still write
  there (`statvfs`, or `GetDiskFreeSpaceExW` on Windows), `None` when unknown
- `src/schema.rs` -- the ledger DDL (`requests`, `capability_learn_events`,
  `capability_events`, `ledger_gaps`, `meta`) and `SCHEMA_VERSION` (24); each
  version's columns are commented in the DDL itself. The v23
  `CREATE_ACCOUNT_READINGS_TABLE` (reading history, CHECK tokens welded to
  `account_reading.rs`) and `CREATE_ACCOUNT_READINGS_TS_INDEX`. Also the v21
  `CREATE_CACHE_WRITE_TS_START_INDEX` partial index (`WHERE cache_write_tokens
  > 0`), which no statement here reads through, and the three read
  indexes: `CREATE_AGG_COVERING_INDEX` (v24; `ts_start` then everything the
  aggregate, cache-write, timing and source-split error-class statements read
  at the base grain, `extra` only as `forwarded_marker_expr!`), `CREATE_ERROR_ROWS_INDEX` (v22;
  partial over the errors and the requests never sent, for the `/status/usage`
  class read, which leaves the latter out) and
  `CREATE_QUOTA_SEAT_INDEX` (v22; partial `(seat, ts_start)`
  over quota-bearing rows); their column sets and predicates are welded to the
  statements by `schema_index_tests.rs`
- `src/migrate.rs` -- forward-only schema migration / version stamping against
  the `meta` table (one `migrate_vN_to_vM` step per version, the appended-column
  lists `V18`/`V19`/`V20`/`V21_REQUESTS_COLUMNS`, and `V22_INDEXES`, the
  error-rows and quota-seat indexes the column-free v21 -> v22 step creates; the
  create-only v22 -> v23 step adds `account_readings` and its index; the
  v23 -> v24 step replaces the covering index alone); also
  `purge_legacy_capability_observations(conn)`, a
  one-shot data step (no version bump) that deletes NULL-vocabulary
  non-tombstone `capability_events` rows below the latest tombstone's rowid,
  guarded by the `META_LEGACY_CAPABILITY_PURGE` marker (value = deleted count,
  marker and delete in one transaction); called from the writer's open, not
  from `db::open`. `migrate_to_current` steps through `apply_step` and logs one
  INFO summary (`from_version`, `to_version`, `steps`) when any step ran;
  `log_stopped_partway` logs a WARN with `reached_version` when a step fails
  after an earlier one of the same run committed
- `src/speculative_clear.rs` -- `SpeculativeClear`, the one-time clear of the
  eleven `would_trim_*` columns of `requests` (no version bump): `turn(conn)`
  does one bounded piece (`TURN_ROWS` rows read, written only if one holds a
  value, log truncated after) and returns a `Turn`; the `META_SPECULATIVE_CLEAR`
  marker lands after a whole pass that changed nothing while `PRAGMA
  data_version` stood still. Progress is in memory only. The writer thread's
  `drain` loop runs one turn each time it looks at its queue and finds it empty
  and still open. Tests:
  `speculative_clear_tests.rs`, `writer_clear_tests.rs`, on the ledgers and
  digests of `src/speculative_clear_test_support.rs`
- `src/retention.rs` -- `prune` (startup-only, best-effort) dropping
  `requests` rows older than the configured retention window, and
  `prune_capability_events` (same shape for the `capability_events` ledger)
  which age-prunes only rows before the latest tombstone's rowid so the
  tombstone boundary and every row after it survive regardless of age (no
  tombstone -> ordinary age prune), `prune_ledger_gaps` (the `requests`
  window applied to `ledger_gaps`) and `prune_account_readings` (the same
  window over `account_readings.ts_ms`); `PruneOutcome` counters
- `src/production_inventory_tests.rs` -- the DECLARED inventory of this crate's
  production modules, reconciled against a filesystem walk of `src/` so a new
  undeclared module (or a stale declared one) goes RED; a planted-file fixture
  is its positive control

## routectl-cli

- `src/main.rs` -- clap CLI entry point; `resolve_config_path` defaults to
  `config.toml` under `routectl_core::config_dir::config_dir`, failing with
  `ConfigFolderError::NoFolder` when no folder resolves, and `run` calls
  `config_folder::refuse_stranded_config` before dispatch when no `--config` /
  `ROUTECTL_CONFIG` names the file and `reads_config` classifies the
  subcommand as one that reads the config; `main` wraps `run` (which dispatches
  `serve` / `init` / `login` / `logout` / `refresh` / `whoami` / `doctor` /
  `test` / `config` / `provider` / `usage` / `prices` / `rc` / `capability`
  subcommands; the hidden
  `catalog` command takes any arguments and only prints a removal pointer to
  `prices refresh` and `[models.X.pricing]`, exiting 2, before config
  resolution) and on an error routes
  the message through
  `commands::parse_error_redaction::redact_config_load_error` (fail-safe strip
  of config-load path/value leaks; non-config errors pass through unchanged)
  then prints it via `Display` -- preserving the multi-line actionable
  config-load message rather than `Debug`-escaping it -- before exiting 1
- `src/lib.rs` -- test-scaffolding facade (not a stable library API):
  re-exposes `commands`, `config_folder`, `derived_path` and `handlers` (the
  last three `#[doc(hidden)]`), `ingress`, `proxy`
  (`#[doc(hidden)]`), and `server` to the crate's own integration-test
  binaries; `config_classify` is crate-internal (`pub(crate)`, consumed only
  via `crate::config_classify::`)
- `src/alloc_probe.rs` -- TEST-ONLY (`#[cfg(test)]`) thread-local allocation
  counter installed as the lib-test `#[global_allocator]`; `count_allocs`
  lets a test assert a path allocates nothing

### server

- `src/server/mod.rs` -- server module hub: the shared `AppState` every axum
  handler reads (`Router` behind `ArcSwap` for lockless hot-swap, plus the
  sibling usage handle, activation inventory, MITM seam nonce, the
  compiled-pin drift guard, and the daemon-owned `context_anchors`
  `ContextAnchorStore`, kept across hot reload and cold on restart, and the
  `prices` `Arc<PriceBook>` over `<config_dir>/prices.json` that the status
  surface's pricer reads per query, outside the Router, the `problems`
  `ProblemStore`, and the
  `conversation_key_salt` loaded once at startup), the
  `check_bind_safety` loopback guard, the per-concern submodule declarations,
  and the `server::` re-exports callers use. Unit tests are paired
  per-concern: the `#[path]`-included hub sidecar `tests.rs` keeps only the
  bind-safety tests, each submodule owns its own `<name>_tests.rs` sidecar,
  and the shared `#[cfg(test)]` fixture helpers live in `test_support.rs`
- `src/server/serve.rs` -- also carries the two `test-utils`-GATED daemon seams the
  assembled-daemon suite needs: `serve_on_listener_with_injected_router` (a prebuilt
  Router replaces the config-derived build, with every downstream stage -- warms,
  writer, layer stack, listener, reload wiring -- unchanged) plus its per-call
  router-swap observer. Both are absent from every release build, and each would be a
  hole if it shipped: an injected Router could pair a config and a provider that
  disagree, which is the state the attributability rules exist to keep out of a
  deployment, and an observer of the live swap reaches dispatch and raw config from
  outside the handler stack that the status facade exists to prevent. Proven absent
  from the release API and binary symbols. The observer is PER-CALL rather than a
  process-global slot: a test binary runs cases concurrently, so a global one-shot is
  claimed by whichever daemon boots first
- `src/server/serve.rs` -- listener bind + serve loop: `serve` (bind then
  serve) / `serve_on_listener` / `serve_on_listener_with_secrets` boot path,
  `build_axum_router` route wiring (every registered path is classified by
  the `PUBLIC_ROUTES` / `AUTH_GATED_ROUTES` test-only inventory consts, which
  `serve_tests.rs` enforces against a scan of the crate's registered path
  literals plus real 401-vs-200 probes, so an unclassified route fails a test
  instead of shipping unauthenticated; `PUBLIC_ROUTES` is additionally pinned
  to its exact literal set, so widening the unauthenticated surface cannot
  pass without editing that expectation in the same change; a second
  `NON_MITM_INFERENCE_ROUTES` test-only const partitions the same served
  surface against `proxy::split::ANTHROPIC_INFERENCE_PATHS`, so a new
  Anthropic-dialect route that forgets the MITM const fails a test too;
  the `/v1/*` routes take `status_gate::ingress_host_guard` when the resolved
  token set is empty, and `resolve_listener_tokens` logs one INFO line saying so),
  the `[server.auth].tokens` walk startup shares with `config check`
  (`each_listener_token`; `validate_listener_tokens` is the value-free check),
  the graceful
  bounded-drain shutdown
  (`serve_with_bounded_drain` + `drain_deadline_watcher` + `DRAIN_DEADLINE`),
  which waits for open requests and then for login renewals under way, both
  inside the one deadline, at which it gives up the open requests (tests in
  `serve_drain_tests.rs` and `serve_renewal_drain_tests.rs`),
  MITM front-proxy spawn (`start_mitm_proxy`), and the usage-writer lifecycle
  (`start_usage_writer` over the start's one `routectl_usage::open` /
  `drain_usage_writer`; `log_usage_drain_outcome` maps the
  outcome to the stop line: INFO for an empty queue, WARN with `abandoned` for
  abandoned messages, WARN "may be lost" when the count is unknown). Boot resolves the bound
  address and the listener tokens, then applies BOTH security refuses (the
  `[mitm]`-on-non-loopback hard refuse, then the token-less public-bind refuse)
  BEFORE any ledger-reading warm and before the writer starts, so a doomed boot
  never opens, migrates, or writes the usage ledger. Only then, on the owned
  router before the `ArcSwap`, boot runs the
  calibration-lane warm (`calibration_rebuild`), and -- after
  `start_usage_writer`, so the fail-closed boot tombstone has a `UsageHandle` to
  enqueue through -- the learned-capability warm (`capability_rebuild`).
  Router construction is
  delegated to `router_build`. Boot seeds the initial activation inventory and
  spawns the reload pipeline (both owned by the `reload` submodule). A
  forwarded (pure-proxy) egress is an explicit `[providers.X]` entry with
  `credential = "forwarded"` -- no zero-config synthetic-egress injection
- `src/server/calibration_rebuild.rs` -- bridges the leaf usage ledger to the
  router's `CalibrationLedgerReader` seam and runs the boot warm of the
  per-lane token-estimate correction. `warm_calibration_from_ledger` (called
  from `serve` on the owned router before the `ArcSwap`, bootstrap-only --
  never on hot-reload, where `carry_over_calibration_from` preserves the live
  store) takes the outcome of the start's one writable open and skips the warm
  when it failed: the read-only open its query uses rejects any other schema
  version. Read failures return
  EMPTY, never partial -- a factor reduced from a half-read slice is one the
  full evidence never supported -- and the tally is logged in one info line
  (carrying `row_cap`) with a `debug` when the row cap truncated the read
- `src/server/canary_span_tests.rs` -- THE spanning canary proof, declared from
  `capability_boundary.rs` because it extends that module's drain-plus-restart
  seam. Walks the whole path in one test: a durably seeded verdict, ninety-nine
  repaired completions, a hundredth carrying the field UNREPAIRED, its upstream
  success settling the disproof and charging the ninety-nine to the lifetime alarm,
  the production `drain_capability_events` call, the writer's drain, a restart
  replaying the ledger, and request 101 forwarding unchanged. It exists because the
  pieces are each pinned elsewhere and neither pin spans the seam between them:
  `field_canary_settlement_tests` drives real dispatch but stops at the dispatch
  metadata (so a build that produced the clear and never persisted it passes), and
  the boundary tests above drive the real drain with a HAND-BUILT event (so a build
  whose canary never produced one passes). Between them sits a verdict cleared only
  in memory, which a warm rebuild resurrects. The durable SEED is load-bearing and
  was added after measurement: without a real `broken` row in the ledger, skipping
  the drain entirely left the test green. Also carries the contention case (a
  concurrent burst at the boundary sends exactly ONE unrepaired request -- and the
  mechanism at this level is `claim_canary` clearing the sticky due flag, not the
  `canary_claimed` flag, which mutation testing established), the stream/count
  cadence controls, and the feature-absent control. A direct Router integration
  rather than a spawned daemon because pre-flight and probe activation both refuse
  loopback base URLs and every in-process HTTP mock binds loopback -- a
  daemon-plus-wiremock harness would assert over a lane where the feature is
  correctly inert
- `src/server/beta_capability_restart_tests.rs` -- cross-restart proof for the
  two durable beta-flag facts (a learned beta negative, an operator seed lift):
  a real Router behind a recording seat, persisted through the production
  writer and read back by a second Router; declared from `server/mod.rs`
- `src/server/address_change_tests.rs` -- what a provider entry's learned facts
  do when its address changes, by a config reload and by a restart, over the
  real usage writer and ledger; declared from `server/mod.rs`
- `src/server/recheck_restart_tests.rs` -- what a refused or passed capability
  re-check taught, compared between the live process, a config reload and one
  or two restarts on the same ledger; Linux only; declared from `server/mod.rs`
- `src/server/ledger_times_tests.rs` -- what a start restores from ledger rows
  older than the machine's own start, against a machine that was up all along;
  Linux only; declared from `server/mod.rs`
- `src/server/held_clock_tests.rs` -- `HeldClock` / `with_held_clock`: `Instant`
  and `SystemTime` held still and advanced by hand in a child process, for
  deadline tests; Linux only; declared from `server/mod.rs` as `held_clock`
- `src/server/essential_routeaway_daemon_tests.rs` -- assembled-daemon
  acceptance for learned capability refusals across a two-lane Bedrock chain
  (one mock origin per lane, negatives learned from committed rejection
  captures through real dispatch): an operator-essential droppable routes
  away with the tool intact, a self-identifying refusal on every lane
  answers the typed 400 with no dial (complete and stream), inferred
  negatives everywhere still dispatch, a `force_supported` added after every
  lane refused (a graceful restart on the same ledger restores the
  negatives) sends the request to that lane, and count_tokens is never
  refused; declared from `server/mod.rs`
- `src/server/failure_scope_daemon_tests.rs` -- assembled-daemon failure
  scope: real HTTP into the Anthropic ingress, a router built from a config
  file, and anthropic-api egresses dialing two mock origins on a pool ->
  passthrough -> pool chain, each call attributed to its seat by bearer;
  declared from `server/mod.rs`
- `src/server/observation_reconcile_daemon_tests.rs` -- assembled-daemon
  reconciliation of the five per-request observation counts: live counter,
  row column and ledger totals agree; declared from `server/mod.rs`
- `src/server/observation_lifecycle_daemon_tests.rs` -- assembled-daemon
  abnormal-exit rows (`client_disconnect` vs `cancelled`) and a ledger gap
  read back across a restart; declared from `server/mod.rs`
- `src/server/walk_counts_daemon_tests.rs` -- assembled-daemon walk counts on
  the ledger row, over a schema-19 file migrated at boot and read back after a
  restart; declared from `server/mod.rs`
- `src/server/cache_writes_daemon_tests.rs` -- assembled-daemon prompt-cache
  writes on the ledger row (complete and streamed, anthropic-api and
  openai-responses), over a seeded schema-20 file migrated at boot and read
  back after a restart; declared from `server/mod.rs`
- `src/server/reading_history_daemon_tests.rs` -- assembled-daemon reading
  history: the quota headers of an answered request, whole and streamed, leave
  their `account_readings` rows; declared from `server/mod.rs`
- `src/server/managed_login_wire_daemon_tests.rs` -- assembled-daemon wire
  check of requests on a managed Anthropic login (tools renamed, sorted or left
  out, the identity line), findings read from the health panel; declared from
  `server/mod.rs`
- `src/server/responses_store_daemon_tests.rs` -- assembled-daemon `store` and
  `include` members in the body an openai-responses upstream receives, per
  ingress, auth surface and config layer; declared from `server/mod.rs`
- `src/server/malformed_success_reply_daemon_tests.rs` -- a success status with
  an unusable body through the assembled daemon, from every provider format: a
  refused one and a cut one, with and without a next target (calls, breaker,
  client error, ledger row, log), and which of them the problem list holds;
  declared from `server/mod.rs`
- `src/server/attempt_count_daemon_tests.rs` -- the attempt count and outcome on
  the ledger row through the assembled daemon: calls sent, tried, or refused
  before sending, whole, streamed and token counts; declared from
  `server/mod.rs`
- `src/server/capability_boundary.rs` -- `boundary_batch`, the rows that move
  the capability replay boundary (fresh tombstone, seed-clear rows, survivor
  restatements), used by the boot restatement in `capability_rebuild.rs`; plus
  the `#[cfg(test)]` seam `admit_capability_boundary` /
  `AdmittedBoundary::settle` / `BoundaryOutcomeReport` over the registry's
  cut/settle protocol
- `src/server/capability_rebuild.rs` -- serve-side reaction to the shared
  capability-ledger read (the reader, clock map, and boundary classification
  live in `ledger_reader.rs`). `warm_capability_registry_from_ledger` (called
  from `serve` on the owned router before the `ArcSwap`, bootstrap-only --
  never on hot-reload) returns a `WarmReport { outcome: WarmOutcome, summary,
  loaded_rows }` (`WarmOutcome::as_str` is the stable token: `not_run`,
  `replayed`, `restated`, `restate_failed`, `cold`, `no_tombstone`,
  `unreadable` carrying its path-free class) that `serve` hands to
  `StatusState::with_warm_report` for the served doctor, hands the usage writer
  each provider entry's address digest (`confirm_addresses`) before anything
  else is written, and classifies the boundary via
  `ledger_reader::classify_boundary` and either replays the post-boundary
  slice through `Router::rebuild_learned_from_ledger` (matching-revision
  tombstone), restates survivors on a stale-revision tombstone, or fails
  closed. `restate_survivors_past_new_boundary` (revision mismatch) replays
  the slice after the STALE tombstone into a scratch registry under this
  boot's revision (`should_replay` keeps every row whatever revision it
  carries, each survivor carrying its replayed value via
  `ReplayedFieldValues::attach`), commits `capability_boundary::boundary_batch`
  (fresh tombstone + seed clears + restatements) atomically, and only on commit replays
  the same rows into the live registry; on failure (the slice read via
  `try_read_events` OR the batch commit) nothing is committed, an ERROR logs
  the path-free class, and the registry stays empty. `fail_closed_outcome` maps the remaining
  cases to their `WarmOutcome` and logs each at its warranted level (debug for a cold ledger / absent tombstone, WARN
  only for a genuinely unreadable ledger) and
  `commit_fresh_tombstone` commits exactly one fresh tombstone stamped this
  boot's revision through the ACKNOWLEDGED batch path -- not best-effort,
  because a boot that left a stale-revision tombstone in place would have every
  verdict this session learns land before the boundary a later boot reads from,
  and a reload moves no boundary of its own. A failure logs at ERROR; boot never fails on the usage subsystem. `emit_rebuild_log` reports
  the per-verdict tally plus the skip tallies (`skipped_unknown` for an
  unrecognized token, `skipped_revision`, always 0,
  `skipped_vocab` for an unmappable vocabulary version, `skipped_lane`,
  `skipped_owner`, `skipped_namespace`) and `degraded_value` with
  WARN-on-`REBUILD_ROW_LIMIT`-truncate. Boot never
  fails. Tests in the `#[path]`-included `capability_rebuild_tests.rs`
- `src/server/cc_pin_drift.rs` -- `CcPinDriftGuard`: warns once per distinct
  ingress-observed Claude Code version differing from the compiled pin.
  `AppState`-owned
- `src/server/unread_cache_writes.rs` -- `UnreadCacheWrites`: decides when
  repeated unread prompt-cache writes of one provider and model are due a
  warning. `AppState`-owned, so the counts outlive a config reload. Tests:
  `unread_cache_writes_tests.rs` (the counting rule, its time order under
  parallel writes) and `unread_cache_writes_handler_tests.rs` (the real
  request handler across a reload)
- `src/server/problems.rs` -- `ProblemStore`: the problems and known limits seen
  since the start, up to 64 rows, for `/status/problems`. `AppState`-owned, so
  it outlives a config reload. Takes only a `Sighting` (fixed words, numbers,
  masked paths, a `RequestOutline`). Tests: `problems_tests.rs` (which row goes
  and what it shows), `problems_daemon_tests.rs` (what a real request is listed
  as), `problems_refused_tests.rs` (every unreadable reply once, whatever the
  request then ended in), `problems_model_tests.rs` (which model a row names after skipped and
  tried targets), `problems_order_tests.rs` (the outline comes after the client's whole
  answer), `problems_secrets_tests.rs` and
  `problems_reply_secrets_tests.rs` (planted markers), over
  `problems_rig_tests.rs`
- `src/server/ledger_reader.rs` -- shared read-only bridge from the usage
  capability-event ledger to the `routectl-router` replay seam, constructed by
  BOTH the serve warm (`capability_rebuild.rs`) and the offline doctor gather
  (`commands/doctor/gather.rs`), so the two surfaces cannot drift on the clock
  map, row cap, or lane-key contract. Owns the concrete
  `LedgerCapabilityReader` (`CapabilityLedgerReader` impl: per-call read-only
  open, `now`/`now_ms` clock anchors captured once so every mapped row shares
  one basis, `loaded_rows` count), the wall-clock-to-`Instant` `map_instant`,
  `clock_lead` (how far `now` runs ahead of the process's clock where an
  `Instant` cannot reach back to the epoch, so each row keeps its age; undone by
  `settle_replayed_times` in the router's `src/learned_capability.rs`), the
  `REBUILD_ROW_LIMIT` = 5000 read cap, and `epoch_ms_now` (shared with the boot
  boundary writes).
  `classify_boundary(db_path, catalog_version, overlay_revision) ->
  BoundaryOutcome` resolves the tombstone boundary read-only and PURELY -- no
  logging, no writes -- into `Replay | Cold | NoTombstone |
  RevisionMismatch{stale_rowid} | Unreadable(class)` so each caller applies
  its own reaction.
  `try_read_events` is the fallible slice read (`ReadFailure::{OpenFailed,
  QueryFailed}`, path-free `as_str` tokens); the infallible `read_events`
  trait method degrades a failure to no rows for the matching-boundary replay.
  `SliceReader` serves an already-read slice as a replay source, so a caller
  that must tell a failed read from an empty one (the doctor gather, the boot
  survivor restatement) replays only rows it actually read.
  `open_error_class` maps a usage-DB `OpenError` to a fixed path-free class
  token (a new variant is a compile error; see
  the function's own doc comment for the `version_too_old` / `expected` split).
  Lane-key contract: the persisted `lane_key` IS the registry `state_key` and
  the persisted `capability` is already normalized; the persisted
  `provider_kind` (empty for NULL) is carried into the replay row for the
  owner check. A row learned at another address of its provider entry is
  skipped (`AddressRecord::admits`). Tests in the `#[path]`-included `ledger_reader_tests.rs`
- `src/server/router_build.rs` -- Router construction from a parsed config:
  `build_router_from_config` (the shared build path reused by boot and every
  hot-reload -- runs the whole shared `collect_config_validation` suite and
  returns its first error BEFORE any construction, then runs the
  build-path-only `[mitm]` validator, installs the resolved models with the
  build's pool reports and load failures, and refuses a chain entry whose
  model failed to build, an entry that is also an alias key meaning that
  alias) and
  `log_advisory_warnings` (one WARN per advisory config finding, named by
  category; called at serve startup and per accepted config reload, never from
  the build, which also runs on seat-set changes). Split out of `serve`
  so the `reload` coordinator depends on this builder directly, keeping the
  serve <-> reload edge one-way; re-exported at a `server::` path from `mod.rs`.
  `build_router_from_config_with_cookie_path_for_tests` (`cfg(test)`) is the
  same build with a given cookie-jar path and persist choice
- `src/server/reload.rs` -- config/credential/seat reload + activation
  coordinator, owning the `spawn_blocking` hot-reload boundary.
  `spawn_reload_pipeline` wires the file-watch task + SIGHUP trigger
  (`register_sighup` installs the handler before serving; the generic
  `fan_out_reload_triggers` loop forwards each delivery, cfg(unix)) +
  `run_reload_coordinator`, which drains
  a `ReloadRequest` channel and fans each config request through
  `apply_config_reload` (on `Ok(Some(..))` advance the config,
  stamp the load, recompute activation; on `Err(ReloadFailure)` record the
  class via `DaemonMeta::record_reload_failure`; `Ok(None)`, no config path
  registered, records nothing) into `handle_config_reload` (re-read
  config.toml via `read_parse_validate_config` off a
  `spawn_blocking` worker, rebuild the live `Router` behind `ArcSwap`, carry
  over per-nickname runtime state, flip the usage capture gate, log the new
  config's advisory warnings (`log_advisory_warnings`), and emit the restart-required diff via
  `config_classify::collect_restart_required_changes` --
  bind/listener-auth/body-limit, `usage.db_path`, and
  `[mitm]` all restart-required since their listeners/state are startup-only;
  the success line stamps a before/after pair when the `[reduction] enabled`
  kill switch FLIPPED, single-sourcing the
  message text through a local macro so both arms are byte-identical)
  or `handle_credentials_reload` -> `reload_stored_logins` ->
  `apply_stored_logins` -> `rebuild_router_for_seat_change` (seat-set-gated
  rebuild off the unchanged config). `ReadCause` says why: `WatchStart` (the
  coordinator reads the file once when its watch starts, for a change made
  during the start), `FileEvent`, `Signal` (SIGHUP) and `UnsavedRenewal` (a
  login renewed but not saved; the file is not read). It decides which refresh
  cooldowns end and which pool logins a rebuild takes over unread
  (`known_pool_members`);
  a credentials reload lifts only the OAuth seat parks whose stored record
  `reload_from_disk` reports changed (`lift_oauth_credential_parks`, so a
  routine self-refresh lifts nothing), and an accepted config reload lifts
  only the parks of `[providers]` entries it changed
  (`lift_entry_credential_parks`); every lift, the carried-slot retune and the
  placeholder marks (`Router::commit_carried_state`) reach the live router
  only at the commit point, so a reload that fails leaves the
  live credential state untouched; a config reload also runs
  `Router::begin_moved_addresses` there and hands the answer to the usage
  writer before publication; `log_lifted_parks` logs the lifted parks and cleared
  unusable marks from the `AccountReset`s; a changed record for a placeholder
  seat's account (`is_placeholder_account`), or a reload that may end a
  model's load failure (`load_failure_may_end_with`), forces the seat-set
  rebuild, since a lift alone cannot readmit what was never built. So does,
  once, a placeholder whose stored token has become usable
  (`ready_placeholders`); the changed logins are then lifted before that
  rebuild, which may fail. Bounded
  interval drivers ride the same pipeline and the same `shutdown_rx`, each reading the live router
  PER TICK so a publication switches them onto the replacement cleanly:
  `run_router_metrics_snapshot_driver` (in `metrics_driver.rs`),
  `run_probe_driver` (in `probe_driver.rs`) and, when a credential store exists,
  `run_seat_driver` (in `seat_driver.rs`) plus the usage poll
  (`spawn_usage_poll_driver`, in `usage_poll/mod.rs`); a credentials reload
  and its park lift both call `forget_account_readings` for every changed
  seat. All three
  publication sites go through `router_publish::publish_router`, never a direct
  store. `apply_activation` (+ `gather_probes` /
  `emit_activation_delta`, `ActivationTrigger`) recomputes the auto-activation
  inventory at startup and after each reload; `await_reload_tasks` bounds
  graceful-shutdown joins. Unit tests live in the `#[path]`-included sibling
  sidecars `activation_tests.rs` (activation-recompute + audit-event tests,
  run on the current-thread runtime for the capture subscriber),
  `reload_retune_tests.rs`, `reload_commit_point_tests.rs`,
  `reload_placeholder_lapse_tests.rs` (a reload that builds a target on an
  account the live router held as a placeholder readmits it at commit),
  `reload_rejected_login_tests.rs` (a stored login the upstream rejects, with
  and without a refresh token, across a credentials reload),
  `reload_model_access_tests.rs` (a learned model restriction across
  credentials and config reloads and a restart),
  `reload_login_state_tests.rs` (the `/status/accounts` credential state of an
  account whose models did or did not load),
  `reload_load_failure_tests.rs` (the recorded cause of a model that did not
  load, its client error, and which credentials reloads rebuild) with its
  child `reload_load_failure_status_tests.rs` (the needs-attention items over
  the same builds) and
  `reload_unstored_login_tests.rs` (the account of a login that is missing or
  cannot be read), `offline_start_daemon_tests.rs` with its
  `offline_start_*_tests.rs` children (a daemon started offline: a file changed
  during the start, an own save beside another login, an unsaved renewal),
  `reload_login_token_calls_tests.rs` with its siblings (token calls per login) and
  `reload_tests.rs` (reload-pipeline +
  coordinator tests, incl. the structural
  guards that BOTH carry-over blocks carry the per-seat quota readings and the
  per-session prefix-epoch baselines -- a one-site-only carry silently empties
  that store on the missed path, and an empty store reads exactly as health)
- `src/server/probe_driver.rs` -- `run_probe_driver` and
  `PROBE_DRIVER_INTERVAL`: the daemon task that ticks the router's probe pass.
- `src/server/seat_driver.rs` -- the background seat driver: `run_seat_driver`
  sweeps every `SEAT_DRIVER_INTERVAL` over the configured managed Anthropic and
  Codex seats (`managed_seats`, one per account via
  `AccountIdentities::from_config`) through one `SeatJob` (`KIND` names it in
  log lines; `RefreshJob` here, `UsagePollJob` in `usage_poll/`: due, run,
  apply; `is_switched_off`, checked before each seat's credential generation
  is acquired, lets a job turned off mid-sweep leave waiting seats untouched), acquiring each seat's credential generation before `run` and
  applying under it; keeps the memory-only `SeatDriverHealth` that
  `DaemonMeta` holds. A failed refresh is recorded by the login store itself
  (`OAuthStore::renewal_failures`), not here. Spawned by
  `spawn_reload_pipeline` when a credential store exists; tests in
  `seat_driver_tests.rs`, and `seat_driver_late_outcome_tests.rs` for a renewal
  that outlives its login
- `src/server/usage_poll/mod.rs` -- the background usage poll: `UsagePollJob`
  (a `SeatJob` that peeks each due seat's token, fetches its usage endpoint and
  lands an accepted body through `Router::observe_polled_usage`; switched off by `[usage] poll = false`, read from the live
  router before each sweep, each seat and each landing, and sending each
  seat's configured `user_agent`), `UsagePollState` / `PollStateSnapshot` (the
  schedule and its read-only view for `/status/accounts`, where a switched-off
  seat reads `off`) and `spawn_usage_poll_driver`
- `src/server/usage_poll/client.rs` -- the usage poll's HTTP client: the two
  compile-time vendor usage URLs, a no-redirect https-only client with 5 s
  connect / 10 s total timeouts, the body cut at `MAX_USAGE_BODY_BYTES`, the
  lane's first-party identity headers (`usage_user_agent` -> `UsageUserAgent`:
  the seat's configured `user_agent` when it is a valid header value, else
  none so the vendor's compiled Claude or Codex default is sent), and the
  closed `FetchResult`; its
  `network_fence` probes that a test build resolves no host (the fence itself is
  in `routectl-auth`, `src/oauth/network_fence.rs`); tests in `client_tests.rs`
- `src/server/reading_history.rs` -- the reading history's one recorder and
  one conversion, for response-header and poll readings alike: implements the
  router's `ReadingRecorder` over `UsageHandle` with a non-blocking send, skips
  a reading the last one sent covers, and `rows` maps an accepted reading to
  `account_readings` rows; installed at boot by `install_reading_recorder`;
  tests in `reading_history_tests.rs`
- `src/server/usage_poll/schedule.rs` -- the usage poll's pure schedule:
  per-seat due time (5 min after the last reading or attempt plus 0-60 s
  jitter, random first due within 5 min), error backoff 5/10/15 min, at most
  one seat per vendor per sweep, the capped per-vendor 429 pause, and the
  closed `PollOutcome` with its `SeatVerdict` mapping; tests in
  `schedule_tests.rs`
- `src/server/capability_health.rs` -- bridges the router's
  capability-persistence gate to the usage writer whose health answers it,
  installed at boot after the writer exists and before publication.
  `UsageCapabilityHealth` holds the writer's OWN shared counters plus the baseline it observed at install
  time, and reports durable only while BOTH `write_errors` and
  `capability_events_dropped_full` are unmoved -- neither subsumes the other (a
  write error is a store fault, a dropped event is back-pressure, and for the
  router's question both mean the row is not on disk). An EDGE against the
  install-time baseline rather than a level, because the counters are monotonic:
  a single failure therefore suspends learned pre-flight for the rest of the
  process rather than flapping with load. THAT STICKINESS IS A REAL COST, stated
  rather than glossed -- a daemon that dropped one event serves the rest of its
  life with reactive forward-and-repair only, which is a bounded loss against the
  unbounded one (a verdict rewriting traffic no boot can explain), and the
  recovery is a restart. `install_capability_health(router, usage)` is consuming
  and called once from `serve.rs`; a reload needs none, since
  `carry_over_learned_from` attaches the outgoing installation
- `src/server/probe_clear_ack.rs` -- `UsageProbeClearAck`, the daemon's
  implementation of the router's `ProbeClearAcknowledgement`: `admit_clear`
  hands a re-check probe's `cleared` row to the writer synchronously through
  `UsageHandle::admit_acknowledged_capability_event` (the router calls it under
  its registry guard) and the returned future answers durable ONLY
  for `CapabilityEventWrite::is_durable()` -- a refused admission, a failed
  write, or a boundary- or purge-superseded row all keep the negative acting and
  the job retryable. The row is built by `usage_capture::probe_cleared_capability_row`
  over the one `cleared` mapping the dispatch drain shares, stamped with
  `EvidenceSource::Probe` (the drain stamps `Live`); the warm rebuild admits a
  probe-sourced field `cleared` row while still skipping probe-sourced field
  negatives. `admit_refusal` queues a refused re-check's `broken` row
  (`usage_capture::refused_recheck_row`, `live` source) and waits for nothing.
  Revision stamps are read
  from the PUBLISHED router through a `Weak` to the daemon's swap, because the
  installation outlives the boot router across rebuilds and a Router holding a
  strong reference would keep itself alive. `install_probe_clear_ack(router,
  usage, live)` is consuming and called once from `serve.rs` inside
  `Arc::new_cyclic` around the swap; a reload needs none, since
  `carry_over_learned_from` attaches the outgoing installation. Sidecar
  `probe_clear_ack_tests.rs` drives a real writer (closed channel, committed,
  purge-superseded, revision stamp, dropped swap)
- `src/server/test_support.rs` -- `cfg(test)` helpers shared by more than one
  server sidecar: `isolate_usage_db` (points a config's usage DB at a tempdir),
  `drain_usage_writer_strict` / `drain_usage_writer_with_losses` (the usage
  crate's `test_support` drains, off the runtime's workers), the async
  `live_usage_writer` (one start-and-drain settle cycle on the db before
  returning a fresh writer), and `never_shutdown` (a shutdown receiver that never
  fires, for reload tests whose subject is not the shutdown race)
- `src/server/router_publish.rs` -- `publish_router`, the publication step every
  reload path shares. STAMPS the replacement's probe incarnation and retires the
  outgoing incarnation's work BEFORE `router_swap.store`: between a store and a
  later stamp the published router still carries the outgoing incarnation, so a
  request landing in that window queues work the stamp immediately retires,
  leaving the lane un-probed with nothing recording why. SYNCHRONOUS, and it
  delegates the ordering to the router rather than sequencing a stamp and a store
  itself: it passes the store to `publish_probe_incarnation_into`, which stamps and
  then invokes the callback before returning, all under the short lifecycle
  transition. So a shutdown cannot interleave between the stamp and the store, and
  a post-shutdown publication does not store at all. It waits on nothing that can
  be slow. One helper rather than three
  copies, and a source guard asserts `reload.rs` performs no store of its own and
  that this helper routes through the router's callback protocol
- `src/server/metrics_driver.rs` -- the periodic router-metrics snapshot driver
  and its `ROUTER_METRICS_SNAPSHOT_INTERVAL`; each tick logs the router
  metrics and the `stream_evidence_settle` counter, and flushes once more at
  shutdown so a session shorter than one interval still surfaces its totals
- `src/server/reload_failure.rs` -- `ReloadFailure`, the closed path-free
  class a rejected config reload returns and the daemon records
  (`config_load_failed`, `loader_panicked`, `router_build_failed`), and
  `ReloadFailureSnapshot` (class + age) the served doctor renders. Never the
  loader's error text
- `src/server/reload_shutdown.rs` -- `await_reload_tasks` and
  `RELOAD_TASK_SHUTDOWN_DEADLINE`: the ownership barrier that aborts and awaits
  an overrunning reload task. Tests in `reload_shutdown_tests.rs`
- `src/server/config_load.rs` -- effective-config load/parse/validate,
  re-exported at `server::` paths from `mod.rs`. The shared config loader
  splits into `parse_config_only` (one `routectl_router::preflight_raw_config`
  call + typed parse; sidecar `config_load_preflight_tests.rs` pins
  each refusal class to the driver's own message and proves a refused reload
  candidate never replaces the published router);
  `load_effective_config_unvalidated` wraps it over ONE read, returning
  `LoadedConfig { config, raw_text }`; `load_effective_config`
  adds the fail-fast `validate_effective_config` gate (every finding, one
  `config: ` line each).
  `read_parse_validate_config` is the synchronous hot-reload loader over
  `load_effective_config`, so a rejection returns
  `ReloadFailure::ConfigLoadFailed` (its WARN joins a multi-line loader error
  onto one line, with a `reasons` count);
  `warn_if_config_world_readable` (unix) WARNs on group/world-readable configs
  carrying secrets, credential-named `header_extras` / `payload_extras` keys
  included; `compute_max_body_bytes` converts the body-limit knob
  (zero is refused upstream by `validate_server_body_limit`)
- `src/server/auth.rs` -- listener middleware enforcing `[server.auth].tokens`
  via constant-time comparison; also `forbidden_host_response`, the token-less
  `/v1/*` host refusal (403) in the route's API-format error envelope
- `src/server/file_watch.rs` -- `notify-debouncer-full` fs-watch task; watches
  the parent dirs of `config.toml` / `credentials.json`, basename-routes
  events back to a `ReloadRequest::{Config,Credentials}` channel; at most
  one request per target per debounced batch (a tempfile + rename lands in
  one batch; a burst of plain writes can span several)
- `src/server/purge_settlement.rs` -- DAEMON-OWNED settlement of admitted
  capability purges: `SettlementTracker` (in-flight count + `Notify` +
  closed flag + an unaccounted-settlement channel), `SettlingPurge` (a learned
  purge or a seed lift, one settlement order for both), `SettlementOutcome`
  (`Purged` / `SeedLifted` / `Superseded` / `Failed(BatchCommit)`, because a
  clear whose finalize found a changed entry, or another address on its
  provider entry, removed nothing and is
  neither a success nor a durability failure), and the private `settle_owned`
  that awaits the receipt then finalizes or abandons. `settle` takes ownership of
  the reservation, the receipt and an `Arc<Router>` and spawns BEFORE the first
  await, so an HTTP future cancelled by a vanishing client cannot drop a receipt
  mid-commit and strand a lease; the handler keeps only a result receiver.
  `close_and_wait` is called in `serve.rs` AFTER the server stops accepting and
  BEFORE the writer drains (an in-flight settlement needs the writer alive), and
  a closed tracker refuses new settlements rather than spawning one that could
  outlive it. `AccountingGuard` decrements and notifies on every path including
  a panic unwind, and reports an unaccounted settlement -- which triggers
  terminal daemon shutdown, since the daemon then cannot say whether its
  registry agrees with its ledger for that key
- `src/server/request_id.rs` -- request-id middleware (`x-request-id` echo +
  `tracing` span field with allowlist sanitization); the request span is
  DEBUG for read-only polling paths (`/health`, `/status`, and the declared
  `/status/*` routes) and INFO otherwise; `uncovered_by_span` gives a
  rejection WARN its explicit `request_id` field only when that span is off.
  Also writes the one INFO end line of a request that fails without a usage
  row (`UnrecordedEnd`: `request refused`, or no answer at all);
  `UsageCapture::for_request` calls `mark_recorded` to opt a request out
- `src/server/status_gate.rs` -- anti-DNS-rebinding `HostAllowlist` (rejects a
  claimed authority outside {loopback literals with/without port, the bound
  `host:port`}) with ONE claim check, `disallowed_claim`, run by two guards:
  `host_guard` on `/status*` always (fixed 403 `forbidden_host`) and
  `ingress_host_guard` on the five `/v1/*` routes only when no listener token
  is configured (403 from `auth::forbidden_host_response`); both share the
  `HOST_403_COUNT` counter and one sampled WARN with a closed `surface` field
  (`status` / `ingress`). The load-shed half is status-subtree-ONLY.
  It validates EVERY claim the request makes, sharing all three rules with the
  mutating control route (`handlers::control`): every `Host` header value via
  `get_all` (not just the first), a non-UTF-8 `Host` value as a fail-CLOSED
  refusal (present but unevaluable), and the request URI's authority (HTTP/2
  carries `:authority` there with no `Host` at all). Only a request claiming no
  authority anywhere is permitted; a refusal logs a closed `claim_site`
  (`host_header` / `uri_authority`) so an operator learns WHERE to look without
  the caller's value ever being logged. `parse_authority` is the ONE authority
  parser -- `split_host_port` and `port_of` are projections of it, which is what
  stops the port answer from disagreeing with the host answer. Accepted grammar:
  a nonempty host; no userinfo `@` anywhere; BRACKETED contents that parse as an
  `Ipv6Addr` (brackets delimit an IPv6 literal and nothing else, so a bracketed
  domain or IPv4 value is refused rather than given a second spelling the
  predicate would treat as equivalent); after a bracketed literal only `]` or
  `]:<u16>`; and a bare port only as a `u16`. A zone-scoped literal
  (`[fe80::1%eth0]`) is deliberately UNSUPPORTED and fails closed -- see
  `parse_authority`'s own docs. Every other shape yields None rather than a
  partial host, so a malformed authority is never answered from a fragment of
  itself. Under a wildcard bind
  (`0.0.0.0` / `::`) no
  client can name the unspecified address literally, so the guard degrades to
  a PORT-only check -- a `Host` is allowed iff its parsed port equals the
  bound port (a portless Host fails closed); the token auth layer now sits
  ABOVE the guard and carries the real access decision on such binds.
  `apply_overload_layers` wraps a status router with
  `HandleErrorLayer(LoadShedLayer(GlobalConcurrencyLimitLayer(STATUS_MAX_INFLIGHT=4)))`
  -- a subtree-wide (`Global`, one shared semaphore across all status routes,
  not per-route) hardcoded concurrency cap that sheds excess IMMEDIATELY as
  the fixed JSON 503 `{"schema_version":1,"error":{"code":"overloaded",...}}`
  (never queues); `handle_status_overload` maps the shed error. The cap's UNIT
  is ADMITTED REQUESTS, and equals the concurrent blocking-builder count
  because the `/status` aggregate builds its panels sequentially -- pinned by
  `concurrent_aggregates_hold_at_most_max_inflight_blocking_builders`, which
  parks builders via `handlers/status/builder_probe.rs`. The builder half holds
  under CANCELLATION too, since `guard_panel` owns its capacity permit inside
  the blocking closure: `cancelled_single_panel_requests_do_not_free_builder_capacity`
  and `cancelled_aggregate_requests_do_not_free_builder_capacity` abort saturating
  requests and assert no new blocking work starts until the detached builders
  finish (the next request is DELAYED, not shed). Also owns
  `QUERY_BUDGET_MS = 10_000`, the per-request wall-clock budget for one
  `/status/query` ledger read counted from the body parse (worker-queue time
  included; the read runs under that route's own one-permit ledger-read gate,
  never a GET builder permit), `USAGE_BUDGET_MS = 2500`, the budget
  for one whole `/status/usage` collection (an overrun of either sheds as the
  `query_timeout` unavailable panel; the `/status` aggregate carries no usage
  panel, so it is no aggregate term), `AGGREGATE_RESERVE_MS = 1000`, the room
  the `/status` aggregate holds for its health, config, doctor, accounts,
  attention and models panels and the response write (bounds nothing at
  runtime; the attention panel fits it only by reading the doctor panel's
  report instead of gathering its own), `AGGREGATE_BUDGET_MS =
  AGGREGATE_RESERVE_MS`, the aggregate's whole budgeted stretch (the sum of
  its terms, which a panel with its own deadline would join), and
  `MODELS_PANEL_ALLOWANCE_MS = 100`, the models panel's named share of the
  reserve (`the_models_share_leaves_room_inside_the_aggregate_reserve` holds it
  under the reserve; `the_documented_aggregate_sum_matches_its_terms`
  holds the documented sum line to `AGGREGATE_BUDGET_MS`). The MODULE doc
  block carries the coupled timing numbers once -- these, `STATUS_MAX_INFLIGHT`,
  the ledger-read gate, `handlers/status/query.rs`'s `BODY_READ_TIMEOUT`, and
  the dashboard's two aborts and `BASE_MS` cadence -- plus the sum identities
  (`BODY_READ_TIMEOUT + QUERY_BUDGET_MS = 11000 <= 12000 QUERY_TIMEOUT_MS` and
  `AGGREGATE_BUDGET_MS = AGGREGATE_RESERVE_MS = 1000 <= 3500 TIMEOUT_MS`, both
  pinned against the served script by `handlers/status/page.rs` tests; they bound
  the BUDGETED stretches and explicitly NOT end-to-end request time: the
  ledger open, anchor probe and serialization sit outside the query
  deadline's reach), the reserve identity
  (`AGGREGATE_RESERVE_MS / 2 + MODELS_PANEL_ALLOWANCE_MS = 600 < 1000`), why
  the query abort may outlast the 5000ms cadence (the nudge skips while a
  query is in flight), the cancel-on-drop path, and the
  occupancy relationship; each const's own comment points there instead of
  repeating it. No const here is a config knob (no `config_classify` section)
- `src/server/secrets.rs` -- `CompositeStore` `SecretStore` dispatching
  `oauth://<provider>` to `OAuthStore` and `env://` / `file://` / `literal:`
  to `MemoryStore`; drops the oauth arm when no config folder resolves
  (neither `XDG_CONFIG_HOME` nor the home folder is an absolute path)

### handlers

- `src/handlers/mod.rs` -- groups per-route HTTP handlers
- `src/handlers/control.rs` -- `POST /control/capability/purge`, the server's
  one MUTATING route (its `state_key` must parse as a `StateKey` lane or the
  body is refused `invalid_request`): removes a single resident learned-capability entry through
  the two-phase reserve / durably-commit / finalize protocol in
  `src/router/capability_purge.rs`. Success is reported ONLY after an
  acknowledged durable commit of the `cleared` row (without that row the next
  boot's warm rebuild resurrects the negative, so reporting success first would
  tell the operator a still-acting verdict was gone). Every failure to persist --
  an unavailable writer, a full channel, a failed transaction, or a caller that
  cancelled mid-commit -- releases the lease, removes nothing, and
  answers a non-2xx `durability_failed`. An entry that changed, or whose
  provider entry got another address, while the purge ran answers
  `purge_superseded`. An entry kept in memory only
  (`ReservedPurge::is_memory_only`) has no such row and is finalized at once
  (`purge_in_memory`); a leased key, an entry whose admitted
  re-probe has not settled (`in_flight`), or an admitted-but-unsettled
  boundary answers `purge_busy` (`prepare_purge`'s `Busy`) and
  `PurgeOutcome::Stale` (no current producer) maps to `purge_stale`, each after
  ONE bounded retry against the
  current `ArcSwap` (safe because a refused reservation took no lease and committed
  nothing, so there is no partial state to collide with). A seeded beta flag with
  nothing resident runs the same path as a seed lift and answers with an added
  `seed_lifted: true`. `generation` rides the
  success envelope only -- absent, busy and failed answers carry no sampled
  value. Carries NO credential scheme of
  its own -- same socket, same `[server.auth]` layer as `/v1/*` -- and adds three
  narrowing checks ahead of the body read, each buying a distinct property:
  (1) a non-loopback PEER refusal via the shared `server::is_loopback` predicate
  (so an IPv4-mapped loopback peer from a dual-stack listener is accepted while a
  mapped public address is not; read off the `ConnectInfo` extension `serve.rs`
  installs); (2) an anti-DNS-rebinding AUTHORITY refusal via the shared
  `status_gate::is_loopback_authority`, applied to every `Host` header value
  (`get_all`, so a hostile duplicate cannot ride along) and to the request URI's
  authority (HTTP/2 carries `:authority` there with no `Host` at all, so a
  Host-only check would admit an h2c request), with a non-UTF-8 `Host` value
  failing CLOSED and only a request claiming no authority anywhere permitted --
  the check a content-type gate cannot substitute for, since a rebound hostname
  makes a page same-origin; and (3) a JSON `content-type` requirement via the
  shared `ingress_handle::is_json_content_type`, which buys only that a
  preflight-free simple cross-origin request cannot mutate. The authority check
  precedes the content-type check so a refusal is not an oracle for the body
  vocabulary. The read-only `/status*` subtree applies the SAME claim sites and
  the same fail-closed handling through the same predicate, differing only in its
  wider allowlist (loopback plus the bound address, or port-only under a wildcard
  bind) -- see `src/server/status_gate.rs`.
  Closed two-field request vocabulary with `deny_unknown_fields`; every body
  rejection collapses to one fixed `invalid_request` code so a refusal cannot
  report which validation failed. A clean no-op on an absent key answers 200 with
  `purged: false` and writes nothing
- `src/handlers/health.rs` -- `GET /health` returning version + status
- `src/handlers/models.rs` -- `GET /v1/models` listing aliases + `[models]`
  keys (skips `default` and glob keys; every nickname is listed), each entry emitted through
  the private `ModelListEntry` serialize struct carrying `context_length` read
  off the resolved table via `Router::context_window_for` (omitted when no
  `context_window` is configured, or when the first target's `oauth://`
  credential is not activated per `is_oauth_activated`); on the forwarded
  (pure-proxy) lane (`forwarded_proxy_target`:
  `Router::has_forwarded_provider` AND the request arrived via the MITM
  reinject leg carrying a captured client bearer AND the forwarded provider's
  `base_url` is pinned to `api.anthropic.com`) the handler proxies through to
  Anthropic's real `/v1/models` list via `crate::proxy::forward` and returns
  it verbatim; every other case, including any proxy failure, fails soft to
  the local list above
- `src/server/confirmation_advance.rs` -- DAEMON-OWNED advancement of acknowledged
  field-verdict confirmations, the read-side sibling of `purge_settlement.rs` against
  the same bug class. `ConfirmationTracker` (`claim` before admission / `advance`
  spending the claim on a spawned task / `close_and_wait`), `ConfirmationClaim` (a
  `#[must_use]` slot whose `Drop` releases an unspent one), `ConfirmationIdentity` (the
  event's stamps carried VERBATIM, never re-derived on the task), and
  `CONFIRMATION_DEADLINE`. WHY THE AWAIT CANNOT LIVE IN THE REQUEST: a handler's future
  is cancelled when the client goes away, and awaiting the write's outcome is a
  cancellation point -- cancelling there drops the receipt mid-commit, so the row lands
  and the count is never applied, leaving the verdict dormant until a restart, silently
  and only for the requests whose clients hung up. Second reason, independent: no client
  response should wait on SQLite for work the client did not ask for. `advance` returns
  NOTHING (unlike the purge settlement's result receiver) precisely so no caller can
  await it and reintroduce the cancellation point. ITS SHUTDOWN CONTRACT IS LOOSER THAN
  THE PURGE TRACKER'S, deliberately: this task holds no lease and owes the registry
  nothing, and its row is already durable, so an abandoned advancement loses only an
  in-memory count the next boot's cold-rebuild seed restores -- the documented recovery,
  and the only path that existed before. So a timeout logs at INFO and shutdown
  continues, where a purge settlement's timeout is ambiguous routing state. Awaited from
  `serve.rs` after the purge settlements and before the writer drains (an in-flight
  advancement needs the writer alive); a refused claim at shutdown is safe for the same
  reason abandonment is. Behavior in
  `src/server/confirmation_advance_tests.rs`, whose `ParkedWriter` holds the writer
  channel's receiving end so "the row has not committed yet" is a state the test
  ESTABLISHES rather than races -- it releases by starting the REAL writer over that
  channel through `UsageWriter::start_over_channel`, so the commit and its durability
  are production's. The hostile-concurrency sweep against `close_and_wait` (hundreds
  of contenders racing one close, repeated across rounds) lives in the `include!`d
  fragment `confirmation_advance_hostile_tests.rs`, kept separate to hold the host
  under the size ceiling
- `src/handlers/capability_ack_drain.rs` -- the ACKNOWLEDGED drain for
  ENVELOPE-FIELD verdict events, and the eligibility advance it authorizes.
  `is_field_verdict_event` routes one class off the best-effort drain (read
  through `routectl_router::capability_key_is_field_verdict`, the namespace's own
  published predicate -- never a prefix spelled here), and
  `acknowledge_field_confirmations(router, usage, meta, catalog_version,
  overlay_revision)` writes each such row through
  `UsageHandle::admit_acknowledged_capability_event`, awaits the outcome, and
  calls `Router::acknowledge_durable_field_confirmation` only for a row that
  landed. SYNCHRONOUS: it admits, hands the receipt to
  `server::confirmation_advance`'s tracker, and returns -- nothing here awaits, so a
  cancelled request cannot interrupt it and no response waits on SQLite. The tracker
  CLAIM is taken before the admission, so a committed row always has a task accounting
  for it. THAT is what makes a newly confirmed reactive repair pre-flight
  eligible within the SAME process, with no restart: the count advances on the
  acknowledgment and nowhere else, so an unacknowledged, failed, superseded, or
  timed-out write advances nothing and the lane stays on reactive
  forward-and-repair. Called from all three ingress walks (`ingress_handle`'s
  complete, fast-stream, and warm-hold paths, via
  `UsageCapture::acknowledge_field_confirmations`) and from
  `messages_count_tokens`; `usage_capture`'s best-effort drain EXCLUDES this
  class, so one fact writes one row -- two would double the observation count a
  warm rebuild reads back
- `src/handlers/chat_completions.rs` -- `POST /v1/chat/completions` thin
  wrapper around `ingress_handle` with `OpenAiIngress`
- `src/handlers/messages.rs` -- `POST /v1/messages` thin wrapper around
  `ingress_handle` with `AnthropicIngress`
- `src/handlers/messages_count_tokens.rs` -- `POST /v1/messages/count_tokens`
  proxy that walks the chain to the first seat able to count in the
  caller's Anthropic tokenizer (`seat_can_count_tokens`); runs
  `enforce_pure_proxy_admission` before the body is parsed, as `ingress_handle`
  does; captures the posted body via `capture_ingress_wire` and the
  forwarded-lane identity via `ingress_handle::capture_forwarded_identity`
  right after parse; writes one `Operation::CountTokens` usage row through
  `UsageCapture`. Tests: `messages_count_tokens_forwarded_tests.rs`
- `src/handlers/responses.rs` -- `POST /v1/responses` thin wrapper around
  `ingress_handle` with `ResponsesIngress`
- `src/handlers/ingress_handle.rs` -- generic ingress driver: parse + route +
  render; SSE streaming with cancellation. Constructs the `UsageCapture` guard
  (now defined in `usage_capture.rs`) at the boundary and drives its
  `observe_*` / `finalize` calls across the non-stream (`complete_response`)
  and stream paths. Streaming uses the inverted grace-gated commit (option
  (b')): `stream_response` holds the dispatch as an un-awaited `'static`
  `DispatchFut` and hands it to `stream_dispatch_gated`, which
  `tokio::select!`s it (biased) against a `STREAM_EARLY_FLUSH_GRACE` (2500ms)
  flush-timing backstop. On a dialect with `reports_opening_usage` the
  admission builds an `OpeningMeter` first (see `opening_meter.rs`), carried
  in a `StreamTurn`, and installs the meter's `AttemptOpening` slot as
  `RouterOptions::attempt_opening`. FAST branch (resolves within grace): `Ok` seeds the
  served-lane opening and spawns `render_checked_stream_task` on the resolved stream
  (the winner's own opener, if its opening chunk carries one, renders
  instead); `Err` returns a REAL HTTP
  status via `map_error` (preserving the SDK pre-stream 529 retry).
  GRACE-EXPIRY branch: reads the meter's `grace_snapshot` once, synchronously,
  into `StreamRequestContext::early_opening` (the attempt in flight at the
  grace mark), commits the SSE `Response` (`build_sse_response`) and
  spawns `warm_render_task`, which seeds the provisional opening (that shown
  opening when there is one, else the head-lane selection) and
  flushes the dialect `early_frame` as the
  first body byte BEFORE awaiting the still-pending dispatch
  (emit-then-dispatch invariant), then on `Ok` drives the shared
  `drive_stream` loop (dedups the already-emitted `message_start`;
  `drive_stream` `tokio::select!`s each upstream poll (biased) against
  `tx.closed()`, so a client disconnect cancels the upstream immediately on
  channel close rather than waiting for a send to fail) or on `Err` emits ONE
  terminal in-stream `render_error_eos` + finalizes from the dispatch's
  attempt count (`outcome_for_dispatch_err`: a refusal that dialed nothing is
  `gate_blocked`) with the `pre_content_dispatch` stage marker (`observe_meta` runs inside the task;
  Drop `cancelled` reserved for an unobserved exit). Also owns the
  forwarded-mode (pure-proxy) ingress path: `enforce_pure_proxy_admission`
  (the shared admission gate all three dialect handlers funnel through and
  `messages_count_tokens` calls at the same position, backed
  by the pure `classify_pure_proxy_rejection` decision core over
  `PureProxyAdmissionInputs`) runs BEFORE body parse and rejects a malformed
  forwarded request via `pure_proxy_metrics::record_rejection`;
  `capture_forwarded_identity` (also called by `messages_count_tokens`) runs
  `capture_forwarded_bearer` / `capture_stainless_headers`, which populate
  `req.routectl_internal.forwarded_bearer` / `.stainless_headers` under the
  shared two-key `forwarded_capture_armed` gate (the process's `MitmSeamNonce`
  value matches the inbound seam header AND
  `Router::has_forwarded_provider()`; a spoofed seam header with a
  non-matching nonce is treated as seam-absent). `map_error` -> `error_response`
  also echoes an `Error::Upstream.retry_after` reset hint onto a client-facing
  `Retry-After` header (RFC 7231 integer seconds via
  `local_unavailable::retry_after_secs`: rounded UP, clamped 1..=3600) so a
  client SDK's own 429/503 backoff keeps the upstream hint.
  An `Error::LocalRefusal` renders as a 400 `invalid_request_error` whose
  envelope and stream terminal match an upstream 400 carrying the same
  refusal (pinned in `local_refusal_envelope_tests.rs`). An
  `Error::LocallyUnavailable` renders as a 503 whose error type is the
  eligibility reason token, with a `Retry-After` from its known wait (message
  and seconds from `local_unavailable.rs`). A parse failure
  counts on `<ingress>->local` with its reason (`render_parse_failure`).
  Upstream-authored text (extracted message / param, `Error::Streaming`)
  reaches a client envelope only through `client_upstream_detail` (core
  `scrub_upstream_text`, control-char filter, length bound); upstream type,
  code and request id pass `is_client_safe_token` or are dropped.
  `end_stream_then_report` ends a stream and times its problem report, waiting
  at most `REPORT_WAIT_LIMIT` (30 seconds) for the client to take the end
- `src/handlers/refusal_reason_matrix_tests.rs` -- one request per reachable
  `RefusalReason` through the real ingress, a built router and its egress
  against a mock upstream: each row asserts a 400, zero upstream calls and
  exactly one `(lane, reason)` count; it names the two reasons no request
  reaches (`translation-accounting`, `schema-depth`) and pins that a
  too-deep schema is refused as `unparseable` first. Three chain tests drive
  the cache breakpoint rules through a fallback: an openai-compat target
  serves an over-cap request, and an anthropic-api refusal and a Bedrock
  Invoke top-level-marker lowering refusal each count once on their lane
  before the next target answers 200
- `src/handlers/image_by_file_id_e2e_tests.rs` -- an image named by an uploaded
  file's id: what each provider class receives, and what the client reads when
  the provider cannot use the id, also in a fallback chain
- `src/handlers/one_tool_call_e2e_tests.rs` -- what each upstream receives when
  a client asks for one tool call at a time, allows several or says nothing,
  from every client format to every provider and auth surface
- `src/handlers/later_attempt_e2e_tests.rs` -- through `ingress_handle`: the body
  the next pool seat gets, the whole reply after a fallback, and the error a
  client reads when every target failed
- `src/handlers/parallel_call_history_e2e_tests.rs` -- parallel tool calls and
  their results from each client dialect reach Messages, Chat and Responses
  upstreams in order; signed and redacted thinking returns to the Messages API
- `src/handlers/reply_content_e2e_tests.rs` -- the text, reasoning and parallel
  calls clients receive from Chat, Messages and Converse upstreams, and a
  Responses client's ending when the upstream is cut
- `src/handlers/reply_lane_content_e2e_tests.rs` -- the reply shapes only some
  upstream dialects have, as clients receive them: several signed thinking
  blocks, stop sequences, interleaved items, incomplete and in-band error endings
- `src/handlers/reply_ending_e2e_tests.rs` -- how a reply that was cut, filtered
  or refused ends for each client, whole and streamed, from every provider format
- `src/handlers/empty_ending_e2e_tests.rs` -- a streamed reply without content
  from every provider format, for each client and with one and two targets: the
  ending, the targets asked, the breaker, the usage row and the log line
- `src/handlers/reply_message_items_e2e_tests.rs` -- the message items, content
  parts and `annotations` of a Responses upstream's reply as each client gets
  them, whole and streamed, and the reply sent back as history
- `src/handlers/cut_tool_call_e2e_tests.rs` -- what each client and the usage
  row hold when a Chat upstream ends inside a tool call, with and without
  `[DONE]`
- `src/handlers/reply_block_start_e2e_tests.rs` -- text and tool input inside a
  Messages upstream's `content_block_start` reach every client once
- `src/handlers/stream_choices_e2e_tests.rs` -- which choice of a stream of
  several each client is shown, its usage row and the fallback
- `src/handlers/stream_error_event_e2e_tests.rs` -- a bare `error` event of a
  Responses upstream against `response.failed` with the same error: client
  bytes, routing and ledger row
- `src/handlers/rejected_reply_log_e2e_tests.rs` -- what the log and a client
  get of a reply routectl cannot accept, per provider format, streamed and
  whole: the member and the mismatch, no value of the reply, and the next
  target's answer while nothing has reached the client
- `src/handlers/error_text_log_e2e_tests.rs` -- what an error a provider
  reports leaves in the log and in the client's reply, with prompt redaction
  on and off
- `src/handlers/tolerated_reply_log_e2e_tests.rs` -- what they get of a stream
  event with a wrong member the reply is not refused for: one WARN per reply
  without what was sent, and the rest of the reply as it is
- `src/handlers/reply_block_order_e2e_tests.rs` -- the order of the content
  blocks a Messages client gets, whole and streamed, and the next upstream's
  body when that reply comes back as history
- `src/handlers/reply_reader_parity_e2e_tests.rs` -- one answer, whole and as a
  stream, from every provider format to each client: the same text, thinking,
  calls, finish and usage, the named exceptions, and the turn sent back to Claude
- `src/handlers/default_dialect_reasoning_e2e_tests.rs` -- what each client is
  shown of the reasoning of a Chat provider on the default dialect, whole and
  streamed, beside `reasoning_details` of the host's own too, and what the other
  dialects show
- `src/handlers/reasoned_items_e2e_tests.rs` -- a reply's reasoning before its
  message items for a Responses client, whole and streamed, from a Responses and
  a Chat provider
- `src/handlers/default_dialect_next_turn_e2e_tests.rs` -- the next turn of a
  client that was shown such reasoning: what goes back to that provider, with
  `history_reasoning = "preserve"` too, and to another one
- `src/handlers/emptied_turn_e2e_tests.rs` -- an assistant turn that held only
  reasoning a Claude upstream is not sent, on every Claude lane: left out, the
  turns around it kept, and the turns that still go out
- `src/handlers/thinking_off_e2e_tests.rs` -- what each OpenAI-format lane
  receives when a client of each format turns thinking off, or says nothing
  about it, whole and streamed
- `src/handlers/text_input_wire_e2e_tests.rs` -- a Responses client's `input` sent
  as plain text: the one user message each Responses surface is sent, and what the
  wire check reports when the body holds anything else
- `src/handlers/reply_call_order_e2e_tests.rs` -- the parallel calls a Chat
  client that places them by arrival holds of a Responses upstream, when a
  later call's arguments come first, at every ending
- `src/handlers/converted_search_e2e_tests.rs` -- a Messages client's web search
  on an openai-responses target through the real ingress: the body sent, the
  blocks, usage and ledger row the reply becomes, whole and streamed, what other
  clients of the lane get, and the reply sent back as history to each upstream
- `src/handlers/chat_search_e2e_tests.rs` -- a Chat client's `web_search_options`:
  the search each target is sent, its settings, what a target without one or a
  `tool_choice` that is not `auto` loses, and when a refusal moves the request
- `src/handlers/chat_search_reply_e2e_tests.rs` -- the reply to such a request
  from OpenAI and Claude, whole and streamed: one text, its sources, their
  places and their chunk, and nothing else of the search
- `src/handlers/chat_search_thinking_e2e_tests.rs` -- Claude's thinking around a
  search for such a client: what it gets, and what the next two requests carry
  to every Claude lane and to the other targets
- `src/handlers/cached_thinking_after_search_e2e_tests.rs` -- the thinking cache
  after a converted search: the next two requests of a Responses and a Chat
  client get back no thinking from after it, a Messages client all of it
- `src/handlers/chat_bytes_tests.rs` -- recorded bytes no search conversion may
  change: a Chat target's body for a request with `web_search_options`, and the
  replies of a Chat client that did not send it
- `src/handlers/codex_search_e2e_tests.rs` -- a Responses client's web search on
  an anthropic-messages target through the real ingress: the body sent, the
  items and their order, whole and streamed, what the reply proves about the
  target, and the reply sent back as history to each upstream
- `src/handlers/codex_search_history_e2e_tests.rs` -- the next request of a
  turn that searched on an anthropic-messages target: which of Claude's thinking
  goes back, where a turn ends, and a search asked for beside a function call
- `src/handlers/reply_citations_e2e_tests.rs` -- the text blocks, citations and
  server tool counts of a Messages upstream reply as each client receives them,
  a Responses client's as annotations, and as the next upstream gets them back
- `src/handlers/annotation_history_e2e_tests.rs` -- what each provider format is
  sent for a Responses client's history whose answers hold `annotations`
- `src/handlers/paused_reply_e2e_tests.rs` -- a turn Claude paused, from every
  Claude lane to each client, whole and streamed
- `src/handlers/same_format_search_bytes_tests.rs` -- the recorded request and
  reply bytes of a web search between a client and an upstream of one format
- `src/handlers/refusal_reply_e2e_tests.rs` -- what each client receives, and
  the router and ledger record, for refusal text streamed by a scripted
  provider or whole from a Chat upstream
- `src/handlers/past_freeform_call_e2e_tests.rs` -- a past Chat freeform call
  reaches a Chat target as written; every other target refuses the request
  before dialing, alone, in a fallback walk and for a token count
- `src/handlers/freeform_cross_format_tests.rs` -- a Responses client's
  freeform tools, choices and past calls on every provider kind: left out,
  counted once and logged without content, or native as written
- `src/handlers/freeform_reply_e2e_tests.rs` -- the replies to such requests,
  whole and streamed, in a fallback walk and for a token count
- `src/handlers/stream_refusal_delivery_tests.rs` -- what Chat, Messages and
  Responses clients receive, streamed and whole, when an openai-responses
  upstream refuses, with the ledger outcome and the fallback walk
- `src/handlers/refusal_clients_tests.rs` -- what each client receives, whole
  and streamed, when an upstream refuses, alone or beside text or a tool call,
  on a two-target chain
- `src/handlers/refusal_next_turn_tests.rs` -- what the next upstream receives
  when a client sends a refused turn back as history
- `src/handlers/ingress_wire.rs` -- `capture_ingress_wire`: right after parse,
  attaches the posted body (refcount), its dialect (from `provenance`) and the
  client version (stable Claude CLI version, else the first safe
  user-agent `product/version` token) as `routectl_internal.ingress_wire`;
  `classify_harness` maps the user-agent to the closed usage `Harness` token
- `src/handlers/response_wire.rs` -- client side of the response-leg wire
  check: `ClientSink` / `ClientStreamCheck` (built with the rendering ingress
  adapter's id) fold the frames `drive_stream` sends when the dispatch carried
  a `ResponseCheck` and hand them to `compare_traced_stream` at drop;
  `CheckedBody`, `response_edits_for` and `abandon_unrendered` serve the
  complete path; `PendingRow` holds the rendered response's usage row (and
  live calibration sample) inside `CheckedBody` until the body is sent or dropped,
  and `CheckedBody` puts a listed request's report on its frame (`AfterSent`).
  `response_wire_problem_tests.rs`: a reply routectl cannot write, and one it
  changes on the way, as the problem list holds them
- `src/handlers/problem_report.rs` -- `ReportSeed` holds the client's body (up
  to 2 MiB, by reference count) until the usage row is written;
  `FinalFailure::of_class` reads an internal error off the row's error class, and
  `found_in` decides from that and the observation slot what is listed; dropping the
  `ProblemReport` outlines the body and hands the sighting to
  `server::problems`. `AfterSent` / `report_after` keep a report on a
  response's bytes until the connection has written them; a stream's task drops
  its own once the connection has let go of the stream, or 30 seconds after it
  began to end it when the client stops reading (`end_stream_then_report` in
  `ingress_handle.rs`; tests in `stream_report_wait_tests.rs`)
- `src/handlers/credential_message.rs` -- the fixed client message for a
  local `Error::Credential`: the reason token and, when a wait is carried,
  the remaining seconds; never the provider id or OAuth detail; and
  `with_doctor_hint`, which ends every client message whose cause is a stored
  login (`Error::is_stored_login_failure`) with `DOCTOR_HINT`
- `src/handlers/local_unavailable.rs` -- the client-facing parts of an
  `Error::LocallyUnavailable`: `retry_after_secs` (rounded up, clamped
  1..=3600 s, `None` stays `None`) and the fixed message naming the reason
  token and the wait
- `src/handlers/reason_detail.rs` -- `with_reason_suffix`: appends
  ` (reason: <token>)` from the error's typed `UpstreamReason` to every
  client error message (non-stream envelope and stream terminal, all three
  dialects), skipped when the message already carries a routectl-rendered
  reason segment (` (reason: <token>)`, or `: <token>` at the end or before `: `)
- `src/handlers/pure_proxy_metrics.rs` -- forwarded-mode (pure-proxy) ingress
  admission-rejection counter + structured rejection log.
  `PureProxyRejectionReason` (closed 2-variant enum: `TokenMissing` /
  `IdentityMissing`, each mapping to an HTTP status via `status()`) is the
  sole dimension of the lock-free `PureProxyRejections` counter (`by_reason:
  [AtomicU64; 2]`, one process-global `static LazyLock` instance since ingress
  admission rejects before any listener-scoped metrics carrier exists);
  `record_rejection(reason, has_client_session_id)` bumps the counter and
  emits one WARN carrying only safe dimensions (reason, status, a fixed
  `credential_source = "forwarded"` token, and the session-id-presence
  boolean) -- never the forwarded token itself
- `src/handlers/stream_evidence_settle.rs` -- settles a streamed reply's
  response evidence. `StreamEvidenceSlot` holds the router's
  `StreamEvidence` carrier taken off the dispatch meta at the commit;
  `drive_stream` turns it into a `PendingStreamEvidence` and calls `settle`
  only at the natural, fully delivered end (after `render_eos`, beside
  `finalize(Outcome::Ok)`), reading verified observations only through the
  router published at settle time (`StreamEvidenceSettler` over the daemon's
  `ArcSwap<Router>`) and draining them via
  `usage_capture::drain_observation_events`. A settle whose fold the
  detectors did not read counts `abandoned/ended`; dropped unsettled it
  writes nothing and counts the exit. `rc_stream_evidence_total{result,exit}` is a
  process-global counter flushed by the router-metrics driver.
  Tests: unit tests inline; the exit table, the complete-vs-stream parity
  fixture and the openai-compat truncation case through the real
  `warm_render_task` / `drive_stream` in `stream_evidence_settle_tests.rs`
- `src/handlers/opening_meter.rs` -- `OpeningMeter`: the Anthropic stream's
  opening context count. `admit` reserves the session-anchor turn BEFORE
  measuring the request (bounded `AnchorKey`; no key -> unanchored), takes
  the admission ratio snapshot (an unkeyed turn also a `ModelRatioSlot`) and
  reads the route head and publication generation off the request's Router;
  `served_opening` (fast path, final) runs `select_opening`;
  `provisional_opening` (warm path) takes the opening shown at the grace mark
  when there is one (a provisional `UpstreamWire`), else runs `select_opening`
  on the head lane. The meter owns the turn's router `AttemptOpening` slot
  (`attempt_opening`), read once by `grace_snapshot` -> `ShownOpening`; a
  shown count never teaches a ratio or anchor. `observe_opening_chunk` records whether the
  fast winner's own opener replaced the seed (`OpeningOrigin::UpstreamWire`,
  carrying `WireOpening { origin, from_vendor_endpoint, provisional }`: labelled
  `upstream_wire` for the vendor endpoint, `upstream_wire_unverified` for a
  compatible proxy);
  `terminal_candidate` (read before render) + `accept_rendered` (after
  render) keep only usage the Anthropic renderer accepted from the finish
  chunk on (first choice only, as the renderer reads), whose
  `UsageInputSource` is terminal evidence, and freeze once the
  render emits `message_stop` (stragglers are ignored); `settle_completed` is
  called only on natural EOS and publishes the anchor and learned ratios via
  `PendingAnchor::settle_measured` (or the unkeyed `ModelRatioSlot`) only
  with that input.
  Raw, ratio and calibration inputs come from one `estimate_request` pass.
  `OpeningOrigin` exposes stable source / reason / provisional labels;
  `diagnostics` snapshots them with the rendered cache-inclusive opening
  input, head-vs-served lane switch, the serving attempt's first-event time
  and vendor flag, and the accepted terminal's `UsageInputSource` (any
  variant, or missing) for the usage row. `StreamTurn` bundles session key,
  stream context, meter and the stream-evidence slot.
  Tests: `opening_meter_tests.rs`, `opening_meter_ratio_tests.rs`; end-to-end
  through `ingress_handle` in `opening_e2e_tests.rs` (fast/slow openings,
  fallback, other dialects), `opening_anchor_e2e_tests.rs` (anchor hits,
  invalidations, publication) and `opening_ratio_e2e_tests.rs` (learned ratios),
  over the scripted loopback upstream in `opening_rig_tests.rs`; the network
  boundary (first body byte, HTTP status, client hangup) in
  `tests/opening_count_network.rs`; persisted diagnostics read back from a
  real ledger in `opening_ledger_accuracy_tests.rs` (sources, numbers,
  timings, terminal labels, vendor verification) and
  `opening_ledger_exit_tests.rs` (no-opening rows, disconnects and errors
  after an opening), over the shared `opening_ledger_rig_tests.rs`. Calls
  `ingress::session_key::derive_missing_session_key` before dispatch; tested
  through the handler in `conversation_key_arrival_e2e_tests.rs` (who gets a
  derived key) and `conversation_key_reader_e2e_tests.rs` (the readers using it)
- `src/handlers/opening_diagnostics.rs` -- the usage-ledger vocabulary of a
  metered stream's opening, stored in the existing `extra` JSON column (no
  schema change): `key` (`opening_present`, `opening_source`,
  `opening_reason`, `opening_input`, `opening_raw`, `opening_ratio_permille`,
  `opening_provisional`,
  `opening_lane_switched`, `opening_first_event_ms`, `opening_first_enqueue_ms`,
  `terminal_source`, `terminal_input`, `terminal_vendor_verified`), the
  `source` and `terminal` label sets, `OpeningDiagnostics::extra_entries`
  (numbers and booleans as JSON types; a row with no chosen opening or no
  enqueued body event gets only `opening_present = false`) and
  `TerminalReport::vendor_verified` (an explicit final report counts only
  when its chunk's `usage_from_vendor_endpoint` is true).
  `ingress_handle` stamps it via `UsageCapture::stamp_opening_diagnostics`:
  primed at the stream gate before dispatch resolves (so every early exit,
  `Drop` included, reads `opening_present = false`), then after the warm
  early frame, after the warm path binds its served lane, whenever the
  renderer accepts a changed terminal report (before any send), at the first
  enqueued event, and at natural EOS. `is_terminal_evidence_label` maps a
  persisted `terminal_source` back to `UsageInputSource::is_terminal_evidence`
  for the read-side report (`commands/opening_accuracy/`), which also reads
  `key::ALL` and the closed `OPENING_SOURCE_LABELS` / `OPENING_REASON_LABELS` /
  `TERMINAL_SOURCE_LABELS` sets (built from the producers' own `as_str`
  constants and pinned against them by test).
  Tests: `opening_diagnostics_tests.rs`; `opening_accuracy_boundary_tests.rs`
  reads rows two daemon processes wrote to one ledger back through the report
- `src/handlers/request_finished_log.rs` -- `emit_request_finished`, the one
  content-free INFO `request finished` line per client request, rendered from
  the finished `UsageRecord` in `UsageCapture::finalize` before the row is
  queued; routing names and the request id pass through `sanitize_for_log`.
  Tests: `usage_capture_finished_log_tests.rs`
- `src/handlers/usage_capture.rs` -- `UsageCapture`, the unified RAII capture
  guard (replaces the former `EgressStreamSummary`) that records exactly ONE
  `UsageRecord` per request on both ingress paths: a draft is seeded from the
  request shape + `RequestId` (`build_usage_draft`), the
  dispatch/token/quota/outcome columns are stamped from `DispatchMeta` +
  `ChatResponse`/`ChatChunk` + `UpstreamMeta`, `finalize(outcome)` emits the
  row once (idempotent), and the Drop fallback stamps `cancelled` for a
  request whose exit was never observed (an observed hangup finalizes
  `client_disconnect` first). Also subsumes the egress stream
  trace-summary line. Owns the outcome-mapping helpers
  (`outcome_for_dispatch_err`, `error_class_of`; a `LocallyUnavailable` is
  class `locally_unavailable`) and copies the observation's six skip counts
  and five walk counts onto the row, with the lost and odd kinds under
  `extra.translation_kinds` (`stamp_translation_kinds`), plus the cache-write total and
  per-lifetime split as one pair from one usage object (the effective total --
  stated, else the split's sum -- is also what input subtracts); `mark_body_delivered` stamps the 200; also the auto-cache outcome
  signal (`is_cache_thrash` + `emit_cache_outcome`: `cache_auto_outcome` at
  DEBUG when an auto-emitted front or terminal breakpoint is created with a reported
  read, a WARN beside it when `server::unread_cache_writes` says repeated
  unread writes are due one, silent when no read was reported).
  Also owns `StreamStage` +
  `mark_stream_stage`, which stamps `extra.stream_stage`
  (`pre_content_dispatch`, `mid_stream` or `render`) so the ledger keeps a
  warm-hold pre-content dispatch failure, a mid-stream cut and a reply routectl
  could not render apart (all are `UpstreamError`), holds the
  `ReportSeed` of an inference request until `finalize`, which makes the
  `ProblemReport` of one that is listed (`take_report`; `observe_render_failure`
  marks a reply routectl could not write), and stamps `extra.placement` from
  `DispatchMeta::placement` (the pace-rule record of a won birth, move or
  keyless placement), and `extra.conversation_key_source` on a row whose
  session key was derived at arrival. Also owns the `http_status` transport-status contract (the
  status the CLIENT received): `observe_response` stamps a fixed 200,
  `mark_stream_http_committed` stamps 200 at the first SSE event enqueue
  (idempotent -- writes only while `http_status` is unset; its first call
  also records the first-enqueue instant `stamp_opening_diagnostics` times
  against -- server side, not client receipt), and
  `observe_error` records an upstream status ONLY while `http_status` is still
  unset (pre-head) and never for the status-0 local sentinel, so a mid-stream
  provider failure after the head committed keeps the client-seen 200 with the
  fault carried by `outcome`/`error_class`/`stream_stage` instead; pre-fix
  streaming rows are NULL. `observe_error` also stamps the ledger
  `resolved_class` column, GATED on the walk having evaluated a target, also
  one nothing was sent to (only when `provider_kind` was already set by
  `observe_meta`): it classifies via `routectl_core::failure_class::classify` +
  `FailureClass::class_token` (a failure before any target was evaluated,
  or an `Unknown` class with no token, persists NULL -> "unclassified"), and
  stamps the terminal error's typed credential reason
  (`Error::upstream_reason()`) into `extra.upstream_reason` (key absent for a
  reasonless error; only the terminal error reaches `observe_error`, so a 401
  a fallback recovered from leaves no key). Also
  owns `drain_capability_events`, which drains `DispatchMeta`'s captured
  capability signals into the unified `capability_events` ledger (one
  `try_send_capability_event` per event, stamped with the `(catalog_version,
  overlay_revision)` `observe_meta` reads off the `Router` getters at the
  ingress boundary): `learned_capabilities` -> `broken` rows (phase / tier
  / evidence class from the event, and `settled_at` as the row time of a
  refused re-probe, through `epoch_ms_at`), then `cleared_capabilities` -> `cleared`
  rows (`live` source), then `capability_observations` -> `verified`
  / `suspect` rows (phase `f3`, the pinned evidence-class token). Empty on the
  common non-capability path, best-effort like every usage write.
  `drain_observation_events` writes the same observation rows for a streamed
  reply's evidence settled after the meta drained, and
  `stamp_capability_refusal` records an all-lanes capability refusal under
  `extra.unsupported_capability` / `extra.unsupported_lanes`. The legacy
  `capability_learn_events` table takes no writes from any path (the table
  remains as retained history, no DROP). Also
  owns the token-estimate calibration pair's capture side: `observe_meta`
  copies `DispatchMeta::calib_estimated_tokens` (the numerator the router
  stamps per dispatched attempt), `observe_response` / `observe_chunk` hold the
  cache-INCLUSIVE canonical `prompt_tokens` on the guard, and `finalize`
  admits it into `calib_prompt_tokens` via `admissible_prompt_total` -- success
  outcome AND an own-credential dispatch (`served_forwarded_credential` unset)
  AND a nonzero reported total, otherwise NULL (the canonical field is
  not optional, so an unreported total arrives as a real 0).
  `record_calibration_sample` feeds that SAME admitted pair into the router's
  in-memory per-lane store (post-response, best-effort), keyed on the served
  wire upstream the ledger row's
  `upstream` column also carries.
  The non-streaming caller records it on the same boundary as `finalize(Ok)`,
  once the rendered body is sent (`response_wire::PendingRow`): a render
  failure finalizes `upstream_error`, which clears the persisted calibration
  columns and is refused by the calibration startup replay (`outcome = 'ok'`
  only), so recording earlier would leave the live store holding evidence the
  ledger refused
- `src/handlers/status/mod.rs` -- read-only `/status` family. `StatusState`
  carries ONLY read handles (a `StatusRouterHandle` read-only facade over the
  router `ArcSwap` -- see `router_view.rs` -- plus the `activation` `ArcSwap`
  + resolved `usage_db_path`/`config_path`, plus a `DaemonMetaHandle` read
  facade -- see `daemon_meta.rs`) via `from_app`, plus the daemon-lifetime
  `FidelityGate` and the boot `WarmReport` (`with_warm_report` at serve,
  `warm_report()` read by the doctor panel; `not_run` otherwise) and the old
  config folders read once at start (`with_legacy_config_dirs` at serve,
  `legacy_config_dirs()` read by the doctor panel; empty otherwise) and the
  read-only `ProblemsView` of the problem list, so a status
  handler is structurally incapable of mutation, of reaching a raw
  `Router`/`.config`/dispatch, or of touching the forwarding seam;
  `PanelObservability`/`PanelCounters` are the per-panel last-availability +
  shed-count scaffold (`record` logs each availability edge once: WARN into a
  degraded source, DEBUG for an expected absence or a recovery), with
  `/status/query`'s two request modes on SEPARATE detectors (`status_query` /
  `status_query_series`) so a healthy aggregate poll cannot mask a consistently
  failing series poll.
  `status_router() -> Router<Arc<StatusState>>` registers GET-only panel routes
  (`/status`, `/status/{usage,health,config,doctor,accounts,attention,models,problems}`; non-GET gets 405) plus the
  ONE method carve-out `/status/query`, registered with `any()` because axum's
  `MethodFilter` cannot express `QUERY` -- the carve-out is route-scoped, so
  `QUERY` against any sibling path is still a 405.
  `guard_panel` runs every panel builder on `spawn_blocking` + `catch_unwind`,
  mapping a panic OR a join failure to an unavailable `Panel<T>` (never a
  500/crash). It also takes one `BuilderCapacity` permit (a `StatusState`-owned
  semaphore sized to `STATUS_MAX_INFLIGHT`) and MOVES it into the blocking
  closure, so the permit is released by the blocking work ending -- on return,
  on error, and (in unwind builds) on panic -- and NOT by a cancelled request's
  future or `JoinHandle` dropping; a closed semaphore degrades to an unavailable
  panel, never an unwrap (release is `panic = "abort"`). Its blocking half is
  `run_blocking_panel(permit, ..)`, which `/status/query` calls directly with
  the permit of its own one-permit `LedgerReadGate` (a `StatusState` field
  apart from `BuilderCapacity`), so a query read never holds a GET builder
  permit. The `/status` aggregate
  composes six REAL panel builders (health, config, doctor, accounts,
  attention, models; NOT usage, which is served at `/status/usage` only)
  SEQUENTIALLY (six awaits, no
  `tokio::join!`), so an admitted request holds at most ONE blocking builder at a
  time and `STATUS_MAX_INFLIGHT` names a single unit -- admitted requests AND
  concurrent blocking builders -- cancellation included: waiting on the builder
  permit cannot deadlock (no hold-and-wait edge), and a request arriving behind a
  detached builder is DELAYED, never shed. Latency is
  the SUM of the six builders rather than the max, deliberately accepted.
  The attention builder runs after the doctor builder and reads the Fail
  findings of the report it just made (`DoctorPanel::fail_findings`), with the
  `DoctorGather` marked around that gather (`doctor_gather_began` before
  `doctor::build_gathered`), so the aggregate runs one no-network doctor
  gather, not two; the models builder runs after it.
  Composed into `{panels:{health,config,doctor,accounts,attention,models}}` -- each an INDEPENDENT
  per-panel envelope with its OWN `schema_version` (each panel module's own
  `SCHEMA_VERSION` const -- `DOCTOR_SCHEMA_VERSION` for
  doctor)/`as_of`/availability, with NO outer envelope version
  (push-ready: a future push event is the same per-panel shape keyed by panel
  name). Reuses the same builders the per-panel endpoints call, so one panel's
  source failure OR panic renders only THAT panel unavailable and leaves
  siblings intact. Merged into the serve process by
  `server::build_axum_router`, behind the `server::status_gate` subtree-only
  middleware (`/v1/*` inherits none of it; with no token it carries its own
  `ingress_host_guard`) and, whenever
  `status_requires_auth` holds (tokens configured OR a non-loopback bind),
  beneath the same listener auth layer as `/v1/*` (the auth layer sits UNDER
  the host guard); token-less loopback keeps the zero-auth dev path
- `src/handlers/status/accounts.rs` -- `/status/accounts` (schema_version 2):
  each configured credential account with its account, provider entry, login
  label and `display_name`, its account-meter windows under the stale rule (kept windows
  flagged), its usage poll state (`off` when the poll is switched off), its
  sorted `pools`, its `subscription` billing flag and its `credential` row
  (`usable` / `unusable` / `parked` / `not_built`, the cause worded by the
  needs-attention builder's `credential_cause`, since / until, and a bare
  `fix` command or a `remediation` sentence); plus vendor pauses, refusal
  totals, `corrections_confirmed`, history counters, the poll and refresh
  drivers' health (`poll_driver` / `refresh_driver`), `poll_switched_off`
  (`[usage] poll` is off in the served config) and the top-level
  `placement` object (`accounts/placement.rs`). Memory-only, wire types owned
  here.
- `src/handlers/status/attention.rs` -- `/status/attention` (schema_version 1):
  the needs-attention list with its verdict, counts and doctor coverage.
  Gathers plain snapshots from one pinned router snapshot, both seat drivers'
  health, the refresh driver's current failures, the usage poll state, the
  request-row loss counters and a no-network doctor report's Fail findings,
  then runs the pure builder through `AttentionMemory`. `read_sources` takes
  the router snapshot and daemon facts under one `SampleTicket`;
  `AttentionState::doctor_gather_began` / `doctor_gather_ended` mark the
  doctor gather, and `build_with_doctor` takes the findings with that
  `DoctorGather`. Read-only. A
  route's circuit reads open from the trip until a request succeeds
  (`HalfOpenReady` and a probe in flight read as retrying), dated from
  `first_opened_elapsed`.
  `route_cause_keys(now_ms, targets, credentials)` (`pub(super)`, for the
  models panel) maps each route's `state_key` to the attention item key
  covering it, through the builder's `cause_key_for_route`.
- `src/handlers/status/attention_memory.rs` -- `AttentionMemory`, the
  per-daemon in-process memory behind the needs-attention list (recovered
  items, first-seen ages, request-row loss rises in `LossTrack`). Orders
  concurrent reads per source family: `sample_with` issues the `SampleTicket`,
  `doctor_gather_began` / `doctor_gather_ended` the `DoctorGather` marks, and
  `build_sampled` reconciles what `Reach` allows, rendering the rest through
  `Store::unchanged_view`. A `model_not_loaded` item is dropped, not shown
  recovered, while a model it names still fails under another item
  (`attention_superseded_tests.rs`). Ordering rules live in the module doc.
- `src/handlers/status/builder_probe.rs` -- test-only observation seam inside
  `guard_panel`, letting a test count and park blocking
  panel builders (the concurrency invariant is invisible from the wire, since
  a fan-out answers 200 on every panel too). `BuilderProbe` counts builders at
  three points -- `capacity_exhausted` (found the builder-capacity pool empty
  and waited, the positive signal a cancellation test asserts on), `submitted`
  (permit in hand, handed to `spawn_blocking`), `started` (running on a blocking
  worker) -- and parks each started builder on a condvar until `release`. Scoped
  per request task through the `BUILDER_PROBE` task-local so a probe test never
  parks another test's builder. Compiles to a zero-sized token + empty hooks
  outside `cfg(test)`
- `src/handlers/status/production_source.rs` -- test-only `production_source`,
  the shared cut used by every `/status` guard that `include_str!`s its own
  module and scans the PRODUCTION region for a forbidden call. Keys on the
  `mod tests {` opener rather than the first `#[cfg(test)]` (that attribute also
  decorates test-only items ABOVE the real module, so the old needle silently
  shrank a guard's scanned region while it stayed green) and ASSERTS the opener
  is unique, so a second test module forces the author to revisit the guard
  instead of halving its reach. Openers inside `//` comments are ignored. Used
  by the `mod.rs` panel guard and `field_verdict_log_tests.rs`. Its
  `#[should_panic]` test is the durable proof the ambiguity check fires
- `src/handlers/status/test_hooks.rs` -- DAEMON-scoped observation and
  failure-injection seams for the `/status` family, carried on `StatusState` and
  handed in at spawn. Two properties of the fidelity surface are invisible from a
  response and from the router's state alike -- WHICH builder emitted the shared
  INFO line and HOW MANY the request produced -- and a per-call argument cannot
  reach them, because the daemon's own handlers construct their `FidelityEmission`
  values. `FidelityObserver` is UNBOUNDED and multi-event for exactly that count:
  a one-shot silently drops a second send, so a daemon emitting twice per request
  would read as one. `fail_health_builder` panics the health builder BEFORE the
  emitter, which is the shape `guard_panel` really degrades, and is what lets the
  aggregate's health-failure fallback be exercised over a real request.
  `stall_query_read` parks every `/status/query` read on its blocking worker,
  holding the ledger-read gate, until its cancel flag or deadline fires, so a
  test observes a dropped request reaching the read. `doctor_gathers` counts
  the no-network doctor gathers the daemon ran, so a test sees the aggregate
  share one gather between the doctor and attention panels. `ReadHold`s park
  an attention read at fixed points around its doctor gather and sample (the
  doctor builder passes its two through `GatherHolds`), and
  `fail_next_doctor_gather` fails one gather.
  Per-daemon rather than process-global -- a test binary runs its cases
  concurrently, so a global slot is claimed by whichever daemon boots first
  (measured on the sibling router-swap seam: the global shape failed every case at
  once). `cfg(test)` only, so no deployment can tap its own status events or force
  a panel to degrade; absence from the release binary is checked by symbol scan
- `src/handlers/status/learned_seed.rs` -- `cfg(test)` fixtures for the served
  doctor and health tests: a one-model config and a router warmed from a seeded
  ledger through the serve bootstrap's own warm
- `src/handlers/status/panel_fixtures.rs` -- `cfg(test)` fully populated
  payloads: the shared fixture config, clock and route targets, `aggregate_json()`
  for `/status`, and the density walk (no empty array, no always-null key, beyond
  named exceptions) the sidecar runs over every panel fixture
- `src/handlers/status/usage/fixture.rs` -- `cfg(test)` `populated_usage()`: the
  usage envelope folded by the panel's own `assemble`
- `src/handlers/status/health/fixture.rs` -- `cfg(test)` `populated_health()`:
  every target eligibility state (an unusable seat with a login `fix` and an
  unusable API-key target with a `remediation`), pools, seat driver, learned
  rows and wire-check rows, through the panel's own mappers
- `src/handlers/status/config/fixture.rs` -- `cfg(test)` `populated_config()`:
  the fixture config's effective view priced by a refreshed and a shipped table,
  through the panel's `build_panel`
- `src/handlers/status/doctor/fixture.rs` -- `cfg(test)` `populated_doctor()`: a
  no-network report in the router's DTOs (never gathered: the gather probes the
  credential store) beside the panel's reachability mapper and live lane counters
- `src/handlers/status/accounts/placement.rs` -- the accounts panel's
  top-level `placement` wire object (rule, counters since start, per pool and
  upstream model seat rank / tier / score / reason), mapped from
  `Router::placement_status`
- `src/handlers/status/accounts/fixture.rs` -- `cfg(test)`
  `populated_accounts()`: every account the fixture config names with fresh,
  stale and absent readings, poll states, a vendor pause and nonzero counters,
  through the panel's own `build_from_sources`
- `src/handlers/status/ui_case_fixtures.rs` -- `cfg(test)` review cases for
  Now, Accounts and Models (empty, one seat, five-seat pool, paced pool with
  long seat names, logged out, key unusable, named seats (entries that do and
  do not end in their login label), failing poll, passthrough hop, dense; the
  paced and dense cases add a one-seat `standby` pool): a case config, a
  seeded ledger and daemon state, served as the
  aggregate and QUERY answers through the panels' own builders at any
  instant; the browser case tests and the loopback review server read them
- `src/handlers/status/ui_case_dense.rs` -- `cfg(test)` the dense review case's
  entries, state, transit tally, learned capabilities, offline doctor report
  and day of traffic
- `src/handlers/status/attention/fixture.rs` -- `cfg(test)`
  `populated_attention()` and its doctor-unavailable twin: two reads through
  the panel's own `AttentionState`, so the list carries a broken, degraded and
  recovered item, and both doctor coverage states
- `src/handlers/status/query/alias_steps.rs` -- `alias_shares`: an `alias`
  group's sent requests split over the top-level steps of the chain its wire-name
  label resolves to (`QueryPricer::alias_chain_steps`, the router's
  `resolve_alias_value` + `alias_steps` over the request's pinned config),
  from the group's `requests_by_model`; each served model counts at its first
  chain position, a nested alias step owns its expansion; remainders
  `off_chain` and `not_dispatched`, so with `not_sent_total` they sum to the
  group's `requests`; a label with no chain (or one nested past
  the depth bound) has `steps: []`
- `src/handlers/status/models.rs` -- `/status/models` (schema_version 3):
  one row per learned lane (`provider#upstream`) the live router dispatches
  to, with nicknames, account, live state (`ModelState::of` over the gate
  reading; `BreakerRetrying` for a lapsed window or a probe in flight),
  the attention item key that names its problem, learned refusals and
  capability cells resolved through `lane_cell` (each cell adds its
  `capability_label` `label`, learned `evidence` grade, `refusal_effect` token
  (`removed`, `changed`, `may_move`, or `due` for a re-test no request holds),
  `restricted` (`LaneCell::is_restricted`) and `ceiling` / `ceiling_usable`
  via `LearnedCeiling`), and changed-in-transit
  counts, plus the panel-level `learning_enabled` (the served
  `[capability] enabled`). Memory reads off one pinned router snapshot; no
  ledger, no doctor gather.
- `src/handlers/status/models/fixture.rs` -- `cfg(test)` `populated_models()`:
  the shared fixture targets as lanes, cells resolved over the shared config
  and a transit tally past its path cap
- `src/handlers/status/query/fixture.rs` -- `cfg(test)` `populated_query()`
  (grouped) and `populated_query_series()` (bucketed): a seeded ledger read
  through the route's `build_panel` and the facade's pricer
- `src/handlers/status/types.rs` -- `Panel<T>` envelope (snake_case
  `serde::Serialize`: `schema_version`/`as_of`/`data`/`unavailable`; one
  version rule for every panel: an added field or token does not bump it, a
  removed field or changed meaning does) with
  constructors enforcing available => `unavailable: None` and unavailable =>
  `data`/`as_of` `None`; `now_utc_rfc3339` (RFC3339-UTC `as_of` helper) and
  `utc_rfc3339(epoch_ms)` (same format over a caller-pinned Unix-ms instant,
  `epoch ms <n>` outside the calendar, for a panel deriving `as_of` and a
  relative age from ONE clock read);
  `vocabulary` const module -- the fixed snake_case tokens the wire DTOs reuse
  from the event surface (`state_key`/`capability_key`/`signal_tier`,
  provenance tokens `override`/`learned`, signal-tier
  tokens) plus the `unavailable` reason codes
  (`no_data`/`schema_mismatch`/`db_busy`/`db_unavailable`/`config_unavailable`/`doctor_unavailable`/`no_config_path`/`query_timeout`)
- `src/handlers/status/query.rs` -- `QUERY /status/query` (schema_version 10;
  at 10 the latency average, maximum and percentiles leave out the requests
  never sent; at 9 the `steps`, `off_chain` and `not_dispatched` of an `alias`
  group leave out the requests never sent; at 8 `errors` and `errors_by_class`
  leave out the requests never sent to a
  provider, counted in `not_sent_total`; at 7 `fallback_served` counts only requests that succeeded at a later chain
  position, a `seat` group's label follows the credential evidence recorded with
  each request, `cache_hit_pct` is over the requests that reported a cache read,
  and `cost_usd` is the estimate for configured-credential requests alone;
  carried from 6, every metric set carries the six nearest-rank percentiles
  `ttft_p50/p90/p99_ms` and `latency_p50/p90/p99_ms`, `missing_prices` and
  `cache_write_unknown_tokens`, and each `alias` group `steps` / `off_chain` /
  `not_dispatched`; every metric set also carries `equivalent_status`
  (`none`/`complete`/`partial`), added within 6, and `credential_sources`,
  added within 7, as was the `client` grouping),
  the grouped windowed aggregate. Three EXCLUSIVE regimes: 405 (method is not
  `QUERY`, guarded by the handler's first extractor), 400 (body outside the
  closed vocabulary -- `deny_unknown_fields` + closed `window`
  {today,week,month,last24h,last7d,all} / `group_by` (deserialized straight
  into the usage crate's `GroupDim`, so it is exactly that shared list) /
  `bucket` {hour,day} + optional
  alias/provider/model filters -- or over `MAX_BODY_BYTES` (8 KiB), or still arriving
  at the `BODY_READ_TIMEOUT` (1s) read deadline that stops a stalled send from
  parking a concurrency permit; all refused with the FIXED envelope
  `{"schema_version":10,"error":{"code":"invalid_query",...}}` that never echoes
  serde text or body bytes and never opens the ledger), and 200 for everything
  else including every data-source failure. Runs `routectl_usage::query` under
  `run_blocking_panel` (blocking worker + `catch_unwind`, per-request
  `open_readonly_fastfail`) holding the permit of `LedgerReadGate`, a
  one-permit semaphore taken WITHOUT waiting (a held gate answers `db_busy` at
  once) and released when the blocking read ends; priced through the
  facade's `QueryPricer` (ONE pinned config snapshot per request) and bounded by
  a `ReadLimit` of `QUERY_BUDGET_MS` fixed right after the body parse, before
  the gate and the worker queue. The request future holds `CancelOnDrop`, which
  sets the read's `CancelFlag` when it drops, so an abandoned read stops at its
  next check; a read already stopped when its worker starts answers
  `query_timeout` without opening the ledger, a fired limit sheds
  `query_timeout`, and open/query failures
  reuse the usage panel's shed-code mapping. Serializes the crate's
  `QueryResult` EXPLICITLY (`render`, not the `Json` responder, whose own
  failure arm would be a bare 500 outside the three regimes -- a render failure
  degrades to the unavailable panel instead), so the metric field names ARE the
  wire vocabulary (contracts sec 15), with absent `Option` metrics as explicit
  `null`; a `seat` grouping's groups also carry `account` / `provider_entry` /
  `login_label` / `display_name` from the pricer's `AccountIdentities`
  (`drop_shared_names` nulls a `display_name` that would read like another
  group), and an `alias` grouping's
  groups their chain step shares (`query/alias_steps.rs`) from the same pinned
  pricer; `with_price_keys` fills each missing price's `config_key` through
  `QueryPricer::price_config_key` (`None` for a model not under `[models]` or
  a label that names no rate). `QueryPayload` also carries `earliest_ms`, the
  ledger's earliest inference row from the epoch on whatever the window and
  filters (null for an empty ledger), probed by `read_panel` (which returns
  `Panel<QueryRead>`; `build_panel` is its `cfg(test)` result-only twin)
  before every read. A PRESENT `bucket` selects the series mode: the grid is resolved on the
  blocking worker via `commands::usage::resolve_bucket` (anchored on that same
  `earliest_ts_start` probe ONLY for `window: all`, whose epoch lower bound
  is re-anchored to the oldest in-window row's local midnight, clamped never to
  fall below that bound -- an identical row set, so groups/totals match the
  non-series path), then handed to the leaf as a plain
  `BucketSpec`; an all-time window over an empty ledger has no anchor and answers
  with an EMPTY series at the requested unit's width rather than an error.
  `parse_body` validates the body into a `ParsedQuery` before any zone load;
  `ParsedQuery::resolve(zone, now)` resolves its window on the blocking worker
  in that request's one `LocalZone::load`. `spec_from_body` (`cfg(test)`)
  chains the two so the dashboard's drift test validates the page's request
  shapes against THIS parser
- `src/handlers/status/router_view.rs` -- the read-only router facade that
  STRUCTURALLY enforces the `/status` read-only seam. `StatusRouterHandle`
  wraps the router `Arc<ArcSwap<Router>>` with a PRIVATE inner field; `view()`
  loads a snapshot into `StatusRouterView` (also private inner `Arc<Router>`)
  which exposes ONLY read methods -- `route_targets(now)`,
  `load_failures()` (each configured model the build left out, as a
  `LoadFailureSnapshot`), `request_limits(now)` (what each model's request
  limit did in the last five minutes),
  `pool_eligibility(now)` (live per-pool seat counts), `seat_fix(entry)` (the
  `SeatFix` that readmits a seat, derived from the served config),
  `learned_capabilities(now)` (each resident entry with its cell resolved
  through `lane_cell::resolve_entries` -> `ResolvedEntry`),
  `routed_lanes(now)` (each learned lane the router dispatches to with its
  capability cells, through `lane_cell::resolve_lanes` -> `ResolvedLane`, for
  the models panel), `learning_enabled()` (the served config's
  `[capability] enabled`), `wire_transit_snapshot()` (the per-lane changed-in-transit
  tally), `account_identities()` / `account_readings(now)` (the configured accounts
  and their account-meter readings), `account_pools()` (each account's sorted
  pool keys), `account_credentials(now)` -> `AccountCredential` (each built
  account's `CredentialState` with its cause, since / until and readmitting
  `fix` or `remediation`), `refresh_failures()` (each login whose renewal
  fails, pinned with the view, and whether it is retried by itself),
  `managed_accounts()` (the seats both background
  drivers work on), `account_subscriptions()` (the subscription billing flag
  per account), `placement_status(now)` (the pace rule's
  counters and seat ranking), `usage_poll_snapshot(state)`,
  `field_repair_counters()` (the live Stage-1
  rebuild/repair/acting counters, read for the field-verdict snapshot log --
  see `field_verdict_log.rs`), `lossy_repairs_by_lane()` and the
  budget-exhaustion and repairs-per-request reads (for the doctor
  panel), `fidelity_snapshot()` (the coherent fidelity read, a PURE
  router-side read -- see
  `routectl-router/src/router/fidelity_status.rs`), `wire_check_snapshot()`
  (the live wire check's counters and findings ring, read-only),
  `effective_view(refreshed, shipped)` (runs `derive_effective_view` against
  the pinned Router's config and the caller-pinned price tables, then
  `with_learned_fills` from the router's resident learned ceilings,
  INTERNALLY, so panels never touch raw `Config`), and
  `served_doctor_inputs(warm, prices)` (an OWNED
  `commands::doctor::ServedInputs`: the pinned Router's config, the price
  book the doctor pricing section pins, the resident
  learned snapshot and seed-clear markers with clock anchors taken after the
  read, the boot `WarmReport`, and the credential-parked and unusable seats
  read through the same non-mutating `status_targets` path `route_targets` uses; its fields are private to
  the doctor module), plus `StatusRouterHandle::pricer(Arc<PriceBook>)` ->
  `UnpinnedPricer`, whose `pin()` (on the blocking worker) yields
  `QueryPricer`, an OWNED `'static` pricing facade over one pinned router
  snapshot and one pinned `PriceSnapshot` (the book is read per pin, so a renamed-in `prices.json`
  prices the next query with no Router rebuild) whose pricing method costs an
  `AggRow` through `commands::usage::cost_for_row` (so `/status/query` and the
  CLI usage report price a row through one function, and a hot-swap or a new
  table mid-query cannot make two rows of one result price against different
  rate tables); `QueryPricer::price_config_key(model, dimension)` gives the dotted
  `[models]` pricing key for a missing price (`None` for a model the config
  does not name or a label with no rate), and `alias_chain_steps(wire)` the
  top-level chain steps a wire name resolves to (the router's
  `resolve_alias_value` + `alias_steps`), all from the same snapshot. `StatusState::pricer()` pairs
  it with the shared book. Rust module
  privacy makes the raw `Router` unreachable
  from the sibling panel modules -- a panel cannot obtain a `&Router`, call
  `.complete`/`.stream`/dispatch, or read `.config`; the `mod.rs`
  forbidden-token scan also covers this file with a facade-specific rule
- `src/handlers/status/daemon_meta.rs` -- read-only facade over the
  process-level daemon facts the config panel's source strip needs.
  `DaemonMeta` (built once at bind, `stamp_config_loaded()` called at
  bootstrap and by the reload coordinator after every successful config
  reload) holds the bound `listen_addr` plus an atomic last-load
  epoch-ms; `DaemonMetaHandle` keeps the `Arc` PRIVATE and exposes only
  `snapshot(now_ms) -> DaemonMetaSnapshot{listen_addr, version,
  config_loaded_age_ms}`, so a panel can read the facts but never reach the
  stamp writer. An unstamped load reports `None` (never an epoch sentinel)
  and a backwards clock step clamps the age to zero (never negative).
  `record_reload_failure(class)` keeps the last rejected reload beside the
  stamp; `stamp_config_loaded` clears it, so `DaemonMetaHandle::reload_failure`
  reports it only until a later load supersedes it. `DaemonMeta` also holds the
  refresh and usage poll drivers' `SeatDriverHealth` (`seat_driver_health()` /
  `usage_poll_driver_health()` hand the writer to each driver), the
  once-installed login store, read only as `renewal_failures()` (account ->
  `RenewalFailure`) by `router_view.rs`, and the
  once-installed `UsagePollState`; the handle reads the rest only as
  `seat_driver()` / `usage_poll_driver()` -> `SeatDriverHealthSnapshot` and
  `usage_poll_state()`
- `src/handlers/status/usage.rs` --
  `/status/usage?window=today|week|month|all` (default today), served at that
  route only (the `/status` aggregate carries no usage panel). Opens the
  ledger read-only PER REQUEST via `open_readonly_fastfail` inside
  `guard_panel`'s blocking worker, runs
  `aggregate`/`errors_by_class`/`window_observation` over the
  `window_bounds` window, and maps to the aggregates-only `UsagePanel` DTO
  (schema_version 9: 7 dropped the `would_trim` block, 8 the per-seat `quota`
  list, which `/status/accounts` now covers, 9 moved the requests never sent
  out of `errors` into `not_sent_total`; per-`(alias,provider,model,upstream)` rollups, each with
  the both-era `cache_write_tokens` / `cache_write_present`, + windowed
  totals + the window's `observation`
  block with its walk counts; per-group and totals
  `errors_by_class` failure-class breakdown, `client_disconnect_total` +
  `cancelled_total` + `not_sent_total` +
  reporting-only `cache_read_present` denominator; NEVER request
  rows/ids/bodies/prompts). The ledger reads group at a FINER grain than the
  panel reports (they carry each row's persisted `provider_kind` so cost is
  era-resolvable, and its `seat`), so `assemble` coalesces the era and seat
  partitions -- metrics and error-class maps alike -- back to the documented
  `(alias,provider,model,upstream)` grain before emitting, leaving the panel's
  group cardinality and wire shape unchanged. Ledger-open/query failures classify to the shed
  codes `no_data`/`schema_mismatch`/`db_busy`/`db_unavailable` (busy/lock read
  from the `rusqlite` error code) through `open_error_code` /
  `query_error_code`, both `pub(super)` and shared with `/status/query` so the
  two ledger-backed surfaces classify one failure identically;
  `query_error_code` also owns the `query_timeout` arm
  (`QueryError::Interrupted`). `build_panel` anchors ONE `USAGE_BUDGET_MS`
  deadline inside the blocking closure and `collect` installs a single
  `DeadlineGuard` on the per-request connection, so all three reads share one
  budget and an overrun sheds `query_timeout` instead of starving a worker
- `src/handlers/status/health.rs` -- `/status/health` (schema_version 10).
  Snapshots the router through the read-only facade ONCE (`router.view()`) and
  reads `route_targets`, `pool_eligibility` + `learned_capabilities` from that
  single view, mapping to `HealthPanel` (per-target
  `state_key`/`learned_lane`/`nickname`/`provider_name`/`upstream`/`seat_label`/`account`/`circuit`/`rpm_available`/`half_open_probe_in_flight`/`open_since_ms`/`last_outcome`/`last_outcome_at_ms`/`park_reason`/`parked_until_ms`
  and an `eligibility` object `{reason, cause, since_ms, fix, remediation}`
  (from `seat_fix`, only for `credential_unusable`: `fix` the copyable
  `SeatFix::bare_command`, `remediation` the `SeatFix::correction` sentence,
  never both); `pools` rows
  `{pool, configured, eligible, by_reason}`; `seat_driver` and
  `usage_poll_driver` rows from the daemon's two `SeatDriverHealth`s;
  per-target `login_label`;
  + learned rows keyed by lane, joined to targets on `learned_lane`
  `state_key`/`capability_key`/`verdict`/`signal_tier`/`observations`/`phase`/`source`/`last_seen_ms`/`action`/`layer`/`overrode_layer`/`age_ms`/`expires_at_ms`/`value`/`ceiling`/`ceiling_usable`,
  each resolved through `lane_cell::{ResolvedEntry, LearnedCeiling, lapse_deadline_ms}`
  (epoch-ms of the last observation from the single pinned snapshot clock,
  future-dated clamps to a zero age), where the `verdict` token -- `verified`
  vs `broken` from the core `Verdict` -- distinguishes a VerifiedWorking
  positive from a learned negative that merely carries `phase=f3`).
  `CircuitPhase` -> snake_case strings are owned here (not a `Serialize`
  derive on the router enum), `LastOutcome` through the core
  `LastOutcome::wire_token`; `eligibility_reading` (`pub(super)`) is the
  typed `{reason, cause, since_ms}` reading the models panel shares;
  `open_since_ms`/`last_outcome_at_ms` are epoch-ms converted from the gate's
  monotonic elapsed ages (`None` == closed/never-seen, never a 0/epoch
  sentinel); `park_reason`/`parked_until_ms` come off the gate's credential
  park (reason token and epoch-ms lapse, both null when unparked);
  `last_outcome` renders the derived `circuit_open` when the phase
  is open, else the stored outcome token; `feature_key` is renamed to the
  contract token `capability_key`. Adds the `wire_check` section (see
  `wire_check_rows.rs`) from the same view. No dial, no mutation. Also calls the
  `log_field_verdict_snapshot` once per build -- the response data and the INFO
  snapshot are separate reads from one pinned Router/config generation, not an
  atomic live-state snapshot: each may observe a different canary or counter
  instant while both sit on the same config generation. What they share is the
  pinned view's Router arc, so neither can cross a config-reload boundary
- `src/handlers/status/field_verdict_log.rs` -- the single EMITTER of the
  fidelity INFO line, called from both `health.rs` and `doctor.rs` so a field
  repair, a pre-flight rewrite, or a durably purged verdict
  stays observable at INFO without a response-body change (a routectl key in the
  flattened extras would itself be a fidelity leak, so the floor is satisfied
  operator-side -- and at INFO rather than the 60s DEBUG metrics snapshot, which
  is not readable at a live log level). `log_field_verdict_snapshot(view,
  writer_degraded, emission, gate)` reads `view.fidelity_snapshot()` -- ONE
  coherent router read -- then emits one aggregated INFO,
  `"envelope field verdict snapshot"`, carrying: every `FieldRepairCounters`
  counter -- the metrics totals, BOTH halves of the wrong-repair alarm
  (`rc_field_outstanding_unconfirmed_total`, current, and
  `rc_field_disproved_requests_total`, lifetime-monotonic),
  `rc_field_preflight_actions_total`, `rc_field_preflight_lossy_drops_total`,
  `rc_parser_unlocalized_total`, `rc_field_named_no_row_total`, and the
  repair-chain and budget-exhaustion totals --
  `rc_acting_field_verdicts{,_total}`, the per-verdict
  `rc_field_verdict_rows{,_total,_omitted}`, the per-lane
  `rc_field_repair_lossy_by_lane` (with `_lanes_total` / `_lanes_omitted`),
  the budget-exhaustion rows and repairs-per-request histogram,
  the process-global
  `rc_usage_writer_degraded`, and the
  probe scheduler's `rc_probe_*` state (including the probe-health
  `rc_probe_clear_persistence_failures_total` and `rc_probe_oldest_due_ms`). ONE line because the facts are only
  interpretable together (a confirmation count without its required quorum
  cannot be read as sufficient or short). `writer_degraded` is passed IN rather
  than read here, because it is a counter read on the facade the caller holds.
  AT MOST ONE LINE PER REQUEST, and only when due: the daemon-scoped
  `FidelityGate` (held on `StatusState`) admits a line when its fingerprint --
  every field except the clock-derived `rc_probe_next_retry_ms` and
  `rc_probe_oldest_due_ms` -- differs from the
  last admitted one, or `SNAPSHOT_HEARTBEAT` (1h) has passed since it, checked
  and set under one lock; an unchanged snapshot stays silent across polls. Not
  per panel build either: the `/status` aggregate builds
  both fidelity-carrying panels and shares ONE request-scoped CLAIM between them --
  each attempts it, the first to reach the logger wins. A claim rather than a
  pre-assigned emitter because each panel builds through `guard_panel`, which degrades
  a failing source to an unavailable panel that never reaches its logger: with an
  assigned emitter, a failing health panel took the whole line down for that request.
  The no-config doctor branch emits too -- the floor is about the router, not the
  report. Suppression is log-only, so
  every panel's data is built in full. The sidecar pins each counter field
  to the counter it is NAMED for on the captured event, with every counter seeded to
  a distinct value so a swap between two fields cannot pass. Log-only: the router
  and writer-health inputs are read, never written; the one state it touches is the
  daemon-scoped `FidelityGate` mark. The observer event is built
  ONLY inside a `cfg(test)` helper (`emit_observer_event`), and the gate is about COST
  rather than tidiness: the event owns a cloned `FidelitySnapshot`, whose verdict and
  acting vectors grow with the (target, field) identities a deployment has learned --
  traffic-driven and unbounded -- so constructing it in the emitter body made every
  status poll of every daemon deep-copy that structure for a consumer no release build
  has, on a surface polled every few seconds. Two observers read it, and neither can
  answer the other's question: a per-call `EventObserver` installed on the
  `FidelityEmission` (unit tests read the exact event without a process-global
  subscriber) and a DAEMON-scoped multi-event observer carried on `StatusState`
  (`handlers::status::test_hooks`), which is what lets an assembled-daemon test COUNT
  the events a real endpoint request emitted -- the per-call slot cannot, because the
  daemon's own handlers construct their own emissions. A source guard in the sidecar
  pins the allocation to the gated region, with a positive control proving it is
  locating a real construction rather than matching nothing
- `src/handlers/status/fidelity_log.rs` -- the RENDERING under that emitter:
  `rendered_verdicts` flattens each verdict DTO to tokens, counts,
  and booleans; `rendered_lossy_lanes` / `rendered_exhausted_lanes` bound the
  per-lane rows. Split from the emitter because the judgement lives here -- several
  DTO fields are `Option`s whose absent case is a real operator-facing state
  rather than missing data, and each gets its own literal: `unknown` for a
  transform class this build's table does not carry (and for the quorum only a
  class can have), `none` for an unblocked verdict and for a canary that has NEVER
  settled (distinct from `inconclusive`). A test pins
  that no real token collides with any of those literals. The rows are also
  BOUNDED here, under one shared `MAX_RENDERED_ROWS` code constant: the row count
  grows with what a deployment has learned while the line is re-emitted on every
  change, so
  `Bounded { rows, total, omitted }` carries the real total and the dropped count
  alongside the rows -- a truncated line says how much it hides rather than
  presenting a subset as complete
- `src/handlers/status/wire_check_rows.rs` -- the health panel's additive
  `wire_check` section, projected from `Router::wire_check_snapshot` through
  the facade: `window_secs`, loss rows per (lane, path_class), loss findings
  by path (lane, leg, path, path_class, ts) from the findings ring, and check
  rows per (lane, outcome) last seen inside the window, unrepaired-rejection rows
  (lane, leg, path, field_repair_outcome, provenance, ts) from the findings ring, and
  local-refusal rows per (lane, reason). Closed labels, sanitized paths and
  counts only
- `src/handlers/status/problems.rs` -- `/status/problems` (schema_version 1), not
  in the aggregate: `ProblemsView`, the read-only side of
  `server::problems::ProblemStore`, and its rows. `problems_fixture_tests.rs`
  is its `cfg(test)` `fixture` module (`populated_panel()`, `empty_panel()`),
  made by the real store and panel for the page's tests
- `src/handlers/status/usage_health.rs` -- `UsageHealthView`, a counters-only
  facade over the usage writer's shared `Arc<UsageCounters>`, with three reads:
  `writer_degraded()` (latching, derived from the monotonic write-error count --
  it over-reports a recovered writer rather than under-reporting a live fault)
  feeding the fidelity line's `rc_usage_writer_degraded`, and
  `capability_writes()` -> `CapabilityWriteCounters` (the three
  capability-persistence failure counters, reported apart rather than summed)
  for the doctor panel, and `ledger_health()` -> `LedgerHealth` (the
  request-row loss counters), and `account_reading_history()` ->
  `AccountReadingHistory` (the five reading-history counters, for
  `/status/accounts`). Also `window_observation` -> `WindowObservation`,
  a window's ledger observation totals judged complete or not against those
  counters (read by the usage and doctor panels). A facade rather than the writer's producer handle:
  `StatusState`'s contract is that it carries no handle that could enqueue rows,
  and a lexical guard in `mod.rs` refuses that type's name in every status source
- `src/handlers/status/config.rs` -- `/status/config`. Renders the
  provenance-annotated EFFECTIVE (live, in-effect) config view: snapshots the
  router through the read-only facade (the config generation the daemon
  accepted at the last boot / reload, read from memory, never re-read from
  disk per request) and derives the view via
  `view.effective_view(refreshed, shipped) -> EffectiveView` against the
  shared price book's current table and the shipped table, read on the
  blocking worker. Maps to a purpose-built `ConfigPanel` DTO
  (`SCHEMA_VERSION` 7; model cells carrying the model facts -- context
  window, fill and per-field prices with sources, each field named by its
  `PriceDimension::config_key` so an extra priced write lifetime reads
  `cache_write_per_mtok.<duration>`; class-policy cells with
  kebab class + `config`/`baked-default` source + `debits_breaker` read from
  the router's public `class_debits` so the transient-health set is never
  restated on the wire; capability cells with
  `route-away`/`force-supported` verdict + `override` provenance (the only
  config-derived source) reusing the shared vocabulary; `aliases` carrying each alias's
  ORDERED fallback chain; `providers` carrying one routing-shape row per
  `[providers.X]` -- `provider_id`/`provider_kind`/`format`/`endpoint_origin`
  (the derivation's ORIGIN reduction, never widened here; `null` for a cloud
  entry)/`cloud` (name plus a canonical region)/`credential_ref_scheme` (the
  closed `CredentialRef` scheme label)/`auth_token`/`rpm_limit`, the last serialized WITHOUT
  `skip_serializing_if` so an explicit `0` (immediately rate-limited) stays
  distinct from an explicit `null` (not set on this entry) and from an absent field;
  `pools` carrying one `PoolWire` per `[pools.X]` block in pool-key order --
  `pool`/`seat_selection` (config spelling)/`members`, each member a
  `PoolMemberWire` `entry`/`account`/`login_label`/`display_name` in configured
  order; a
  `source` strip with
  `config_path`/`loaded_age_ms`/`alias_count`/`provider_count`/`listen_addr`/`version`,
  counts from the same effective view and daemon facts from the
  `daemon_meta` facade) plus the activation inventory
  (`activation.load_full()` once, each `ActivationEntry` mapped to
  provider_id/provider_kind/status/reason/referenced_by_aliases). Raw `Config`
  is NEVER imported or serialized (the forbidden-import seam test enforces
  it). A build failure collapses to the `config_unavailable` code through
  `guard_panel` -- no path/value reaches the wire
- `src/handlers/status/config_tests.rs` -- `#[path]` sidecar coverage of the
  config panel, including the guard that scans the whole of `config.rs` for
  `build`'s daemon-stamp-before-router-view read order
- `src/handlers/status/doctor.rs` -- `/status/doctor`, strictly NO network.
  Runs only the no-network doctor sections via
  `commands::doctor::gather_context_no_network(config_path,
  GatherSources::Served(..), &legacy_dirs)` (inputs from the facade's
  `served_doctor_inputs(*state.warm_report(), prices)`, so a poll parses no
  config and replays no ledger; `legacy_dirs` are the old
  folders `StatusState` carries) +
  `build_report_no_network(&ctx)` (never
  `gather_probe_results`/`section_probe`); the inputs are pinned on the async
  side into `PinnedGather` and the gather runs
  under `guard_panel`'s `spawn_blocking` via `Handle::current().block_on`.
  `DoctorPanel::fail_findings` / `fail_findings(report)` hand the report's Fail
  findings to the aggregate's attention builder, and `report_fail_findings`
  builds them alone (no panel, no fidelity line) for `/status/attention`.
  Given a `GatherBegan`, `report_fail_findings` and `build_gathered` mark the
  gather ended once the report is built and return its `DoctorGather`
  (`split_gather` separates it from the panel).
  The synchronous fold from the gathered report plus the pinned router
  snapshot into `DoctorPanel` -- including the shared
  `field_verdict_log::log_field_verdict_snapshot` call -- is split into
  `build_panel_data(report, view, ...)`, called once the gather resolves, so
  the log wiring is testable without going through `spawn_blocking`. Embeds
  the resulting `DoctorReport` (its own `schema_version`, reused
  verbatim; the panel re-exports it as `DOCTOR_SCHEMA_VERSION`),
  a reachability summary DERIVED from one live `route_targets(...)` read of
  each target's last settled outcome (`ok` -> `reachable`, none-yet ->
  `unknown`, any failure family / gate refusal -> `degraded`) -- never a
  re-dial -- and `capability_writes`, the three live capability-persistence
  failure counters (`capability_events_dropped_full` / `write_errors` /
  `capability_writer_unavailable`) read once through
  `UsageHealthView::capability_writes`, `lossy_repairs_by_lane` (the
  facade's per-lane lossy field-repair rows), and the budget-exhaustion and
  repairs-per-request rows, plus `ledger_health` and today's `observation`
  block (the block alone is omitted when the ledger cannot be read). Config-load errors are already redacted inside the gather (no
  second copy). `config_path: None` -> `no_config_path` unavailable; a gather
  failure -> `doctor_unavailable`
- `src/handlers/status/doctor_tests.rs` -- `#[path]` sidecar coverage of the
  doctor panel, including the guard that scans the whole of `doctor.rs` for a
  probe-dial call
- `src/handlers/status/page.rs` -- the embedded dashboard page. ASSEMBLES the
  document at COMPILE time from its authoring sources (`include_str!` --
  `dashboard.html` markup + the `STYLE_PARTS` style sources + the
  `SCRIPT_PARTS` script sources, each concatenated in declaration order) by
  splicing the
  style and script bodies into the markup's two `@@DASHBOARD_*@@` slots as one
  inline `<style>` + one inline `<script>`; the join is `const fn` work over
  byte arrays (`PARTS` is a list of fragment GROUPS, so a multi-file script
  body splices in as one run), so the served `PAGE: &str` is still static bytes
  and the split is authoring-only (the house `include_str!` pattern -- no
  `ServeDir`/`rust-embed`). A missing or duplicated slot is a compile-time
  panic. Guard tests scan `tests::script()` -- the whole concatenation, never
  one part. `page_router() -> Router<()>` serves the single self-contained
  document at `GET /` with a `Cache-Control: no-store` header, stateless and
  static-bytes-only (structurally read-only; covered by the `mod.rs`
  forbidden-import scan + its own GET-only 405 assertion). Merged into the
  serve process under the SAME `status_gate::host_guard` and the SAME
  conditional listener auth gate (applied whenever `status_requires_auth`
  holds -- tokens configured OR a non-loopback bind) as the JSON, but
  deliberately OFF the JSON `apply_overload_layers` shed budget: a zero-I/O
  `&'static str` response cannot stall/hold a permit, so an overload sheds
  status DATA while the operator's incident window (the shell) still loads.
  Guard tests, all reading the sources with comments stripped so prose
  cannot read as code: (1) the mutation scan -- a deny-list of mutating verbs
  in every spelling (quoted/unquoted/computed/form-attribute) plus form
  affordances and a `/status`-only path allowlist, AND a positive scan
  asserting the set of `method:` values the script sets is a subset of
  `{"query"}` (fails closed on a verb nobody deny-listed); (2) the
  `EXPECTED` schema-version map pinned to the panel `SCHEMA_VERSION` consts
  (`pub` on health/config/accounts/attention/models/problems, `DOCTOR_SCHEMA_VERSION` on doctor,
  `query::SCHEMA_VERSION`) so client render-target and server wire versions
  cannot drift; (3) `QUERY_METRICS` + `QUERY_TOKENS` field names asserted to be
  fields of a serde-serialized `QueryMetrics` (derived, not a second hardcoded
  list) and the COMPLETE `QUERY_SHAPES` request vocabulary -- every selectable
  window x every group_by x each series mode, checked for completeness and
  duplicate-freedom -- validated through the route's own
  `query::spec_from_body`; (4) self-containment of the ASSEMBLED page -- every
  `src`/`href` attribute (case-insensitive, whitespace tolerated around `=`)
  must be an inline `data:` URI and no CSS
  `url(...)`/`@import` may appear, so the artifact still renders offline;
  (5) no two script parts declare the same top-level name -- the parts share ONE
  function scope, so a collision silently makes the later declaration win for
  every caller of both, which strands one tab on its `invalid_payload` card with
  a healthy transport; the brace-depth scan behind it recognizes every top-level
  declaration form (`function`, `async`, generator, and `var`/`let`/`const` with
  any number of declarators) and PANICS on one it cannot classify, with (6) a
  per-form recognition test that feeds each form in twice and asserts the
  collision is reported; (7) the four `/status/query` reads own SEPARATE
  source records registered once in `QUERY_SOURCE_DEFS`, with `QUERY_SOURCES`,
  `SOURCE_PANEL`, `FETCH_SOURCES`, `ALL_SOURCES` and `shapeFor` asserted to be
  derived from it (no hand-written membership list), every registered read
  resolving to a declared `QUERY_SHAPES` entry, the views naming different
  query sources in `VIEWS`, and the
  transport wiring (`querySourceFor` arms, `queryRound` resolution,
  `applyQueryOutcome` writing only its `source` parameter) asserted from the
  extracted function bodies; (8) every `queryRound()` nudge in `runRound` sits
  under an `if` requiring `!queryInFlight()`; (9) `BUSY_CODE` is the
  server's `db_busy`, `BUSY_LIMIT_MS` outlasts `QUERY_BUDGET_MS` plus one
  `BUSY_STEADY_RETRY_MS`, and the `BUSY_RETRY_MS` steps leave room for a steady
  one inside that limit.
  Four more `include!`d test modules read the sources: `page::tests::style`
  (`page_style_tests.rs`: every color token has a light value and no rule
  paints a raw color, no size / space / radius literal and no literal
  duration outside the tokens, the four-step type scale, monospace only on
  the `MONOSPACE_SELECTORS` allow-list, series-hue and contrast floors) and
  `page::tests::view_contract` (`page_view_contract_tests.rs`: builders
  attach no listeners and write `data-action` only through `setAction`,
  every marked action has a handler, table ids unique literals, row and
  list-item ids from their own key, no locale clock call, only the pick
  writes `#pick-announce`, Models drawn as a `listPane` with the pick kept
  out of the address), `page::tests::problems_words`
  (`page_problems_tests.rs`: the report's fields are those of the bug form,
  every class of lost content has words, the script names one outside address),
  and `page::tests::name_lists`
  (`page_name_lists_tests.rs`: the page's attention-kind and doctor-name
  lists welded to `AttentionKind` and the doctor's finding producers)
- `src/handlers/status/dashboard.html` -- dashboard MARKUP only: the sticky
  top bar (`#topbar`) holding the verdict strip (state dot + one
  plain-language sentence + a not-current note with its time and reason + a
  link to the view showing its cause; carries no cost figure by design) and
  the tabs row (`#tabrow`: the six-tab bar, Now default, then Accounts /
  Traffic / Models / Config / Doctor, in VIEWS order, then the view controls
  `#viewctl` at the line's right end at every width: poll indicator, which
  reports the as_of AGE of the active tab's data, Refresh, the `#range-slot`
  request count, and the `#range-trigger` button opening the `#windowsel`
  range popover, with its covered-span description as screen-reader text),
  the `#pick-announce` live region a list pick writes, the banner (the
  stopped-polling state only), and one identical pane shell per view
  (`status-<view>` + `body-<view>`, the status line reporting only a
  NOT-current source, never a usage query), and outside the views the `#hint` popover
  `dash_90_chrome.js` places and the `#report` dialog `dash_85_report.js`
  fills. Never served alone; carries no `<link>`/`<script src>`
- `src/handlers/status/dash_base.css` -- dashboard STYLE part 1 of 5: the
  design system and page chrome. One token set (dark primary, light re-valued
  under `prefers-color-scheme`): colors, the four-step type scale
  (`--fs-small` / `--fs-base` / `--fs-section` / `--fs-title`), spacing
  (`--sp-*`), radii (`--r-*`), motion durations (`--dur-*`) and layout
  dimensions (`--col-*` column widths, `--meter-cols` / `--meter-cols-cell`
  for the usage meter, `--row-min`, `--topbar-h`, and the tabs row's
  spacing `--tab-grow` / `--tab-pad-x` / `--tab-gap` / `--poll-room`, which
  grows smoothly with the window's width past 45rem); no rule carries a size,
  space, radius or duration literal outside them. System sans for UI, mono
  only for identifiers, one accent plus series hues, semantic
  green/amber/red reserved for good/degraded/broken. Also the sticky top bar,
  the verdict strip (its not-current note and view link), the tabs row with
  its view controls (the fixed-width range slot and range button, the range
  popover and its windowless dimming, the poll label that shortens first,
  the tab strip's faded overflow edges), the dimming of a stale section around
  its own words (`.stale-note`, `.busy-msg`), and `.cfg-name`, the monospace for
  a config name inside sans text
- `src/handlers/status/dash_components.css` -- dashboard STYLE part 2 of 5: the
  shared component vocabulary. Tables that scroll inside their card
  (`.tablewrap`) so the page never scrolls sideways from 720px up, sortable
  headers (`.sort-btn` reserves `--sort-mark-room` for its mark inside its own
  padding, after a text label and before a numeric `th.num` one, so a header
  never changes width and a numeric label ends on its figures' edge; a
  numeric header's mark stands `--sort-mark-gap` before the start of the
  label's text), the metric hints (`.hint-label`, `.focus-hint`),
  cards, badges, the `.tok` value-domain token families (mirrored by the label
  maps in `dash_10_format.js` -- a new token is a paired edit in both),
  figures, notes, the usage meter Now and Accounts share (`.meters` /
  `.meter`, one grid on `--meter-cols`), and the Now view's needs-attention
  list and accounts-at-a-glance grid
- `src/handlers/status/dash_list_pane.css` -- dashboard STYLE part 3 of 5:
  the list beside one detail pane (`.lp`, drawn by `dash_52_list_pane.js`):
  the list in a `--col-list` column and the picked item's pane beside it,
  held under the top bar on a wide window; below 56em (so at large text too)
  the pane stacks under the list, and a held pane (`.lp-detail--held`) is
  not displayed. The picked item is marked by its surface and a start bar
- `src/handlers/status/dash_tabs.css` -- dashboard STYLE part 4 of 5: the
  per-tab layouts, the Models list items and lane blocks, and the Accounts
  view's per-pool tables (one column template every table shares) and driver
  cards last. Cascade order is load-bearing and is the `STYLE_PARTS`
  declaration order, so these rules may lean on the component
  vocabulary above
- `src/handlers/status/dash_problems.css` -- dashboard STYLE part 5 of 5: the
  Doctor view's problem list and known limits, and the report dialog
- `src/handlers/status/dash_00_state.js` -- dashboard SCRIPT part 1 of 20: the
  client's shared state. `EXPECTED` (per-source wire versions), the eleven DATA
  SOURCES -- `health`/`config`/`doctor`/`attention`/`accounts`/`models` off the
  GET `/status` aggregate (`GET_SOURCES`), `problems` off a GET of its own
  (`PROBLEMS_SOURCE`), plus the four QUERY reads registered
  once in `QUERY_SOURCE_DEFS` (`query`, Traffic's series-less read at the
  group-by grain; `query_series`, Now's bucketed read; `query_seats`, the
  Accounts view's per-seat read; `query_models`, the Models view's seven-day
  per-model read, `scoped: false`), from which `QUERY_SOURCES`, `ALL_SOURCES`
  and `SOURCE_PANEL` (every QUERY read validates against the query wire
  version through `expectedVersion`) are derived -- each with an independent
  state record
  (`loading|live|empty|unavailable|incompatible|invalid_payload|stale|dead`)
  carrying its own `liveAt`, the `WINDOWS` vocabulary (first = default), the cadence and
  budget constants (`BASE_MS`, the shared `BACKOFF_STEPS_MS` ladder,
  `TIMEOUT_MS` = 3500, `QUERY_TIMEOUT_MS` = 12000 -- see
  `server::status_gate` for the coupled-timing derivation), the selection
  state (window / group-by / provider scope / active view; the model scope and
  sort live in `dash_90_chrome.js`), the per-list picked item (`picked`,
  read and written through `getPicked` / `setPicked` in `dash_40_render.js`,
  never in the address), `SOURCES`,
  `RENDER_FAULTS`, `setSource`, and `effectiveState`
- `src/handlers/status/dash_05_idiomorph.js` -- dashboard SCRIPT part 2 of 20:
  the vendored idiomorph v0.8.0 `dist/idiomorph.js` (0BSD), byte-for-byte
  upstream, sha256
  `4cda2ad0d39c630100957eeb5ec3115f84d57351c6c313579d2441cf48e9880d` (pinned
  by `page::tests::morph`). Declares one name, `Idiomorph`; page code reaches
  it only through `morphPanel` in `dash_40_render.js`, which takes a DOM node
  and never markup, and updates every pane body in place
- `src/handlers/status/dash_10_format.js` -- dashboard SCRIPT part 3 of 20:
  number and time humanizers matched to the CLI's usage formatters
  (`humanCount` mirrors `human_count`, percent / timestamp / relative-age /
  duration text, `cacheHitText` mirroring `cache_hit_text`) plus
  `windowResetText` (a usage window's reset as local weekday and time, then
  the span to it), `clockText` / `hourMinute` (an instant as 24-hour HH:MM
  on the browser's clock, led by the weekday, and the date from six days
  apart; the page writes no locale clock time), `windowLabel` /
  `windowLengthText` (a usage window named by its reported length, then its
  vendor scope, as Now and Accounts both name it), `groupedDigits` (a token
  count with comma digit groups, as the CLI capability grid writes it),
  `WINDOW_SPAN`, `WINDOW_COVERS` (what each range
  covers, each range button's title) and the `LABELS` token vocabulary with
  `labelFor`/`labelCell`, so a wire token renders as plain-language text in
  exactly one place
- `src/handlers/status/dash_20_query_vocab.js` -- dashboard SCRIPT part 4 of
  20: the payload field vocabulary. `QUERY_METRICS` / `QUERY_NULLABLE_METRICS`
  / `QUERY_TOKENS` name the `/status/query` metrics the page takes (the nullable
  list equals the DTO's `Option` members among them; `QUERY_TOKENS` carries
  `cost_status` and `equivalent_status` verbatim), with
  `QUERY_MISSING_PRICE_LISTS` / `QUERY_COUNT_MAPS`, `QUERY_SOURCE_MAPS` /
  `SOURCE_AMOUNTS` (`credential_sources` and its amount), `CREDENTIAL_SOURCES`
  (each source token and its name), `SEAT_GROUP_NULLABLE_TEXT` (a seat group's
  `display_name`) and the alias-group vocabulary (`ALIAS_GROUP_LISTS` /
  `ALIAS_GROUP_COUNTS` / `ALIAS_STEP_TEXT` / `ALIAS_STEP_COUNTS`);
  `GROUP_BYS` is the one `[token, picker label]` grouping list the URL codec,
  transport and Traffic picker read, and `UNATTRIBUTED_LABEL` the server's
  no-value label. `AGGREGATE_FIELDS` / `HEALTH_FIELDS` / `CONFIG_FIELDS` /
  `DOCTOR_FIELDS` / `ATTENTION_FIELDS` / `ACCOUNTS_FIELDS` / `MODELS_FIELDS` /
  `PROBLEMS_FIELDS` declare every key the page reads from the aggregate envelope and each GET
  panel;
  `page::tests::payload_keys` pins each list to the keys the real
  DTOs serialize and every member read in the script to the declared union.
  `isQueryShape` validates a query payload in full (groups, totals, series
  buckets, count maps, source maps, missing prices, a seat group's name, and an
  alias group's steps all or none; a missing or non-numeric required metric is `invalid_payload`, never
  a zero) before `QueryAdapter`/`queryViewOf` adapt it without coercion.
  `QUERY_SHAPES` is the COMPLETE request vocabulary -- every selectable window
  x every group_by (seat included) x each series mode -- as strict JSON the
  Rust guard feeds to the server's own parser
- `src/handlers/status/dash_30_transport.js` -- dashboard SCRIPT part 5 of 20:
  every fetch on the page. `safeRequest` is the SOLE fetch call site and the
  shared outcome classifier (`ok`/`overloaded`/`forbidden`/`rejected`/
  `timeout`/`network`). Every independently fetched source (the aggregate GET,
  the problem list and each QUERY read, `FETCH_SOURCES`) takes a source-local ticket
  (`issueFetchTicket`: an epoch plus the normalized request key) and applies an
  answer only while
  `fetchTicketIsCurrent`; `invalidateEveryFetch` aborts every controller on
  terminal mode. `queryStatus` issues `method:'QUERY'` single-flight under the
  `QUERY_TIMEOUT_MS` abort on backoff state separate from the GET loop's (403
  terminal, 400/405 incompatible until the input changes, 503/network/timeout
  and the 200-borne `QUERY_RETRY_CODES` on the shared ladder). A `db_busy`
  answer goes to `retryBusy` first: `BUSY_RETRY_MS` with nothing changed on
  screen, then every `BUSY_STEADY_RETRY_MS` with kept figures marked stale,
  until `BUSY_LIMIT_MS` after the first one; past it the answer is shown and
  takes the ladder. `holdQueryRead` / `dropQueryRead` own the one in-flight
  QUERY. `queryKeysBySource` /
  `resetMovedQuerySources` reset only the query sources whose request key a
  selection change moved, whichever view is active, and
  `markQuerySourcesTransport` marks stale, when the aggregate round fails, the
  query sources holding a rendered payload or issued by the active view (one
  no view has asked for yet stays loading, one whose own request is out or
  whose database is busy is left alone). The per-seat source always asks
  for the series-less seat shape. `shapeFor` / `isScopedSource` resolve a read
  through its `QUERY_SOURCE_DEFS` entry; a scoped read's body carries the
  `provider` and `model` scope, an unscoped one neither.
  Also the aggregate round (`runRound`/`tick`/`scheduleNext`), the manual
  refresh (`kickRefresh`, which also asks a database shown as busy at once,
  `askBusyDatabase`), and `problemsRound`: `/status/problems`, read after
  an aggregate round and when its view opens, only while the open view lists
  it, on a backoff of its own
- `src/handlers/status/dash_40_render.js` -- dashboard SCRIPT part 6 of 20: the
  render host. `renderPanel` validates `schema_version` and the envelope
  invariant per source (`renderPanelGuarded` isolates each); a transport
  failure keeps a rendered source's data marked `stale` and marks a
  never-rendered one `dead`, and a database busy past the limit keeps the
  figures too (`setBusyOverFigures`, `isBusySource`, `endBusyReason`);
  `markPending`/`paintPending` mark the active pane
  `aria-busy` until a current answer settles it. `renderActiveTab` builds the
  active view and hands it to `morphPanel`, the ONLY `Idiomorph.morph` call
  site (node-only, never markup), whose `morphGate` keeps `<details>` open
  state, skips the refresh unit holding a text selection unless it is an
  attention item that recovered (`isRecovery`), and marks changed
  `data-v` figures; scroll is held and restored around it, and
  `settleEntrances` runs after it so an entrance plays only on a node's first
  paint. `keepLiveText` writes a live region only when its text changes, and
  `getPicked` / `setPicked` hold each list's picked item. `skeletonCard` is
  the page's one loading card, `appendSkeleton` the same loading form drawn
  into an existing card. `viewSection` is the
  host-owned section boundary every view composes through: it draws the
  loading / unavailable / invalid / stale / pending states (a failed read as
  `failedReadCard`: the per-section `failedText` sentence or `FAILED_READ_TEXT`,
  the retry promise, or a section's own `retryingText` in place of both,
  and the last good read's time above the technical code; a
  malformed payload as `invalidPayloadCard`; a busy database as the amber
  `busyMessage`, alone or over the kept figures, `sayBusy`), puts a usage
  query's stale words in the section's own head (`sayStale`, left out when
  `saidOnStatusLine`), contains a builder
  throw in that section's titled error card (`guardedContent`, `safeSection`),
  and records faults in `RENDER_FAULTS` for the badges and status line. Also
  the state cards, the banner (only the stopped-polling state,
  `enterTerminal`; a failed round is said on the verdict strip and on the
  view's status line or a usage section's head), `renderSectionStatus` (that
  status line, never for a usage query), `syncRangeSlot` (the request count beside the range
  button, or a windowless view's span word), the verdict strip (`renderVerdict`:
  the severity, sentence and view target of a current `attention` payload's
  `verdict` via `currentVerdict`; else, through `shownVerdict`, the last one
  shown with its time and why it is not current, "the daemon cannot be
  reached" whenever `lastRefreshFailed`, or "overloaded" / "timed out" when
  `refreshFailureNote` reads that from `aggregateFailureKind`, the transport
  kind `markTransport` last recorded; "Checking routing state" only before
  any verdict, with that note after a failed refresh; the view link via
  `syncVerdictLink`, omitted for the view already open), the poll
  indicator, and the tab badges (`sourceBadge`; the models badge counts rows
  whose `state` is not `ok` through `modelProblemLanes`, which Doctor's
  model-problems row also reads; the attention badge counts
  broken plus degraded from `attentionTally`, which throws on a missing or
  non-count tally so the payload lands as `invalid_payload`)
- `src/handlers/status/dash_50_dom.js` -- dashboard SCRIPT part 7 of 20: the
  DOM construction vocabulary, `textContent` only and never `innerHTML`. Stable
  ids (`idKey`, the id scheme comment) and delegated actions (`setAction`
  writes `data-action`/`data-arg`; no builder attaches a listener), the shared
  table (`mkTable(id, caption, cols, {expandable, sortable, rowKey})` with
  column kinds `C` / `I` / `N` / `R` / `K` / `W` (`I` an identifier column,
  `K` an identifier row head) and
  `sortBy` columns, keyed rows that throw on a duplicate key, nulls last and
  ties by key; `xrow` names a row's toggle by an optional `rowName`, ids
  always from the key), the shared detail panel every opened row draws
  (`detailPanel({pairs, blocks})` over `buildDefList` and `panelBlock`, used by
  Traffic and Config), `buildExpander`, `markRefreshUnit`, the changed-value marks
  (`markValue`, `markChangedValue`, `clearChangedValue`), the state-dot and
  token pills, the card / section / figure / share-bar primitives (`figure`
  draws a leading `~` as a `fig-approx` span at the numeral's size, never in
  the faint unit slot), `emptyCard`, `viewLink`
  (a same-page link to a view through the `open-view` action, class
  `view-link`), the metric hints (`setHint`, `hintLabel`), the shared login
  words (`LOGIN_WORDS`, `loginWord`, `NO_READING`) and
  color rule (`loginKind`, `poolsWithUsableLogin`), `copyableCode` (a focusable
  `<code>` whose Ctrl+A selects its text alone), the config-name helpers
  (`cfgName`, `namedText`, `wordsThenName`: a name the operator typed into
  the config, set in monospace inside sans text), `srOnlyText` (a
  screen-reader-only span), the one usage meter Now and Accounts draw
  (`usageMeter(spec)` inside a `usageMeterList`: label, bar, used figure,
  the reset under the bar and any notes under it, `labelHidden` speaking the
  label only where a column head names the window; `usageLevel` reads calm /
  amber past `USAGE_NEAR_LIMIT` = 0.9 / red at 1, each with a word), the
  entrances (a bar fill growing, an attention item sliding in) played once
  per node by `settleEntrances` on the duration token's clock and ended for
  good on a hidden pane by `stopEntrances`, and the SVG
  sparkline family (`sparkSvg` + `drawSegments`, which draws a sparse series as
  breaks). Data-age figures use the as_of of their own record (`panelNowMs`)
- `src/handlers/status/dash_52_list_pane.js` -- dashboard SCRIPT part 8 of
  20: `listPane(spec)`, a list of native buttons beside ONE detail pane for
  the picked item (ids `<id>`, `<id>-item-<key>`, `<id>-detail`,
  `<id>-detail-title`; keys unique and stable, an absent picked key showing
  the first item). Only the picked button is a tab stop with `aria-current`;
  `onListKey` moves focus with Up / Down / Home / End and picks on Enter /
  Space, `onListPick` (the `pick` action) records the key through
  `setPicked`, redraws, and announces the pane through `#pick-announce` (or
  focuses its heading when stacked; a pane not displayed gets neither). A
  render never announces, focuses, scrolls or animates; `listPaneHoldFocus`
  returns focus to the shown item after a redraw that held it. An optional
  `spec.held` node ends a list whose remaining items are not drawn yet, and
  `listPaneDetail` then draws the pane `aria-busy` with the picked item's
  heading over the loading form (`appendSkeleton`)
- `src/handlers/status/dash_55_attention.js` -- dashboard SCRIPT part 9 of
  20: the shared needs-attention renderer. `attentionSection(rec, idPrefix)`
  (source `attention`) draws the daemon's list as sent: `attentionHead`, the
  one head Now and Doctor share (the title, then the active tally as a figure
  and state word per state), a clear line when nothing is active, then each
  item. Each item is its own refresh
  unit with id `<prefix>-attention-<key>`: an active one a card (its severity
  word only when `rowsSayTheirSeverity`, the subject in monospace for an
  `ATTN_NAMED_KINDS` kind, the cause with the raw token as its title only, a
  link to its target view, the fix as a focusable `copyableCode` or a
  remediation in words), a recovered one a single line (`recoveredLine`;
  `isRecovery` tells the render host that a drawn card became one).
  Now and Doctor each pass their own prefix, so two views never share an id
- `src/handlers/status/dash_56_cost.js` -- dashboard SCRIPT part 10 of 20: the
  one estimated cost figure every view draws (`estimatedCost`, the sum of the
  `credential_sources` amounts; `estimatedCostFigure`, `dollarFigure`), its label
  and method (`COST_LABEL`, "Estimated cost"; `COST_METHOD`), what it leaves out
  (`leftOutText`, `unpricedModels`; `pricesMissingNote` draws "some prices
  missing", or "no price" with no amount) and `UNKNOWN_LIFETIME_DIMENSION`
- `src/handlers/status/dash_60_tab_overview.js` -- dashboard SCRIPT part 11 of
  20: the Now view's sections. `nowAttentionSection` is the shared
  `attentionSection` under the `now` prefix. `TTFT_POPULATION` and
  `CACHE_HIT_METHOD` live here (Traffic holds `LATENCY_POPULATION` and
  `ERROR_RATE_METHOD`), with
  `methodLabel` making a tile's method its label's hint (`hintLabel`); the cost
  tile and the provider cards draw the one estimated figure and its
  missing-price note (`dash_56_cost.js`).
  `accountsGlanceSection`
  (source `accounts`) lists every subscription account under each pool it
  dispatches in (a pool-less account as a pool of one) with its login dot
  (`loginKind`), each window the shared `usageMeter` (`glanceMeter`), a
  fresh reading's age in the tooltip and a stale one's shown under the
  reset, and a link to the Accounts view. Then the provider and KPI block,
  single-source (`query_series`, the bucketed read whose series feeds the
  sparklines). The provider row leads with an all-providers AGGREGATE card
  built from the query `totals` (the scope reset; `unreadAggregateCard`, "not
  read while scoped", until an unscoped read lands for the range), then the busiest
  `PROVIDER_CARD_CAP` provider cards from `groups`, then -- only when more
  remain -- one overflow card whose expansion lists the rest. Every card stays
  on screen while scoped (the scoped one highlighted, another card moves the
  scope) and each re-issues the query with a `provider:` scope through
  `queryInputChanged`; the last UNSCOPED view is retained per window to draw
  the row, since a scoped response narrows `groups` to one provider. The scope
  is labeled directly above the KPI grid, and a scope strip renders outside the
  section boundary ONLY when the scoped query is unrenderable (so the scope
  stays reversible with no cards on screen). Eight KPI tiles come from
  `totals`, each carrying a sparkline over `series.buckets[].metrics` (time
  to first token reads the p50; Served by fallback is a share of all requests,
  `-` with none; Cache traffic and Cache hit say `NO_CACHE_READ_NOTE` when no
  request reported a cache read; `requestsLines` draws the Requests tile's error
  note, `requestsNote`, over its `earlyEndingLines`); an empty
  ledger (`ledgerIsEmpty`: an unscoped answer whose `earliest_ms` is null,
  whatever the window) names the client base URL from the config panel. The provider row
  builder is `providerRowSection`, named for the row rather than its subject
  because the script parts share one function scope with Config's provider
  TABLE builder
- `src/handlers/status/dash_61_view_traffic.js` -- dashboard SCRIPT part 12 of
  20: the Traffic view (`buildTraffic`), single-source (`query`; `config`
  only repaints the scope strip). Renders the scope strip and the group-by
  picker outside the section boundary, then one sortable expandable table
  (`traffic-groups`) with a row per group with requests in the range
  (`groupCell` over `groupName`: an account by its `display_name` with its key
  as the title, a client in words): requests over the ones the error rate leaves out
  (`requestsFigure`), estimated cost (the one figure, its sort key the shown
  figure), error rate (`errorRate`: errors over successes plus errors, null
  with neither), input, output, cache read (`cacheReadTokens`: the
  billed reads, null when no row reported one) and cache write tokens and
  cache hit (`cacheHitText`).
  An opened row is the shared detail panel: `trafficPairs` (`timingPairs`:
  one pair per observed p50 / p90 / p99 of TTFT and of latency, latency over
  every request sent to a provider per `LATENCY_POPULATION`; the cache write's
  unknown-lifetime share when any), then the errors by class, the "Not in error
  rate" block (`endedEarlyBlock`: not sent, disconnected and cancelled counts from
  `earlyEndings`, which the lines under Requests here and on Now
  read too, through `earlyEndingLines`), the alias chain
  block, the "Cost by credential" block (`costSourcesBlock`: dollars per
  source, left out when configured credentials served everything) and the
  "No price" block
  (each missing price per model with the server's `config_key`, the
  unknown-lifetime dimension left to the cost figure's hover), an alias
  group's chain steps, their shares over the sent requests
  ("via alias" for a nested one; `globStepHint` says what a trailing-`*`
  alias key matches; each step a label beside a wrapping value) with the
  off-chain and not-dispatched remainders. A section waiting on a new selection keeps the height it last
  drew at
- `src/handlers/status/dash_62_view_accounts.js` -- dashboard SCRIPT part 13
  of 20: the Accounts view sections, MULTI-SOURCE (`accounts`, plus `health`
  for each pool header's usable count, guarded in `acctPoolCounts` so a dark
  health source costs the counts alone, and `query_seats` for each row's
  traffic over the selected range, guarded the same way in
  `acctSeatTraffic`; figures not current are greyed and say since when in the
  cell's tooltip and the row's hidden text, `acctTrafficCells`). `accountsPoolSection` draws one table per pool
  (`acctTable`; sorted pools, an account in several pools under each, then
  "Not in a pool", which says "No usage windows" once in its head) over every
  configured credential from `/status/accounts`, every table on one column
  template (`acctColumns`, a colgroup) so a window column starts at one x in
  each: one row per account, named by the served `display_name` and
  wrapped inside its column only after a separator (`acctSeatName`, the
  label held to the entry's last piece by `appendSeatLabel`), then one column
  per usage window any account in the table reports (`acctWindowsByKey`
  keys each account's windows by length and scope and throws on a malformed
  or repeated one; `acctWindowColumns` orders them shortest first, headed by
  `windowLengthText` with " used" said once), each cell the shared
  `usageMeter` with its label spoken only and the reset under the bar
  (`windowResetText`), a fresh reading's age and source in its tooltip and a
  stale or kept one in its notes (`acctWindowNotes`), then the range's
  requests and its one estimated cost over its missing-price note
  (`acctCostNode`). Each account is its own `<tbody>`
  refresh unit whose lines span the table (`acctSeatLines`): the daemon's
  credential cause, its fix in a focusable `<code>`, the seat's placement
  per pool told only where the pool holds it back or leaves it unranked
  (`acctHeldBack`: a ranked standing
  whose reason is in `ACCT_ROUTINE_REASONS` draws no line; where every model
  of the pool holds the seat back, a shared standing is said once), and the
  usage-poll line (every
  applicability token neutral; "last poll answered ... (no new reading)" when
  the reading the row shows is older than the attempt,
  `acctPollBroughtNoReading`), with any result but a plain accepted read
  carrying its token as the line's title and hidden text. API-key and cloud
  rows read "no usage windows" (`acctNoWindowText`). `accountsDriverSection`
  ("Background jobs") shows the refresh and poll drivers, stopped reading amber
  and a running poll that is switched off reading "Off" with no counts
- `src/handlers/status/dash_63_view_models.js` -- dashboard SCRIPT part 14 of
  20: the Models view (`buildModels`), one section on `models` that also
  reads `attention` (cause words, recovered ages) and `query_models` (the
  seven-day per-model read, never scoped), each guarded so its loss costs
  only its own facts; while that read is pending the list draws only the
  models it cannot move (`modelsSettledCount`) and ends in a held loading
  entry. One `Model lanes` section drawn as a `listPane` (`models-lanes`)
  with one item per upstream model (`modelsGroups`: its lanes rolled up,
  items worst state first by `MODELS_STATE_RANK`, which ranks
  `breaker_retrying` under `breaker_open`; `modelsListRow`: the upstream
  id, one count per non-ok state, `modelsStateCounts` via
  `modelsGroupState`, and `modelsListSub`: the lane count, and "Restrictions"
  when any lane's cell is `restricted`); cause lines
  (`models-cause-<key>`, laid out by `modelsCauseLayout` before the first
  model a cause names, `modelsCauseLeads`) lead with the attention item's
  subject, then the lane count, its words and fix (the copyable `fix`
  command, or a `remediation` in plain words, `modelsCauseRemediation`); a
  model none of whose
  lanes' nicknames carried a request moves under the muted `models-unused`
  label at the end of the list. The picked model's pane (`modelsPane`) holds
  one lane block per provider entry (`modelsLaneBlock`, `modelsLaneRows`:
  state unless it is the model's only lane, nickname links, account,
  changed in transit and its paths, each capability with a result, one row
  each via `modelsRow` / `modelsGroupHead`, then the capabilities with none
  yet as one "N not yet seen" line, `modelsUnseenRow`). Capability and
  verdict read in plain words (`modelsCapabilityRow`, `modelsCapRow`; the
  name is the served `label`, `modelsCapName`; a learned cell reads its
  evidence grade, `MODELS_EVIDENCE_WORDS`, and an authoritative learned
  output ceiling the limit it names, `modelsLimitOf`; a shipped-seed withhold
  under a learned cell with no routing force reads "Withheld by default",
  `modelsIsDefaultWithhold`; a learned refusal's value rides its capability
  row's tooltip), each row holding at most one note under its value
  (`modelsCapNote` / `modelsAddNote`: a suspicion's "does not affect
  routing", a limit's `route_away` fallback note or its `adjust` note that
  higher limits are normally lowered, any other refusal's effect by the served
  `refusal_effect`, `MODELS_REFUSAL_NOTES`, whose `due` note "Due for a re-test"
  a limit takes too, or, while the panel's
  `learning_enabled` is false, a learned cell's "Stored, not in use"; a
  default-withhold row's note names its learned fact instead), the
  raw tokens leading the tooltip; an empty list and an unmeasured transit draw
  `modelsAbsent`, a faint dash with its word kept for a screen reader.
  Upstream ids and field paths break only at `modelsBreakPieces` points
  (`modelsBreakable`).
  Transit reads "N of M" (changed of checked responses) or "unmeasured"; each nickname
  links to Traffic scoped to the lane's entry and that model
- `src/handlers/status/dash_72_tab_config.js` -- dashboard SCRIPT part 15 of
  20: the Config tab, single-source (`config`) and FAILS CLOSED for the WHOLE
  tab -- the payload is validated in one place before any section is built, so
  a version mismatch or a malformed panel never partially renders config
  vocabulary. Renders a source strip (the config path on a row of its own,
  `configPathFact`, cut by `pathPieces` into pieces that each end at a path
  separator so it wraps only after one and copies exactly; then load age,
  resolved alias/provider counts, listen address, version) above the reference tables
  for aliases + their ordered chains, models + their facts (window, output
  fill and prices, in the shared detail panel, absent pairs omitted; a note
  above the table, `priceTableNote`, names the price table most fields come
  from per `priceTableInUse` with its date, the refresh command and the
  override key, so a price row names its source only where it differs),
  the configured ROUTING providers (id / kind / configured endpoint origin /
  auth token / credential-ref scheme / rate limit, where `rpmLimitCell` is the
  ONE formatter for the three non-interchangeable RPM states -- null-checked
  before any coercion so an explicit `0` reads "0 RPM", `null` reads
  "not set here", and an absent field reads "unknown"),
  the seat pools (`poolSection`, table `config-pools`: each pool's seat
  selection as written and its members under a `members` head, named by their
  `display_name`, "no login label" where none; only a `fill-first` pool's list is
  ordered and notes "tried in the order listed"; a payload without `pools` names no
  pool), credential activation (a footnote naming it the FIXED routectl-owned OAuth
  candidate universe rather than a slice of the routing set the strip counts),
  the capability overrides (default-closed disclosure),
  and the retry-class policy whose columns are exactly retry cap / fallback /
  breaker debit (the wire's `debits_breaker`) / source
- `src/handlers/status/dash_73_tab_doctor.js` -- dashboard SCRIPT part 16 of
  20: the Doctor view's sections, on three sources. `doctorAttentionSection`
  (source `attention`) is the shared `attentionSection` under the `doctor`
  prefix. `doctorReportCard` is the one report card: it holds the hosted
  sections whose rows it shows, each row a name, one fact and a refresh unit
  of its own (`doctorRows`). `doctorReportRows` (source `doctor`) draws the
  checks, the lanes since start and, with no write failure, the
  capability-writes row; `doctorModelProblemsSection` (source `models`) counts
  the Models view's cause groups (`modelsCauseGroups`) with the problem lanes
  from `modelProblemLanes` beside it and a link to that view, drawn by
  `doctorCountRow`, the count-and-link row `dash_74_problems.js` shares. The
  report FAILS CLOSED as a whole --
  `validatedReport` checks every finding severity against the fixed
  `Pass|Warn|Fail` triad and every reachability verdict against
  `reachable|degraded|unknown` before any part is built, so an unknown token
  replaces the report's rows instead of being interpreted, and
  `readableDoctor` then leaves its other sections out. It renders the
  reachability rollup (`doctorReach`: the `REACH_LEAD` row, with
  `REACH_SOURCE` saying the counts come from real traffic and Doctor sends no
  test requests as its name's title and hidden text,
  then `reachRows`, one row per verdict with its `REACH_LABELS` word and
  count, a zero kept faint, so `unknown` reads "Not used yet"), the findings
  section (`doctorFindingsSection`, only when `hasDoctorFindings`) as one card per failing/warning
  finding (severity pill, name, section, detail, and the remediation only when
  the finding carries one) under a heading per kind (`findingKindGroups`,
  `doctorFindingKind`), and the passing checks behind the default-closed
  expander of the card's checks row (`doctorChecks`, `doctorPasses`, headed by
  `passedText`: all passed, or how many of how many), grouped by section (`passKindGroups`; both groupings
  ordered by `inKindOrder` over `PASS_KINDS`, a sentence several checks
  share said once with their names; the passed price checks are one line
  counting the models checked with a link to Config, `doctorPricesLine`);
  each check name goes through `docCheckName`, set in monospace by the
  `DOC_NAMED_SECTIONS` / `DOC_WORD_NAMES` / `DOC_NAME_LEADS` lists (welded
  to the Rust producers by `page::tests::name_lists`); a report with no check
  at all says so rather than claiming health (`doctorNoChecks`).
  `doctorWriteFailures` is the card of the three capability-write counters,
  never summed, drawn only when `hasWriteFailures`. The report's structured
  panel (the capability matrix) rides the payload for the CLI and draws nothing
  here; what each lane has learned is the Models view's subject
- `src/handlers/status/dash_74_problems.js` -- dashboard SCRIPT part 17 of 20:
  the Doctor view's problem list (source `problems`): `problemsSection` draws the
  problems and, in a closed expander, the known limits, each row with a Report
  button; `problemsPointer` is the report card's row that counts the entries
  since the start and leads to the list. Holds the words for every kind
  (`PROBLEM_WORDS`, `CHANGE_WORDS`, `LOSS_WORDS`)
- `src/handlers/status/dash_80_views.js` -- dashboard SCRIPT part 18 of 20:
  `VIEWS`, the one view registry (`{id, label, sources, badge?, span, build}`,
  array order = tab order): Now (needs attention, then the Overview provider
  and KPI sections, then accounts at a glance), Accounts (accounts by pool and
  the background jobs, with a scope strip when an inherited provider scope
  narrows its seat QUERY), Traffic and Models (their builders live in
  their own view parts), Config, and Doctor (sources `attention`, `doctor`,
  `models`, `problems`: the needs-attention section, the findings when there are
  any, the report card with its checks, lanes, capability-writes,
  model-problems and own-errors rows, the capability-write counters when one is
  not zero, and the problem list last; badged from `attention`). Each
  composition wraps every section in `viewSection` bound to that section's
  source, and keeps view controls (the scope reset, the group-by strip)
  outside the section boundary. Models, Config and Doctor carry the
  `current state` span; Now, Accounts and Traffic are windowed.
  `LEGACY_VIEW_IDS` / `canonicalViewId` map the old tab tokens (overview ->
  now, usage and routing -> traffic, health -> accounts). `sources[0]` is a
  view's primary source (freshness line unless it is a usage query, state card, and the tab badge unless
  `badge` names another), and the first QUERY source a view lists is the one
  it issues (`viewQuerySource`). `page::tests::views` pins the markup ids to
  the VIEWS ids in order
- `src/handlers/status/dash_85_report.js` -- dashboard SCRIPT part 19 of 20:
  the report of one problem, in the `#report` dialog: `factsOf` takes the row's
  facts once when it opens, and `reportFields` makes from them the one set of
  texts that the dialog shows and the prefilled bug-form link (`reportLink`)
  carries. An outline too long for the link is left out whole and offered to
  copy (`copyReportSteps`)
- `src/handlers/status/dash_90_chrome.js` -- dashboard SCRIPT part 20 of 20:
  the page chrome and the load-time wiring. The view-state codec, the only
  code that reads or writes the address:
  `#<view>?range=&scope=&model=&group=&sort=`, each key omitted at its default
  (`parseViewHash`/`formatViewHash`/`writeViewHash`, closed vocabularies for
  range / group / sort, `SORT_TABLES`, `RETIRED_SORT_COLUMNS` reading a
  retired sort column as its successor; `scope` and `model` taken only when
  spelled once canonically and a member of a set read from live payloads --
  a configured provider or ledger provider label, a configured nickname --
  and held, unapplied, until that set is known; also owns `selectedModel`
  and `selectedSort`; a user change
  pushes one history entry through `commitViewState`, cleanup replaces it).
  The `ACTIONS` map (`open-view` among them, focusing the opened view's tab
  when the strip drops the link that was followed, `pick`, a list pick
  through `onListPick`, `report-problem` and `see-problems`) with one delegated click
  listener per pane root and on the verdict strip, and one keydown and keyup
  listener per pane root (`selectFocusedCode`: Ctrl+A on a focused copyable
  code selects its text alone; `onListKey` for list keys), the focus hint
  (`syncHint`, `placeHint`: `#hint` shows the title of the `.has-hint` node
  holding keyboard focus, Escape closing it), the favicons (`faviconState` follows the shown
  verdict: red for a stopped page or a current broken verdict, amber for a
  current degraded one, grey for a verdict not current or aged data), the
  age ticker, the refresh control (`isRefreshBlocked`, marked by
  `aria-disabled` so the button keeps the keyboard focus: a stopped page, a
  round running or backing off, or a usage read a click asked for still out),
  the range picker (`#range-trigger`
  opening the `#windowsel` popover placed under it by `placeRangePopover`,
  closed on a pick with focus back on the button; dimmed and inert on a
  windowless view, the selection kept), tab
  selection with keyboard navigation (a pane being hidden ends its entrances
  through `stopEntrances`; `revealTab` scrolls a focused tab into the strip
  and `markTabOverflow` fades an edge with tabs past it),
  `trackTopbarHeight` (measures the sticky top bar into `--topbar-h`), the
  `animationend` listener that clears
  a changed mark, and the single load-time statement that starts the loops
- `src/handlers/status/dashboard-manual-checklist.md` -- the by-hand checks the
  browser tests cannot make (a real slow ledger, the drawn surface at each
  width and theme, a fade ending by itself), with a "What the browser tests
  cover" section naming the headless-Chrome suites (`page::tests::browser*`,
  run with `cargo test -p routectl-cli page_browser -- --ignored`: real page,
  scripted /status answers, system Chrome, nothing in the release build). Pinned
  by `page.rs`'s `dashboard_script_points_at_the_manual_checklist`, which also
  requires the checklist to name every browser suite
- `src/handlers/status/page_browser_tests.rs` -- `cfg(test)` headless-Chrome
  harness `include!`d into `page::tests::browser`: `run_scenario` serves the
  assembled `PAGE` from a loopback test server with the test-only
  `page_browser_driver.js` injected (never part of the released page; its
  `accessibleName` reads Chrome's own computed name, which the harness
  enables with `--enable-features=ComputedAccessibilityInfo`) and answers `/status`,
  `/status/problems` and `QUERY /status/query` from the
  populated panel fixtures, `run_case_scenario` from one `ui_case_fixtures`
  review case, and `serve_review_case` serves a case for a reviewer to browse.
  Chrome runs in `BROWSER_TIME_ZONE`, a half-hour-offset zone, so a local-time
  read cannot match UTC by chance.
  Each topic is a `page_browser_<topic>_tests.rs` + `page_browser_<topic>_driver.js`
  pair attached as `page::tests::browser_<topic>` (`views`, `url`, `sort`,
  `epoch`, `locks`, `states`, `busy`, `reads`, `stale`, `verdict`, `motion`,
  `host`, `layout`, `tiles`, `sources`, `now`, `model_load`, `request_limit`,
  `accounts`, `models`, `traffic`, `cases`, `doctor`,
  `problems`, `config`); among them
  `busy` covers a busy usage database from the silent retries to the message
  and Refresh, `reads` which usage reads are sent and when, and a blocked
  Refresh, `stale` the words over kept figures and that nothing moves for them,
  `now` covers needs attention and accounts at a glance, `model_load` the
  item for models that could not load on Now and Doctor, `accounts` the
  Accounts view's per-pool tables, `layout` the page at each width and text size (among it the
  tabs row's spacing growing with the width), `models` the Models view's list
  items, picked pane (and its held loading pane), lanes, cause lines, unused section,
  transit wording and nickname links, `traffic` the Traffic table's sort,
  opened rows, pending height, alias steps and missing-price keys, `tiles`
  the KPI tiles' gaps, cost figure and empty ledger, `sources` the attention and
  accounts records applied and refused one at a time, `doctor` the Doctor
  view's order, attention head, report card rows, grouped passed checks and
  prices line, `problems` the
  problem list and its report (the shown text against the
  link, which no test opens), `config` the Config tab's price-table note, and `cases` each review
  case's signature read back from the drawn page
- `src/ingress/mod.rs` -- `IngressAdapter` trait (incl. `early_frame`:
  warm-hold first-body-byte SSE events, default no-op; Anthropic emits the
  synthesized `message_start`, OpenAI / Responses emit nothing; and
  `reports_opening_usage`, default `false`, `true` only for Anthropic, which
  gates all opening/anchor work), `SseEvent` (`end_of_stream` ends a client's
  stream in place of a closed channel and is never written),
  `StreamRequestContext` (request-derived seed for `new_stream_state`:
  opening input-token count + resolved model + `render` + `early_opening`,
  the `ShownOpening` read at the grace mark), `RenderContext`
  (request-derived render values: the Responses `tool_namespaces`, also passed
  to `render_response_declared`), `read_alias_header`
  (`x-routectl-alias` override); `lift_system_messages` -> `LiftedSystem`
  (the leading run's liftable system turns leave `messages`, later ones stay
  at their index; the lifted indices are returned for edit declaration); `normalize_max_completion_tokens` ->
  `MaxCompletionTokensFold`, declared as wire-check edits by
  `declare_max_completion_tokens_fold`;
  `normalize_client_betas` /
  `MAX_CLIENT_BETA_FLAGS` -- the shared client beta normalizer every body- or
  header-sourced beta goes through on the Anthropic and OpenAI ingresses:
  comma-split, trim, visible-ASCII only, dedup in source order, a 64-flag cap
  that fails with a 400 validation error, and one aggregated WARN per call
  for dropped flags; `MITM_PROXIED_HEADER`
  (`x-routectl-mitm-proxied`) -- the seam header the MITM front-proxy stamps
  on the re-injected `api.anthropic.com` inference leg, shared between the
  proxy set site and the `handlers::ingress_handle` forwarded-mode
  capture/admission read sites so the two cannot drift on the literal;
  `StreamErrorClass` (the stream terminal's error class; drops an upstream
  type / code failing `is_client_safe_token`)
- `src/ingress/conversation_key.rs` -- conversation key for clients that
  send no conversation id: `derive_conversation_key` (lowercase hex
  HMAC-SHA-256 of the `conversation-key/v1` stream: the system prompt with its
  billing block dropped and the first user message with its cache annotations
  removed, each length-delimited; `None` without a user message) and the
  per-install salt `<config-dir>/conversation_key_salt` (`ConversationKeySalt`,
  redacting `Debug`; `load_conversation_key_salt` adopts 32 bytes, mints 0600
  when missing, re-mints a malformed file with one WARN, and gives `None` with
  one WARN when it can be neither read nor written)
- `src/ingress/response_edits.rs` -- `ResponseEdits`: collector a renderer
  declares its intended response edits into (`render_response_declared` /
  `render_chunk_declared` / `declare_early_frame_edits` on `IngressAdapter`,
  which also names its wire `dialect()`); records only when the attempt's
  response is checked
- `src/ingress/session_key.rs` -- shared inbound per-conversation
  session-key resolution: `OPENAI_SESSION_HEADERS` (the ordered, grounded
  allowlist of session headers the OpenAI-shaped ingresses accept, and the
  single source of truth for that membership), `first_session_header`, and
  `resolve_session_key` (header-over-body precedence, trim,
  empty/oversized/non-graphic-ASCII candidate treated as absent -- the
  graphic-ASCII bound excludes Cc controls, U+2028/U+2029, the Cf bidi
  overrides and isolates, and the zero-width characters, all of which would
  otherwise spoof the ledger `session_id` column an operator later renders --
  `MAX_INBOUND_SESSION_KEY_BYTES` bound, and one raw-value-free
  `session_key_source_conflict` WARN when header and body disagree). Each
  dialect keeps only its own VOCABULARY and delegates the tail here.
  `derive_missing_session_key` fills a keyless request's key from
  `conversation_key` at arrival and sets `inbound_session_key_derived`
- `src/ingress/shown_choice.rs` -- `only_shown_choice`: wraps the upstream
  chunk stream in `drive_stream` for a dialect whose reply holds one answer
  (`IngressAdapter::holds_one_answer`): choice 0 once it has content, else
  the lowest index with content when choice 0 finishes empty or the stream
  ends, else the first to send some after that. `has_content` mirrors the
  router's `is_content_bearing`. Tests: `shown_choice_tests.rs`
- `src/ingress/shown_opening.rs` -- `ShownOpening`: an in-flight attempt's
  first-event `OpeningUsage` read from a router `AttemptOpening` slot
  (`snapshot`), carried on `StreamRequestContext::early_opening` for the
  Anthropic early frame; `served()` is true when that attempt id is the
  slot's committed one (identity, never value equality)
- `src/ingress/openai_search.rs` -- web search in the Chat format: `offer_search`
  offers the hosted search `web_search_options` asks for, `take_searches` and
  `HeldSources` leave a converted reply its text and its sources, whole and
  streamed
- `src/ingress/openai.rs` -- OpenAI Chat Completions ingress; lifts the
  leading `role:"system"` / `role:"developer"` messages into `req.system`
  (preserving per-block `cache_control`), promotes the Cursor-style
  top-level `systemPrompt` alias into canonical `system` (explicit
  `system` wins; the alias key is always removed so it never reaches
  `provider_extras`; a non-string alias is a local `Error::Validation`
  rather than a silent drop), records the client's reasoning key
  on each message (`chat_reasoning_keys`, declaring each conflicting turn's
  discarded `reasoning_content`) and client message indices, strips
  internal `matched_stop_sequence` on render, and stamps the OpenAI
  envelope on render (`object`, `system_fingerprint` mirrored from the
  upstream value carried on `UpstreamMeta` on a complete response and held
  across the stream, else `null` and declared as a stamp,
  `created` on chunks; synthesizes `chatcmpl-<uuid>` id + unix
  `created` when the upstream omitted them, stream-stable across chunks);
  merges carried Chat chunk and choice members onto the rendered body
  (`merge_chunk_carriers`, owned names reserved) and rebuilds the usage
  details objects from the canonical counts (`rebuild_usage_details`).
  Captures the inbound
  per-conversation key into `routectl_internal.inbound_session_key` via
  `ingress::session_key` (first allowlist header, else the body's top-level
  `prompt_cache_key`, read from the swept extras); the lift is a copy, so
  `prompt_cache_key` still forwards upstream. Tests: inline unit tests in this
  file plus `tests/server.rs`, `tests/contract_ingress.rs`,
  `tests/cross_dialect_render.rs`, `tests/e2e_reasoning.rs`,
  `tests/replay_ingress.rs`
- `src/ingress/openai_tool_identity.rs` -- `ToolCallIdentity`, held on
  `OpenAiStreamState`: a streamed tool call's `id`, `type` and
  `function.name` go to an OpenAI Chat client once per `(choice, index)`
  slot (first non-empty sighting; later equal copies have the key removed;
  a later different value is a streaming error). Bounded by
  `MAX_TOOL_CALL_INDEX` (4096, exclusive) and `MAX_IDENTITY_SLOTS` (4096).
  Tests: `openai_tool_identity_tests.rs`, plus the client-boundary
  `handlers/stream_tool_identity_tests.rs` and
  `handlers/stream_tool_identity_slot_tests.rs`
- `src/ingress/anthropic/mod.rs` -- `AnthropicIngress` impl (incl.
  `early_frame`: flushes the synthesized `message_start`, carrying the
  context's `early_opening` field for field when set, else the seeded
  estimate, and sets
  `state.started` so the real first-content chunk dedups it) + streaming state
  types (`AnthropicStreamState`, `OpenBlockKind`) + `encrypted_detail_data`,
  the shared `redacted_thinking.data` encoder used by both flatten sites
  (wraps a Responses-family blob in the `reasoning_envelope`; everything
  else, Anthropic-sourced above all, byte-verbatim)
- `src/ingress/anthropic/context_anchor/mod.rs` -- Anthropic session anchor:
  `RequestIdentity::measure` (prefix digest + normalized bytes/4), `evaluate`
  (`AnchorVerdict` / `MissReason`), `AnchorLane`, saturating `anchored_input`
- `src/ingress/anthropic/context_anchor/opening.rs` -- pure opening-tier
  selector `select_opening`: verified anchor, then the session ratio, then
  the model ratio (`OpeningRatios` -> `AppliedRatio`), then the lane's
  calibrated estimate, then raw; an anchored value is never re-corrected. Stable
  `OpeningSource` / `OpeningReason` labels, `provisional` set for every
  pre-dispatch basis (`OpeningLaneBasis::head(..)` -> `Head` /
  `UnresolvedHead`) and cleared post-dispatch (`OpeningLaneBasis::served(..)`
  -> `Served` / `UnresolvedServed`), and the lane builders
  `AnchorLane::from(OpeningLane)` / `AnchorLane::served(&DispatchMeta, gen)`
- `src/ingress/anthropic/context_anchor/digest.rs` -- one-pass streaming
  SHA-256 and byte count over the normalized prompt-affecting request stream;
  `HashSink`, `system_value` and `write_normalized_message` are shared with
  `ingress::conversation_key`
- `src/ingress/anthropic/context_anchor/ratio.rs` -- learned real/raw input
  ratio math for the opening count: named constants (sample floor, model
  band, average weight, model capacity), `RatioSample::admit`, saturating
  permille `model_average_step` and `apply_ratio`
- `src/ingress/anthropic/context_anchor/store.rs` -- `ContextAnchorStore`:
  bounded LRUs of `AnchorRecord`s, pair ratios and model ratios;
  `reserve_turn` -> `TurnTicket::admission` -> `measure` -> consuming
  `PendingAnchor::settle_measured` (unkeyed: `ModelRatioSlot::settle`)
- `src/ingress/anthropic/parse.rs` -- `translate_request`,
  `translate_thinking`, `translate_thinking_display`: Anthropic body ->
  canonical `ChatRequest`
- `src/ingress/anthropic/render.rs` -- canonical `ChatResponse` -> Anthropic
  Messages response body shape
- `src/ingress/anthropic/stream_carriage.rs` -- re-emits what an Anthropic
  upstream carried beyond the canonical chunk: message_start / message_delta /
  known block-start members merged with render members winning, unknown events
  under their own name and unknown deltas on the render's own block index, in
  upstream order, and a thinking block's folded `thinking_delta` members on
  the render's one `thinking_delta` (`estimated_tokens` summed, declared);
  message_start members arriving after the early frame ride the closing
  `message_delta` (usage members inside its `usage`), else are withheld
  (top-level ones declared) and counted (`unknown_member_withheld`, lane
  anthropic)
- `src/ingress/anthropic/stream_edits.rs` -- response edits the Anthropic
  stream renderer declares to the wire check: straggler and repeated-stop
  drops, closing usage fill and opening-count restatement, and
  `declare_shown_opening_usage` (an early-frame opening whose attempt did not
  serve: `/usage` plus an Add at each cache path it rendered)
- `src/ingress/anthropic/stream_opaque.rs` -- replays opaque content-block
  events captured by the Anthropic-API egress onto the client stream,
  allocating ingress block indexes
- `src/ingress/anthropic/stream.rs` -- canonical `ChatChunk` -> Anthropic SSE
  events with monotonic terminal-state guard; `new_state` seeds the state from
  `StreamRequestContext`; `emit_message_start` renders the opening chunk's
  `upstream_meta.opening_usage` field for field (input plus disjoint cache
  fields and TTL breakdown) when present, else the seeded opening count
  (`output_tokens` stays 0); usage reported before the finish is held
  (`hold_usage`) for the closing `message_delta`; `declare_sent_start_edits` declares an
  early-frame shown opening only when its attempt did not serve
- `src/ingress/openai_responses/mod.rs` -- `ResponsesIngress` impl (`POST
  /v1/responses`, OpenAI Responses dialect / Codex client) + streaming state
  types (`ResponsesStreamState`, `OpenOutputItem`, `ToolCallBuffer`,
  `MessageText` / `StreamedPart` for a message item's text and refusal parts);
  inverse of the openai-responses egress; the stream state carries the request's
  `tool_namespaces`
- `src/ingress/openai_responses/parse.rs` -- Responses body -> canonical
  `ChatRequest`: `input[]` items, `instructions`, tools (via `tools.rs`),
  reasoning, and the forward-compat `provider_extras` sweep; an
  unrecognized input role is kept as `Role::Other`; a plain text `input` becomes
  one user message, declared by `text_input_edit`; hands the input to
  `breakpoints.rs` for breakpoint capture
- `src/ingress/openai_responses/tools.rs` -- Responses tool declarations
  (top-level `tools` plus `additional_tools` items) -> canonical `ToolDef`s,
  flattening `type:"namespace"` containers into bare-named members, recording
  them on `RoutectlInternal::responses_namespaces`, and counting name
  collisions (`namespace_tool_name_collision`; `note_collisions_on_observation`,
  called by `note_parse_drops_on_observation` in `mod.rs`, puts the class on
  the request's observation slot)
- `src/ingress/openai_responses/breakpoints.rs` -- records per-block
  `prompt_cache_breakpoint` values as `ResponsesCacheBreakpoint` entries
  (post-lift text-block ordinal, text digest, value, client pointer) without
  touching canonical content
- `src/ingress/openai_responses/claude_reasoning.rs` -- Claude thinking as a
  Responses `reasoning` item (thinking text as `summary_text`, signature in an
  `anthropic-claude-v1` reasoning envelope as `encrypted_content`) and back
  (`restore`); a reply carrying redacted thinking renders no Claude item;
  `ClaudeStreamHold` holds streamed items until the reply's first text, first
  Responses-family reasoning, or end; `TurnSearch` finds the thinking after a
  web search of its turn, which the parse leaves out and counts
  (`thinking_after_search_unsupported`)
- `src/ingress/openai_responses/item_members.rs` -- records the unmodeled
  members of `function_call` (by raw `call_id`) and `reasoning` (by `id`)
  input items with their `/input/N`, into
  `RoutectlInternal::responses_item_members`
- `src/ingress/openai_responses/item_order.rs` -- `ItemOrder`: records which
  client `input[]` items each canonical message was folded from, in order, into
  `RoutectlInternal::responses_item_order`
- `src/ingress/openai_responses/render.rs` -- canonical `ChatResponse` ->
  Responses response body (`object:"response"`, `status`, `output[]` of
  message / function_call / reasoning items, plus one top-level item per
  unmodeled upstream item; `build_items_in_order` keeps the order of a Claude
  reply whose searches or citations were converted); `reply_ending` gives the
  status, incomplete reason and terminal event name of whole replies and
  streams; `split_message_items` rebuilds a Responses upstream's message items,
  each with its own id and parts, and `with_part_members` puts an upstream
  `output_text` part's carried members on it (`RESERVED_OUTPUT_TEXT_PART`
  reserved, carried `annotations` filling an empty list); reasoning parts group
  per vendor part (`ReasoningPartKey`); `declare_error_omission` declares the withheld
  `error` member; `stamp_namespace` adds a
  returned call's client namespace, declared as `ResponsesNamespaceStamp`
- `src/ingress/openai_responses/stream.rs` -- canonical `ChatChunk` ->
  Responses event-named SSE state machine (`response.created` ...
  `response.completed`, `response.incomplete` for a reply that was cut,
  filtered, refused or paused, or `response.failed` on an error finish_reason;
  the name comes from `reply_ending`) with
  monotonic `sequence_number`; echoes the upstream `created_at` (until the
  stream has started) and opens a separate message item, with its own content
  accumulator, for each upstream message item the parser keyed
  (`capture_message_source`), and in it a part for each upstream part
  (`append_part`), which takes that part's carried members; streams
  `ChunkDelta.refusal` text as a `refusal` part of its message item
  (`emit_part_delta`) and converted citations as annotations of its
  text part (`emit_annotations`); streams each reasoning part
  with its own part added / done events (a summary part cut by a failure
  closes `incomplete`);
  re-emits each
  `OpaqueSseEvent::OutputItem` as its own output item and stamps buffered
  calls' namespaces
- `src/ingress/openai_responses/stream_carriage.rs` -- re-emits carried
  Responses upstream events in order, re-stamping `sequence_number`,
  `output_index`, `item_id` and a message part's `content_index` to the items
  and parts the render synthesized, and
  merges carried event members into the render's own events (render
  members win); an event it cannot place is withheld, declared and counted
  (`unknown_member_withheld`, lane openai-responses)

### proxy

- `src/proxy/mod.rs` -- MITM front-proxy hub for first-party credential
  passthrough, deliberately isolated (imports none of `crate::handlers` /
  `server::AppState` / `crate::ingress`, so removing the feature is deleting
  this directory + the `pub mod proxy;` line + three call sites). Declares the
  submodules and documents the leg pipeline: `listener` binds the CONNECT
  front and builds the shared `MitmCtx` / `TlsAcceptor` once, `mitm`
  terminates TLS + serves HTTP/1.1 per connection, `split` classifies each
  decrypted request against `ANTHROPIC_INFERENCE_PATHS`, `forward` is the
  shared classification-agnostic byte forwarder both legs reuse, `ca` owns the
  CA / leaf lifecycle, `metrics` the lock-free counters, `pin` the fixed
  host/origin pair. The three outside call sites are
  `commands/rc.rs` (`proxy::ca` + `proxy::pin`), `server/mod.rs` (`proxy::listener`), and
  `handlers/models.rs` (`proxy::forward` + `proxy::metrics`); the whole task
  is spawned only when `Config::mitm.is_some()`
- `src/proxy/ca.rs` -- local CA + leaf certificate lifecycle for the
  pinned MITM host. `load_or_create(cert_dir, mitm_host) -> TlsAcceptor`
  generates/loads a long-lived local CA (aws-lc-rs backend, matching the
  workspace rustls provider) plus a matching leaf meant for operator install
  via `NODE_EXTRA_CA_CERTS`; `regenerate` re-mints, `ca_cert_path` locates the
  CA PEM, `CaError` is the error enum. Expiry is metadata-driven: the exact
  `not_after` (truncated to midnight UTC to match the `Time::MIDNIGHT` rcgen
  bakes into the DER) is mirrored into a sidecar TOML read directly on reload,
  rather than re-parsing the X.509 DER `notAfter`
- `src/proxy/forward.rs` -- classification-agnostic byte forwarder both split
  legs reuse: `forward`, `ForwardState` (per-leg clients + concurrency cap),
  `ForwardRequest`, `ForwardBody`; `is_from_upstream` tells an upstream's own
  answer from an empty one built here. Address lines through the listener:
  `unreachable_vendor_tests.rs`; the CONNECT host's: `connect_host_log_tests.rs`;
  every provider lane's: `src/handlers/unreachable_provider_e2e_tests.rs`
- `src/proxy/listener.rs` -- the CONNECT front-listener assembly point: binds
  a loopback TCP port, speaks the HTTP `CONNECT` tunneling protocol a client
  configures via `HTTPS_PROXY`, and dispatches each accepted connection to
  either `mitm::handle_mitm_connection` (the pinned MITM host) or an
  opaque `tokio::io::copy_bidirectional` blind tunnel (every other host --
  since `HTTPS_PROXY` is process-global, a client's telemetry / Sentry / other
  outbound HTTPS must pass through untouched, never terminating TLS).
  `build_and_bind` binds the socket + constructs the shared `MitmCtx` /
  `TlsAcceptor` once at startup; `spawn` runs the accept loop;
  `ProxyListenerConfig` is the inputs (fields private here; its one
  production constructor `pinned` reads the pin), `MitmCtx` the shared
  per-proxy context built once behind an `Arc` (fields private here, read
  through `pub(crate)` accessors): the pinned host, `forward_state`,
  `metrics`, `warn_once`, `vendor_refusals`, `upstream_origin` (real Anthropic origin),
  `reinject_base` (routectl's own loopback listener), and the `seam_nonce`
  (the SAME `Arc<ingress::MitmSeamNonce>` on `AppState`, so the proxy
  stamper and the ingress checkers agree without re-generating it);
  `ProxyStartError` the bind/startup errors. The feature-enabled gate lives in `server::serve_on_listener` (keyed
  on `Config::mitm.is_some()`), not here
- `src/proxy/metrics.rs` -- lock-free observability primitives for the proxy.
  routectl has no metrics backend or exporter, so this stands none up (no
  `/metrics` endpoint, no exporter dep) -- each metric is a `Relaxed`
  `AtomicU64` counter mirroring the `routectl_usage::handle::UsageCounters`
  pattern, with the Prometheus-shaped names kept only as `tracing`-snapshot
  label metadata; `ProxyMetrics::log_snapshot` is the single seam to swap for
  an exporter if one ever lands, emitted from TWO places in the listener's
  accept loop (a periodic tick and the graceful-shutdown flush), each with its
  own regression test. `ProxyMetrics` counts requests by the three
  closed dims (`Leg` / `ResultClass` / `PathClass`), open/closed streams, idle
  aborts, unknown forwarded paths, and TLS handshake failures/timeouts;
  `WarnOnce::warn_once(method, path)` dedups a per-path warning over a shared
  `routectl_core::warn_dedup::CappedWarnSet`; `VendorRefusals` warns of requests
  the vendor refused, at most once per 24 hours for each method, path class and
  status, with a count (`vendor_refusal_count_tests.rs`, and through the listener
  `vendor_refusal_tests.rs`); `method_name` is the closed set of names a line may
  show. By construction no token / credential / body ever enters a counter
  dimension or a log line -- the only inputs are the small closed enums plus
  method, path and an address already reduced for the log
- `src/proxy/mitm.rs` -- per-connection TLS termination + HTTP/1.1 serving.
  `handle_mitm_connection(tcp, acceptor, ctx, permit)` is the per-connection
  entry the listener spawns once per accepted tunnel: it assumes `tcp` is the
  raw duplex behind an established CONNECT tunnel, terminates TLS via the
  shared acceptor, serves HTTP/1.1 (`hyper::server::conn::http1` +
  `service_fn`), and hands each request to `split::handle_request`. Fails
  closed (a handshake or connection-level error is logged and the connection
  dropped, never a plaintext fallback); the `permit` concurrency slot is held
  only so dropping it releases the slot panic-safely alongside `tcp`
- `src/proxy/pin.rs` -- the one host (`MITM_HOST`) and upstream origin
  (`MITM_UPSTREAM_ORIGIN`) the proxy terminates and forwards to, fixed in code
  so no config can name another; `listener_config` is the only production
  way to build a `ProxyListenerConfig` (its fields are private to
  `listener.rs`, whose `pinned` constructor reads this pair)
- `src/proxy/split.rs` -- request classification + split-leg dispatch.
  `handle_request(ctx, req)` (generic over `B: http_body::Body` so tests drive
  a synthetic body without a real TLS / HTTP1 connection; production
  instantiates `hyper::body::Incoming`) decides per decrypted request whether
  it is Anthropic-dialect inference traffic (re-inject over loopback into
  routectl's own listener, which carries the credential-swap seam) or anything
  else (forward verbatim to the real Anthropic origin).
  `ANTHROPIC_INFERENCE_PATHS` is the single source of truth for that decision
  (exposed via `anthropic_inference_paths()`), deliberately excluding
  `/v1/chat/completions` and `/v1/responses` (direct-client ingress dialects
  never reached through this proxy). Guarded in both directions: `tests/server.rs`
  pins the const's literal set and that every const path is served, and
  `serve_tests.rs` pins the const plus `NON_MITM_INFERENCE_ROUTES` as a
  partition of every registered route

### commands

- `src/commands/mod.rs` -- groups CLI subcommand entry points (init, test,
  prompt_size, config, provider add, provider probe, doctor, login,
  logout, refresh, whoami, usage, prices, rc; `serve` lives in
  `crate::server`)
- `src/commands/config.rs` -- `routectl config check/show/example` (secret
  resolution, alias chain validation, the shared `collect_config_validation`
  suite). Its own `[models.X] provider` walk resolves against providers AND
  pools in ONE namespace, matching the factory's build walk -- a pool name
  there is a valid target, so a pool-backed model is not reported as an unknown
  provider. `oauth://` refs are validated by PRESENCE against the same seat-key
  snapshot the seat block reads (`seat_report::seat_reference_is_stored`),
  never through `SecretStore::get` -- resolution would refresh a near-expiry
  token, i.e. a network call plus a credential-store write on a read-only
  command; the three-way taxonomy is stored -> silent, no match -> path-free
  unresolved warning, store unopenable -> static cannot-verify warning.
  Non-oauth refs (`env://` / `file://`) still resolve through the store. On
  `check`, each semantic error is passed through `locate` ->
  `locate_dotted_path` (fed the raw config text) to gain a `(line N): ` prefix
  pointing at the `config.toml` line that produced it; `derive_dotted_path`
  conservatively recognizes leading `[a.b.c]` headers and
  ``alias/model/provider `X` `` clauses, and unresolvable messages fall back
  unchanged (a display aid only, never a taxonomy change). Every reported
  error/warning line prints through `safe_line`
  (`sanitize_for_log_with_cap`, 512 chars) -- the one render point that
  control-char-filters the whole validator suite's operator-written keys, so a
  CR/LF/ANSI-bearing key cannot span lines or forge a report entry; it is
  `pub(crate)` so the edit gate and login's invalid-config skip print the same
  lines, and the names its own messages interpolate go through
  `render_operator_name`. `check`
  also prints the informational OAuth seat-pool block from
  `seat_report::seat_pool_lines` (one line per `[pools.<name>]` block, then one
  per provider entry no pool claims), reading seat presence through a direct
  `OAuthStore::open_default` (never the composite, whose absent oauth arm
  would fabricate a present-seat reading); the block never enters `CheckReport`
  and never moves the exit code. `validation_report` carries the shared
  suite's errors and warnings unchanged (only `check` and `doctor` render the
  warning half; the gate callers read `errors` alone). Once validation passes, `check` also runs the pool-member
  build over `config_member_build::OfflineCheckStore`, so it refuses the same
  member configs serve and reload refuse. `check` also reports the
  `[server.auth].tokens` entry `serve` would refuse (`listener_token_error`
  over `server::validate_listener_tokens`), except an unknown login provider,
  which the shared validation reports. `EXAMPLE_CONFIG`
  is the ONE `include_str!` of `examples/config.toml`, named by `config
  example` and by `init --scaffold`'s `STARTER_CONFIG`; an ungated test
  gate-loads it so no build can emit an example it cannot itself parse, and a
  second hermetic test asserts `secret_ref_parse_errors` AND
  `validation_report(...).errors` are both empty for it, so the shipped example
  cannot drift into failing the repo's own `config check`.
  `show` renders through `render_show` (a testable seam over the stdout
  `println!`) over `redacted_config`, the one redacted copy every
  config-printing surface starts from (`redact_secrets` on each provider, each
  model and `[server.auth]`), and prefixes
  one `#` TOML comment declaring the dump NOT round-trippable, since operators
  paste this output into bug reports. There is deliberately no
  `--raw`/`--no-redact` escape hatch
- `src/commands/config_member_build.rs` -- the pool-member build `config
  check` runs: `OfflineCheckStore` (answers `oauth://` reads from the stored
  record, never refreshes or writes) and `member_build_errors`, which runs
  `routectl_router::pool_member_refusals` with serve's build options minus
  installation-id minting and cookie-jar persistence
- `src/commands/config_edit.rs` -- `routectl config set/unset`: the write
  pipeline through the shared gate. Order: RAW version preflight FIRST
  (refuses a missing `version` or `version < CURRENT_CONFIG_VERSION`
  byte-identically BEFORE any shared-loader call, with the shared
  `CONFIG_VERSION_REMEDIATION`; also rejects too-new) via the shared
  `edit_pipeline::preflight`, which also refuses the removed and retired keys;
  `validate_config_path` (unknown segments error with siblings pre-mutation;
  `Table` targets allowed only for unset); scalar inference
  (bool/int/float/else string -- the re-parse gate backstops mistypes);
  in-memory candidate gate (`edit_pipeline::gate`: raw preflight on the
  candidate, `parse_config` + `collect_config_validation`, full
  diagnostic rendering, any failure writes nothing); a retired key path is
  refused with the preflight's wording (`retired_key_message`); high-consequence confirm
  BEFORE the lock (`collect_high_consequence_changes`, `--yes` bypass); then
  `edit_config_toml` (lock + revision check + atomic write). unset removes the
  key and recursively prunes now-empty parent tables (empty == absent);
  missing key = NoChange, no write. Success prints the exact restart-required
  field names and emits ONE value-free `tracing::info` audit
  (surface/verb/path/restart_required/high_consequence); a no-op writes and
  logs nothing
- `src/commands/config_effective.rs` -- `routectl config show --effective`
  over one `LoadedConfig`: the redacted dump, the settings block, then the
  `derive_effective_view` sections (model facts, class policy, tuning
  `tuning_cells` / `tuning_kind` / `tuning_overrides` (a target's own tuning
  cells) shared with doctor, capability cells)
- `src/commands/config_settings.rs` -- the settings block of `config show
  --effective`: each scalar of `config::redacted_config` tagged `file` /
  `default` / `from <path>`; `CODE_DEFAULTS` resolves unset keys
- `src/commands/edit_pipeline.rs` -- building blocks shared by the
  config.toml-mutating commands (`config set/unset`, `provider add`, the login
  auto-surface, `init`): `preflight`, one call to
  `routectl_router::preflight_raw_config` (the same driver the loader runs;
  refuses an out-of-range or missing `version`), the in-memory `gate` (the
  same preflight on the candidate, then `parse_config` +
  `collect_config_validation`) plus its error rendering (one
  `config::safe_line` per finding),
  the pre-lock high-consequence confirmation prompt (`--yes` bypasses; a
  non-TTY stdin declines without reading, so a silent pipe cannot hang any
  mutating command), and `parse_document` +
  `insert_provider_block` (format-preserving `[providers.<name>]`
  insert/replace, deterministic so a write closure reproduces under the lock
  exactly what planning gated), and `upsert_pool_members(&mut DocumentMut,
  pool, members) -> Result`, the pool-join member-union primitive (login
  auto-surface and `provider add --pool`): creates `pools` and the block when
  absent, unions members without duplicating (within one call's list as well
  as against the block's existing members), errors on a pool target that is
  not a table / array, and leaves everything else on the block
  (`seat_selection`, an `accepts_new_logins` marker) verbatim, so a rerun
  changes no byte; `set_accepts_new_logins` marks a pool the writer creates,
  and `inherit_pool_cloak` copies the first member's explicit cloak keys onto
  an entry joining the pool. One home
  so every mutating command refuses
  stale/legacy files, re-validates candidates, and prompts on egress-defining
  edits identically
- `src/commands/provider_entry.rs` -- the one emitter for `[providers.<name>]`
  blocks the CLI creates: `provider_entry_table` serializes a `ProviderEntry`
  with serde, drops empty collections, and rebuilds it with identity keys first
  (`format`, `base_url` or an inline `cloud`, `credential`, `auth`,
  `account_id_ref`, `cloud_project_id`) then the rest in declaration order;
  `render_provider_block` prints that same table, an `env://` value through
  `routectl_auth::secret_uri_for_display` (`displayed_value`). Also owns
  `toml_key` /
  `toml_string`. Never rewrites an existing block
- `src/commands/provider_env.rs` -- conventional per-provider-kind credential
  env-var table (`env_var_for_kind`; each row also names its vendor host),
  gated on `routectl_router::is_config_provider_kind`; a drift test forces every
  config-nameable kind into the table or the `EXCLUDED_KINDS` list.
  `env_var_offer_for_entry` decides the `provider add` offer: the kind's var
  only for a cloud-less entry whose `base_url` is exactly that vendor's https
  host. Suggest-only: never reads the environment, never auto-routes
- `src/commands/provider_add/mod.rs` -- `routectl provider add` entry +
  orchestration: the `ProviderAddArgs` flag surface, the injectable `AddIo`
  seam (stdin / hidden prompt / env offer / oauth login) with production
  `RealAddIo` (std + rpassword + the `login` command) so the pipeline is
  testable without a TTY or a browser, and `run`/`run_with_io` -- adds or
  overwrites a `[providers.<name>]` block (same-name overwrite requires
  `--overwrite`; `--yes` skips the egress-defining confirmation) through the
  same single write-path (`edit_config_toml`) as `config set`, via the shared
  `edit_pipeline`. ORDER discipline: the ref STRING is computed pre-confirm;
  the actual `put`/login runs AFTER the high-consequence confirm and BEFORE
  the locked write, so a declined confirm captures nothing and the advisory
  lock is never held across a prompt/login/env-probe/put. A post-capture write
  conflict reports an explicit recovery (secret/login persists, config
  unchanged); after a login it names the exact `provider add --login
  [--label] [--pool]` rerun command (built with `commands::rerun`). With
  `--pool` the entry and its pool edit are one candidate and one write. Emits ONE value-free audit event
  (surface/verb/name/kind/credential class -- never the value or full ref);
  owns `AddResult` {Written/NoChange/Aborted/Rotated} and the pinned
  `credential rotated; config unchanged` line. Also owns the accepted
  `FORMAT_VALUES` / `AUTH_VALUES` / `LOGIN_VALUES` and the
  `KIND_REPLACED_MESSAGE` refusal for the retired `--kind`
- `src/commands/provider_add/build.rs` -- provider-entry construction from
  args: `build_entry` resolves exactly one of `--format` (with its carrier:
  `--base-url` or the format's default base, or `--region` for the inline
  AWS `cloud`; `--auth` or its `default_auth`) or `--login` (anthropic /
  codex via `ProviderEntry::for_managed_login`, `oauth://<vendor>[#<label>]`;
  `--label` and `--pool` only valid here, login deferred),
  then the direct api-key path (`resolve_secret` -> `env://` /
  `--secret-ref` verbatim / stdin / interactive, given the built entry) or
  `build_forwarded` (`anthropic-messages` with
  `credential = "forwarded"` and `auth = "bearer"`). Returns the
  `ProviderEntry` + credential CLASS label + the `PendingSecret` owed
  post-confirm
- `src/commands/provider_add/capture.rs` -- interactive/stdin secret capture +
  deferred execution: the `PendingSecret` enum {None/File/OAuth} and
  `execute_pending` (managed-store `put` / oauth login, run post-confirm),
  plus `capture_from_stdin` (piped `--api-key-stdin`; errors immediately if
  stdin is a TTY), `resolve_interactive` (`env_var_offer_for_entry` env-detect
  OFFER for the entry, never auto-routed, then a hidden `rpassword` prompt), and `capture_value`
  which opens the managed 0600 `file://` store ONCE and computes the ref via
  `ManagedSecretStore::ref_path` so the pre-confirm ref string and the
  post-confirm `put` share one canonical base
- `src/commands/provider_add/toml_edit.rs` -- config.toml provider-block (and
  optional pool) edit + commit: `provider_table` delegates to
  `provider_entry::provider_entry_table`; `Candidate` is the one edit
  (`apply` inserts the block, then the `--pool` join/create via
  `login_surface::apply_pool_action`; `render` prints both; `text` feeds the
  gate) and `plan_pool` picks the pool action; `commit` re-reads under
  the advisory lock + revision check and writes the same deterministic insert
  atomically through `routectl_router::edit_config_toml` (re-gated; a stale
  snapshot or gate failure writes nothing). The document parse and the
  `[providers.<name>]` insert themselves live in `edit_pipeline` -- shared with
  the login auto-surface
- `src/commands/init/mod.rs` -- `routectl init` guided first-run setup.
  Defines the interactive seam (`InitIo: AddIo` -- one fake drives every
  wizard prompt AND the inherited credential seams; `RealInitIo` delegates the
  `AddIo` half to `RealAddIo`), the `InitArgs` flag surface, the leaf types
  passed between steps (`Offer` + `OfferSource`
  {Oauth{vendor}/Env/Forwarded/ApiKeyPrompt} + `ModelWiring`;
  `Offer::provider_add_login` / `provider_add_format` map an oauth offer to
  `--login <its vendor>` and every other offer to its `--format`), the
  `CredentialCapture` choice enum {OauthLogin/ApiKey/Skip}, the single-sourced
  `next_steps` renderer (run-doctor hint + `SERVE_COMMAND` + sample curl,
  shared with a later doctor path) and its `SERVE_COMMAND`/`DOCTOR_NEXT_HINT`
  consts, and the command core: `run`/`run_with_io` (load-or-default config,
  probe the oauth store, compose the sorted offer inventory) plus the
  write-ordered `orchestrate` (scaffold fast-path vs guided wizard,
  `--forwarded` opt-in synthesis, the EMPTY-OFFER capture branch,
  `collect_answers` -> `build_plan` -> the ONE wizard-level ack ->
  `apply_plan`); the empty-offer branch closes the credential-less first-run
  dead-end: interactively it offers oauth login or a hidden api-key prompt
  (`capture_missing_credential` -> `offer_credential_capture`) and synthesizes
  ONE `Offer` (`OfferSource::Oauth`/`ApiKeyPrompt`) wired through the same
  `provider add` seams, while a `--yes`/declined run prints the actionable
  `missing_credential_next_steps` (`routectl login anthropic` / set
  `ANTHROPIC_API_KEY`, then re-run) and exits cleanly rather than surfacing
  the raw `MissingDefaultRoute`; `apply_plan` seeds a base config on a fresh
  machine, composes each provider via `provider add` (atomic + gated +
  idempotent), then the single models/aliases write, wrapping any post-ack
  failure with the explicit re-run recovery message (config on disk stays
  valid, captured credentials persist and are reused; the rerun is the exact
  `init` invocation via `commands::rerun` when it prints exactly). An existing config
  passes the shared `edit_pipeline::preflight` before any step reads it
  (`load_existing`, and the scaffold-vs-wizard branch)
- `src/commands/init/detect.rs` -- the detect step: `detect_offers(config,
  probes)` composes the sorted `Offer` inventory (deterministic `(source,
  kind, provider_name)` order), PURE (no lock/network/mutation, reads env +
  the passed config/probes only). Forks no new detection logic: the oauth arm
  feeds shipped local probes through `routectl_router::compute_activation`
  (the SAME inventory the server activation path consumes, one `Activated`
  entry of a `provider add --login` vendor -> one offer), the env arm reuses the conventional-var table
  (`ENV_OFFERABLE_KINDS` restricted to `anthropic-api`, offered only when
  `env_ref` resolves non-empty NOW), the forwarded arm keys off a `[mitm]`
  block's presence; `forwarded_offer()` is `pub(super)` so detection and the
  orchestrator's `--forwarded` synthesis name the provider/kind identically
- `src/commands/init/plan.rs` -- the wizard's PURE decision engine:
  `build_plan(&WizardAnswers, existing, offers) -> Result<WizardPlan,
  PlanError>` turns collected answers into the ordered `ProviderAddArgs` list
  (one per selected provider, `yes: true` since init owns the one ack), one `ModelWiring` per
  provider, and the single `aliases.default` nickname -- routing lands ONLY
  through `default_alias`. `selected_in_order` filters the canonical offer
  list for a total stable order; `assign_nick` picks the provider-name
  nickname disambiguated with a numeric suffix only against a same-plan
  collision or an existing `[models.<nick>]` targeting a DIFFERENT provider (a
  same-provider existing model is reused verbatim -- the byte-identical
  re-init contract). `PlanError`
  (`MissingModelId`/`MissingDefaultRoute`/`DefaultRouteNotSelected`) is typed
  + actionable, surfaced before any side effect
- `src/commands/init/scaffold.rs` -- the `--scaffold` fast-path plus the
  wizard's fresh-machine seed. `scaffold_fresh` drops the committed starter
  `examples/config.toml` (single-sourced with `config example` off the one
  `EXAMPLE_CONFIG` embed); `scaffold_seed` lays down the minimal
  `version`-only anchor
  the wizard needs on disk before `provider add`/the final write can edit
  through the one write path. Both go through `scaffold_from_text`:
  shared-gate-validate the text, then publish through
  `routectl_router::write_config_new` (no-clobber, never replaces a file;
  `map_create_error` folds `ConfigCreateError` onto `ScaffoldError`),
  so neither a gate failure nor a mid-write error leaves a partial/invalid
  file and a racing file routes to the typed `ScaffoldError::AlreadyExists`
  the orchestrator matches onto the existing-config walk (`ScaffoldError`:
  `AlreadyExists`/`Gate`/`Io`)
- `src/commands/init/write.rs` -- the ONE final init config write:
  `commit_models_aliases` re-reads `config.toml` under the advisory lock +
  base-bytes revision check and commits the deterministic
  `insert_models_and_default_alias` (each `[models.<nick>]` block = `provider`
  + `upstream` only, no serde defaults; `aliases.default = <nick>`) atomically
  through the shared `routectl_router::edit_config_toml`, mirroring
  `provider_add`'s insert+commit exactly. Idempotent: `EditOutcome::Unchanged`
  (nothing written) only when every planned model block AND the default alias
  already match byte-for-byte; a partial match writes the missing pieces while
  leaving matching ones untouched. A stale snapshot or a gate failure writes
  nothing
- `src/config_classify.rs` -- pure config-diff classifiers shared by
  hot-reload logging and `config set/unset`:
  `collect_restart_required_changes(prev, next)`
  (bind/listener-auth/body-limit, `usage.db_path`,
  `usage.retention_days`, `[mitm]`, and per-provider `codex_version` -- all
  startup-only state; `codex_version` is stamped into the process-global codex
  identity once at boot) and `collect_high_consequence_changes(prev, next)`
  (each provider's egress-defining projection `ProviderIdentity`: `format`,
  `base_url`, `cloud`, `credential`, `auth`, `account_id_ref`,
  `cloud_project_id`; plus pool `members` -- a membership edit repoints
  traffic onto a different account's credential; the
  confirm-before-write set. `[mitm]` names no egress. A pool's `seat_selection`
  reorders members without changing which credentials are in play, so it is
  not in the set). A coverage-tripwire test walks the schema's
  top-level properties and fails on any unclassified new `Config` section; the
  `[capability]` section classifies as plain hot-reloadable (neither
  restart-required nor high-consequence) and `[pools]` as high-consequence
  beside `[providers]`
- `src/config_folder.rs` -- the refusal for a config left only in an old
  folder: pure `legacy_config_dirs(appdata, home)` (every candidate in
  checking order, `<APPDATA>/routectl` when `APPDATA` is absolute, then
  `$HOME/Library/Application Support/routectl` when `HOME` is, chosen by
  variable on every OS, a folder both name listed once, each a
  `LegacyConfigDir` with a home-free `display`), `legacy_config_dirs_from_env`,
  and `refuse_stranded_config(new_cfg, &[LegacyConfigDir])` (no refusal when
  `new_cfg` exists, else the first candidate holding `config.toml` or failing
  `symlink_metadata` wins; a dangling link counts as present), which `main.rs`
  `run()` calls once before dispatch for a config-reading subcommand unless
  `--config` / `ROUTECTL_CONFIG` names the file. `ConfigFolderError`
  (`Stranded` / `Inspect` / `NoFolder`): the first two name both paths and say
  routectl moved nothing; `NoFolder` asks for `HOME` or `--config`
- `src/derived_path.rs` -- the refusal of an empty config-folder default
  (`[usage] db_path`, `[mitm] cert_dir`) where the path is consumed:
  `require_serve_paths` (serve start, before the usage writer and CA),
  `usage_db_path(explicit, &Config)` (the usage commands; `--db` wins),
  `require_mitm_cert_dir` (`rc`). `NoConfigFolder { key }` renders
  `no config folder for <key>: set HOME, or set <key>`
- `src/lane_cell.rs` -- the one `(learned lane, capability)` cell builder for
  the read-only surfaces (the doctor capability matrix, the `/status/health`
  learned rows and the `/status/models` lanes). `lane_metas(&Config, entries)` builds the
  lane rows sorted by lane key (the router's `LearnedLaneProjection` together
  with unrouted learned keys, each `LaneMeta` carrying its provider entry, upstream, kind and mapped
  models); `resolve_cell(meta, capability, &CellSources) -> LaneCell` gathers
  every tier's inputs (`operator_pins_capability` per nickname,
  `OverrideRegistry::resolve`, `LearnedInput::from_entry`, the snapshot's
  `LearnedRefusalAnswers` for a learned refusal,
  `beta_seed_state_for_key` over the snapshot's seed-clear markers,
  `CellContext::for_lane`) and runs the router's
  `resolve_display` once per nickname. `LaneCell::{shown, layer, action,
  overrode_layer, refusal_effect, nicknames_agree}` give the lane-wide view, each
  `None` when the nicknames disagree (`Shown` carries the learned `evidence` grade);
  `is_restricted` holds when a learned refusal or an operator override restricts the
  capability for any nickname (an override read through the router's `dispatch_carries_out`);
  the shipped seed and what the lane's format cannot carry never count.
  `LearnedCeiling::of(entry)` decodes a learned output ceiling with its
  `usable` flag from the router's `learned_ceiling_is_usable`, independent of
  the cell's action. `resolve_entries(&CellSources) -> Vec<ResolvedEntry>`
  resolves every resident entry on its own lane row (entry plus lane-wide
  action, layer, overrode_layer, and `value` from `encoded_value`, the
  verdict's `shape:<v>` / `ceiling:<n>` token). `resolve_lanes(metas,
  columns, &CellSources) -> Vec<ResolvedLane>` resolves every column on each
  ROUTED lane into owned `ResolvedCell`s (capability, shown, action or
  `mixed`, refusal effect, `is_restricted`, layer, the resident entry). `entry_stamps` maps a
  learned entry's
  instants to epoch ms through the pinned `(now, now_ms)` anchor, and
  `lapse_deadline_ms` gives a negative's runtime lapse instant (decay
  deadline, or `RECHECK_BACKSTOP` past it when re-check owned)
- `src/local_time.rs` -- `LocalZone` (`load`, `utc`, `offset_at`, `to_local`,
  `now`, `at_unix_ms`, `resolve` -> `CivilInstant`; `from_posix_tz` is
  `cfg(all(test, unix))` and returns `Option`), `TextLayout`, `calendar_text`,
  `local_text`, `format_minutes`, `midnight`, `unix_ms`: the
  one owner of instant <-> local wall-clock conversion and of the date-time
  text layouts (local and UTC). Zone rules from tz-rs on Unix, the OS per
  instant on Windows; loaded once per command or request
- `src/log_sink.rs` -- the production tracing sink: `subscriber` (the one
  builder `main` installs via `init`) and `EscapingFields`, the field
  formatter that escapes control, format, separator and default-ignorable
  characters (`needs_escape`, per `routectl_core::is_hidden_or_control`).
  Span close lines are written only when the filter lets some target log at
  DEBUG or finer
- `src/nodelay.rs` -- `send_at_once`: sets `TCP_NODELAY` on a connection, for
  the main listener, the proxy's accepted connections and a tunnel's outgoing side
- `src/test_child_tests.rs` -- (`cfg(test)`) re-exports `in_child` /
  `is_child` from `routectl-testkit::child_process`; `current_thread` drives
  an async body
- `src/test_tz.rs` -- `in_zone(tz, module, test, body)` (`cfg(test)`): runs a
  test body in a child copy of the test binary with `TZ` set, so a local-time
  assertion is pinned to a named zone without touching the shared process
  environment; `eastern`, `midnight_dst` and `posix_tz` build the POSIX TZ
  strings the zone-pinned tests use
- `src/test_usage_dir.rs` -- `usage_dir()` (`cfg(test)`): a fresh usage-ledger
  dir under the testkit temp reaper's per-process dir, for fixtures whose
  writer thread may open the DB after the test's own scope has ended
- `src/commands/test.rs` -- `routectl test <target>` one-shot completion
  against an alias or model nickname, expanded as dispatch does; a note on stderr
  names the chain's models that could not be built (`report_unbuilt_chain_models`)
- `src/commands/prompt_size.rs` -- `routectl prompt-size --alias <X> --request
  <fixture.json>` offline report of a request fixture's per-tier (SYSTEM /
  TOOLS / MESSAGES / TOTAL) byte + approx-token footprint and the projected
  auto-emit decision (caller-supplied / would-inject / globally_disabled /
  no_capability / volatile_vetoed / indeterminate) + reduction outcome. Pure
  `build_report(&ChatRequest, Option<bool>, auto_emit_enabled: bool,
  reduction_enabled: bool) -> Report`; the auto-emit and reduction projections
  reflect the current `[cache]` / `[reduction]` config switches; config-only
  alias->provider cache-capability resolution (no secret resolution, no
  provider build, no network) through the router's own
  `resolve_alias_value` + `alias_steps` (the first nickname of the first
  step). Runs the same cheap config guards as `test`.
- `src/commands/login.rs` -- `routectl login <provider> [--label <name>]
  [--yes]` runs the OAuth 2.0 PKCE flow (anthropic, codex), persists tokens via
  `OAuthStore`; `--label` registers an additional seat without overwriting the
  default; `--print-url` headless flow guarded against providers without a
  paste-back landing page. `ConfigSurface<'a>` is the caller's choice of what
  happens after the token lands: `Auto { config_path, yes }` (main.rs) drives
  the `login_surface` auto-surface, `Skip` (provider add's `RealAddIo::login`)
  only prints the pasteable entry -- a config-writing login there would
  invalidate provider add's own byte snapshot. `Auto` carries the path, so a
  `Skip` caller cannot supply a placeholder one. `run` is a thin wrapper over
  `run_with`, which takes the store-open-and-login step as an async closure
  (the test seam). Under `Auto` with a `--label`, `run_with` asks
  `login_surface::label_name_refusal` BEFORE that step and returns an error
  naming the label rule (nonzero exit, nothing stored, no browser) when the
  plan would refuse the label for its name; the label is named only when it
  prints exactly and holds no backtick, and no full command line is printed
  (the label to use instead is the user's choice)
- `src/commands/login_provider_block.rs` -- the ready-to-paste
  `[providers.<name>]` entry for a logged-in seat, built by
  `ProviderEntry::for_managed_login` (`credential` via `SecretRef::Display` so
  a `--label` seat keeps its `#<label>`). The entry NAME delegates to
  `seat_naming::account_entry_name`, so the printed name and the name a config
  write picks are one string (falling back to the plain label-suffixed
  derivation only when the convention refuses a token). `entry_table` and
  `render` both go through `provider_entry`, so the printed block is the
  written table; `with_entry_name` renames the key when the config being
  edited is the naming authority. `required_auth_fields(oauth_id) ->
  RequiredAuthFields { format, auth }` exposes what an entry MUST carry, for
  the auto-surface's drift check. Mutates no config and emits no credential
  material
- `src/commands/login_surface.rs` -- login's config auto-surface, pure planner
  plus the confirmed write. `ref_matches(&Config, &SecretRef)` finds the
  entries already
  consuming a seat's credential through `secret_uris()` -- reconciliation is by
  REF, never by generated name, so an operator's hand-named entry is grown
  rather than duplicated. `plan(&Config, family, label) -> SurfacePlan`
  implements the resolution table: 2+ ref matches refuse and name the
  candidates; one match already pooled plans `Nothing` (a pinned pool adds a
  note and is never auto-joined, and an entry listed by 2+ pools refuses rather
  than letting map order pick a holder); one match outside a pool joins the
  family's single growth pool or creates one -- derived from
  `growth_pools_for_family` DIRECTLY, never through the convention's
  default-seat placement, so an unrelated entry squatting `<family>-default`
  cannot turn a determined join into a pool creation; zero matches add the
  account entry too. `SurfaceWrite.pool` is an `Option<PoolAction>`: the
  pinned-pool invariant holds on EVERY arm, so a family pool that exists
  without `accepts_new_logins` yields no pool action at all (the account entry
  still surfaces, the membership list and the absent marker are left exactly as
  written, and `note` carries the reason). `plan_new_seat` reports `None` for
  both "no pool" and "pinned pool", so `pool_action_for_new_entry` consults
  `plan_pool_materialization`'s `pool_exists` to tell them apart -- conflating
  them is what silently grew a migrated (unmarked) pool and flipped its marker.
  `SeatNamingError` surfaces verbatim, and a matched entry
  whose required auth fields drifted refuses naming the FIELD NAMES only. `render_delta` is THE
  renderer for the shown diff, the decline print and the recovery block --
  typed plan data only, never a byte diff -- writes
  `accepts_new_logins = true` ONLY on a pool the plan creates, and renders no
  pool block at all for a skipped pool half. `surface(path,
  family, label, yes) -> SurfaceOutcome` owns the confirmed write: byte
  snapshot -> `plannable` (UTF-8, `edit_pipeline::preflight`, parse,
  `config::validation_report`; an invalid snapshot is skipped with its
  findings, never planned around) -> plan -> print the delta (`--yes`
  bypasses the PROMPT, never the print) -> `confirm_high_consequence` ->
  `edit_config_toml` against that exact snapshot (`apply_delta` mirrors
  `render_delta`, so the shown TOML and the written bytes cannot disagree; a
  join copies the pool's explicit cloak keys onto the entry). `join_action`,
  `render_pool_block` and `apply_pool_action` are `pub(crate)` so
  `provider add --pool` plans, prints and writes the pool half identically.
  Exit contract: decline / any refuse / pinned pool / `Nothing` / no config
  file / an unwritable, unparseable or invalid config are all `Ok` VALUES (login
  succeeded, the credential is stored); only a failure AFTER acceptance is
  `Err`, whose message states the credential remains stored and was never
  rolled back, names the exact `login` rerun (`commands::rerun`), and
  carries the same `render_delta` as a recovery block. A
  snapshot conflict NEVER retries against fresh bytes.
  `label_name_refusal(path, family, label) -> Option<SeatNamingError>` is the
  second reader of the file: the same snapshot, `plannable` and `plan`, run
  read-only before a login, returning only a label-name refusal (an unusable
  label character, or the reserved label); every other plan or skip is `None`,
  so a seat an entry's ref already names is never refused. Every message here is
  path-FREE (`write_failure_class` maps each `ConfigWriteError` variant to its
  class; the unreadable skip reuses `parse_error_redaction::CONFIG_UNREADABLE`)
  -- login resolves the config path itself, and its output gets pasted into bug
  reports
- `src/commands/login_surface_availability.rs` -- what is still missing between
  a seat config reaches and traffic arriving: two boolean scans over the typed
  config behind `availability_gap(config, entry, Option<pool>)`, reported after
  a committed write and on the `Nothing` path. No model names the entry or its
  pool -> the `[models.X]` shape (pointing at the POOL when pooled, with the
  upstream id left a placeholder -- never guessed); models exist but no alias
  chain reaches them -> the `[aliases]` gap, or a rename when every model has an
  alias key's name. Availability only, never routing
  advice
- `src/commands/logout.rs` -- `routectl logout <provider> [--label <name>]` --
  removes one seat (`--label` removes only the named seat; no label removes
  the default) from the credentials store; first-time logout reported but not
  an error
- `src/commands/refresh.rs` -- `routectl refresh <provider> [--label <name>]`
  -- forces a refresh of one seat through the per-seat single-flight gate,
  regardless of expiry. `run` takes the chosen config path only to name it in
  the rerun; it never reads or writes config. `refresh_with` runs against an
  already-open store; a failure only a fresh login cures appends the exact
  `routectl login` rerun for the same seat (`rerun::seat_login_command`)
- `src/commands/whoami.rs` -- `routectl whoami` -- prints OAuth seat state
  grouped by provider (default seat as `<provider> (default)`, labeled seats
  as `<provider>#<label>`), each with its own expiry; exits 0 when at least
  one seat is logged in, 2 otherwise; each provider and label through
  `render_operator_text`. `run` takes the chosen config path only
  so an expired seat's login hint (`commands::rerun::seat_login_hint`) names
  that seat's `--label` and a non-default `--config`
- `src/commands/rerun.rs` -- the literal rerun command a failure message
  prints: `RerunCommand` builds `routectl [--config <path>] ...` word by
  word, each operator-written value one exact shell word, and voids the
  whole command when a value has no exact printable form (control
  character, non-UTF-8 path); `chosen_config_path` leaves the default file
  unnamed; `instruction` falls back to "re-run the same `...` command";
  `seat_login_command` builds `routectl [--config <path>] login <provider>
  [--label <name>]` for one stored seat (`None` when it has no exact
  printable form) and `seat_login_hint` wraps it as "run `...` <purpose>",
  else the caller's sentence naming no command (it applies
  `backtick_quotable` itself, which drops a command a backtick quote would
  cut). `no_exact_login_sentence` picks that sentence from two inputs:
  `inexact_part` (`InexactPart`: the label, the config path, or neither,
  with a provider that has no exact form checked first) and the
  `SeatSurface` it is shown on (`Configured`, `Listed`, `Unused`,
  `UnusedLogout`, `ConfigUnloaded`), through the `no_exact_command_sentence`
  table over the `NO_EXACT_*` constants; only the label sentence for a
  configured seat (`NO_EXACT_LOGIN_COMMAND`) says where to delete and retype the
  label.
  Used by `login`, `refresh`, `whoami`, `provider probe`, doctor's config,
  auth and unused-seat sections, `SeatFix`, `provider add --login` and `init`
- `src/commands/seat.rs` -- shared `--label` handling for the seat-aware
  OAuth commands: `validate_label` (rejects empty/whitespace labels,
  mirroring the `oauth://` ref parser) and `shell_word` (one POSIX shell
  word for a printed command; used by `login`, `refresh`, the login surface
  and `commands::rerun`)
- `src/commands/seat_report.rs` -- shared OAuth seat-pool report: pure
  `pool_rows(config, Option<&[seat_key]>)` joins every `[pools.<name>]` block
  against its members' refs (`PoolRow`/`PoolMember`/`PoolHealth`
  Ready/Degraded/Unusable/Unknown), and `stored_seat_pool_rows` joins every
  provider entry's `oauth://` refs (walked via `secret_uris`, the same basis as
  the orphan scan, a ref to an unknown login provider left out) against a
  stored-seat-key snapshot (`None` = store
  unreadable -> `SeatCount::Unknown`), each `SeatPoolRow` carrying
  `pool: Option<String>` for the block claiming its entry. `describe_pool` and
  `describe_row` are THE two sentences both doctor and `config check` render (a
  ref pins exactly ONE seat -- the default for a bare ref -- so the strategy is
  stated on the POOL, never on a standalone entry); `seat_pool_lines` renders
  the check block (pools first, then only the entries no pool claims) and
  `selection_label` names each strategy. `seat_reference_is_stored` is the
  presence half of the same join, read by `config check`'s secret-ref
  validation so its warnings cannot disagree with the block printed above them.
  Signatures take seat KEYS only, never
  a `TokenRecord`, so token material cannot reach the render; labels, pool
  names and entry names go through `routectl_core::render_operator_name`
- `src/commands/pricing.rs` -- the CLI's shared cost-pricing seams.
  `PriceSnapshot` (`pin(&PriceBook)` = the book's current refreshed table plus
  `shipped_table()`; `from_tables` for tests) is the price-table pair one cost
  read resolves against, and `default_price_book()` is the `PriceBook` over
  `<config_dir>/prices.json` (an empty path, read as not found, when no config
  folder resolves) that `routectl usage` pins once per run and
  `AppState.prices` shares with the status surface. The rest are
  `pub(super)` (visible across the `commands` tree, nowhere else).
  `rates_from_pricing(&PricingConfig) -> Rates` is the ONE carry
  onto the usage leaf's rate struct, read by the usage report; it lives CLI-side because `Rates` belongs to `routectl-usage`,
  a zero-dep leaf the router must not depend on, and both units are already
  per-million, so it is a field-for-field carry with `reasoning_per_mtok` left
  unset for the caller that knows a row's reasoning structure.
  `is_subscription(config, target)` is THE managed-subscription predicate
  (`credential` starts `oauth://`; `auth` deliberately not consulted).
  `target` may be a provider entry OR a pool -- `[models.X] provider` resolves
  against both in one namespace -- and a pool answers from its members, so a
  pooled model is not misreported as unpriced. It describes the current config,
  for doctor's `derive_pricing_rows` and the Accounts panel's subscription
  flag; recorded usage is classified by its own `CredentialSource`.
  `rate_covers(Option<f64>)` is the one completeness predicate (a present,
  non-negative rate; a known `0` counts). `missing_equivalence_dimensions(&PricingConfig) -> Vec<String>` is the
  DIAGNOSTIC half of the equivalent's complete-or-absent gate: the same
  `rate_covers` rule `usage::uncovered_used_dimensions` applies, minus
  the token counts, returning the labels (`input`, `output`, `cache read`, and
  `cache write <duration>` for 5m, 1h and every other priced lifetime) that do
  not resolve; `dimension_label(PriceDimension)` is the one spelling of those
  labels, shared with the usage report's missing-price lists and doctor's
  price fields; `price_config_key(model, label)` (`pub(crate)`) inverts a
  label back to its dimension and names the dotted
  `models.<model>.pricing.<field>` key, `None` for a label naming no rate or a
  model that is not a TOML bare key. `cache_write_spelling_conflicts` lists the lifetimes a pricing
  block prices under both its legacy key and `cache_write_per_mtok` at
  different values (the legacy key wins), for doctor. Reasoning is not among them --
  a disjoint-reasoning row bills thinking at the OUTPUT rate. Consumed by
  doctor's `missing_price_clause` and `subscription_detail`
  (`sections.rs`).
- `src/commands/usage.rs` -- `routectl usage` read surface over the usage DB
  (read-only). Calendar windows (`--today`/`--this-week` (Monday-start ISO
  week)/`--this-month`), the trailing `--last-24h`/`--last-7d` (exact durations
  ending now, never zone-adjusted) and `--all`, flattened from
  `UsageWindowArgs` into one `WindowFlag`, plus ad-hoc `--since D [--until E]`
  ranges, computed in LOCAL time against an injected `&LocalZone` and
  `OffsetDateTime` `now` (`window_bounds`, `since_bounds`); no flag + no `--since` prints a multi-window summary.
  `build_window_report` runs the SAME grouped `routectl_usage::query`
  `/status/query` serves, grouped by `--by` (a `GroupDim`: any token of the
  shared grouping list, model when absent; every report ends with a `total`
  row kept apart from the groups) under a far-off read limit, and renders
  the query's `QueryMetrics` per `DisplayRow` (the
  `--detail` TTFT and latency percentiles are the query's own nearest-rank
  p50/p90/p99 fields, labelled through the same
  `QuerySpec::group_label`), so the CLI and the
  endpoint cannot disagree on a figure. Each fine row is estimated through
  `cost_for_row(config, &PriceSnapshot, row)`, the pricing closure shared
  with `/status/query`: the row's recorded `CredentialSource` picks the
  `RowCost` arm, never the current config, and every source prices its summed
  tokens via `routectl_router::prices::effective_pricing` ->
  `rates_from_pricing` -> `estimate_cost_tokens`. The
  `PriceSubject` is the row's served model, served provider entry (never a
  pool) and upstream, with the PERSISTED `provider_kind` selecting a
  first-party table provider only when that entry is gone from config or is of
  another kind; per field `[models.X.pricing]` > refreshed > shipped >
  unknown, and no price at all leaves the row with no amount. `run(config, args)` pins
  one snapshot from `default_price_book()` per process. Reasoning tokens are
  priced from the row's PERSISTED `provider_kind` (disjoint for `gemini`,
  subsumed in the output count for every other kind), never from current
  config, so re-kinding a provider in place cannot reprice history; a row whose
  kind is absent AND that reported nonzero reasoning fails CLOSED with no
  amount rather than guessing a structure. Every source shares ONE body,
  `complete_price` (rate resolution, reasoning structure, `price_row` token
  math), so no two sources' estimates can disagree on
  basis. It returns a `RowPrice`: `Complete` when every used dimension has a
  rate (a known `0` is a price); `Covered` when the row's ONLY gap is cache
  writes of no reported lifetime (`LifetimeCoverage::Remainder`) and it used
  some other dimension, the covered part priced as a subtotal (a `PricedPart`
  row, or the amount of a row of another source) still naming
  `UNKNOWN_LIFETIME_LABEL`, which no rate ever prices; else `Absent` (any
  other missing rate per `pricing::rate_covers`, a split summing above its
  total, or reasoning of an unknown structure withholds the whole figure).
  The missing labels (`dimension_label` spellings plus the unknown-lifetime /
  unknown-reasoning labels) are what `RowCost` carries into
  `QueryMetrics::missing_price_dimensions`. `cost_cell` renders the
  query's `credential_sources` in one cell: the configured-credential amount,
  then `sub` (managed login), `client` and `unknown`, each marked `~$` or left
  as its bare word when it has no amount (a managed login alone with none reads
  `n/a (subscription)`)
  (`$5.00 (+sub ~$12.34, +client ~$4.00)`, `n/a (sub ~$12.34)`), never summed;
  `partial` marks a cell that shows an amount while `missing_prices` is not
  empty. Every
  amount goes through `money_text`, the dashboard's precision
  (`0.00`, cents at a dollar and above, tenths of a cent below, a non-finite
  amount as `-`, an exact tie rounded away from zero like `toFixed`). Every operator- or ledger-sourced string printed to the terminal
  (group labels, seat / quota tokens, reduction decision tokens) passes through
  `routectl_core::render_operator_text`,
  which strips control characters and escape sequences. Quota lines print only
  for seats `AccountIdentities::from_config` lists (`configured_quota`), each
  the last recorded reading with its age (`read=`) and the reset of the window
  `utilization=` measures (`matching_reset`, `-` when that one is not known).
  `--detail` adds the `cost`, `ctx_peak`/`ctx_avg`, `cache_wr` (write total
  of every lifetime), `ttft_p50`/`ttft_p90`/`ttft_p99`, `tok/s` and `srv_tools`
  columns (`DETAIL_HEADERS`) and two summary lines (window TTFT p50/p90/p99,
  throughput, streaming share; end-to-end latency p50/p90/p99 over every
  request sent); cache hit renders through `cache_hit_text` (exact 100 reads
  `100%`, above 99 one decimal rounded down, else a whole percent), plus
  `render_reduction`: the lossless-minifier outcome
  block (per-decision histogram, summed raw counters, read-time-derived
  `bytes/4` token estimate) which renders NO ratio and NO cost figure and
  always carries the usage-channel drop-counter validity caveat, and which
  flags a nonzero rejected count as a minifier defect rather than headroom, plus
  `render_cache_decisions`: the cache-breakpoint block (per-region
  emitted-of-decided counts and the prefix-epoch stable/rewritten/reseeded
  breakdown), suppressed entirely on a window with no decision and no
  classified epoch. Both the per-group `hit%` and the
  footer's cache hit read the query's token-weighted `cache_hit_pct` (absent
  renders `-` / `n/a`, never `0%`), so the report and the endpoint share one
  rule. The footer also reports client disconnects (with the pre-dispatch
  share) and cancellations. `OpenError::NoData` -> friendly stdout + exit 0;
  `VersionTooNew` -> hard error. Also the project's LOCAL-CALENDAR AUTHORITY for the read surfaces:
  beside the window math it owns `MAX_BUCKETS` and `resolve_bucket(zone, unit,
  from_ms, to_ms, first_row_ms, now)`, the pure DB-free resolver `/status/query`'s series mode
  calls -- it re-anchors an all-time window to the earliest row's local midnight
  (clamped never below the window's own lower bound), then widens the requested
  `hour`/`day` width by a whole multiple (i128 intermediates) until the count fits
  the cap, so the grid always covers the window and never exceeds it. The
  footer carries the window's `walk:` line (`render_walk_line` over
  `observation_totals`, marked a lower bound when the ledger recorded a gap)
- `src/commands/opening_accuracy/mod.rs` -- `routectl usage
  --opening-accuracy`, the read-only context meter release-gate report over an
  explicit window: builds `OpeningAccuracyReport` from
  `routectl_usage::for_each_stream_extra` over the Anthropic ingress id. Every
  streaming row is exactly one of legacy / unclassifiable (fixed kind) / no
  opening / known (closed-set source), also per lane; the anchored cohort is
  exactly the `opening_source = anchor` rows; unverified terminal reports are
  counted for every outcome, globally, in the cohort and per lane. `run`
  returns the `Verdict` whose `exit_code` `main.rs` exits with. Tests:
  `report_tests.rs`, `verdict_tests.rs`, `render_tests.rs` over
  `test_fixture.rs`; the restart boundary is
  `handlers/opening_accuracy_boundary_tests.rs`, the process exit statuses
  `tests/opening_accuracy_exit.rs`
- `src/commands/opening_accuracy/test_fixture.rs` -- shared ledger-row
  fixtures for the report's unit tests, built from the producer's label
  constants: the hand-computed mixed fixture, lane tuples, `with` for a
  single-key edit
- `src/commands/opening_accuracy/classify.rs` -- one row's `extra` (capped at
  16 KiB before parse) read through the producer's `opening_diagnostics` keys
  and closed label sets: an exact `anchor` source is a known anchor whatever
  its marker; any other row needs a consistent marker and a closed-set source
  or is unclassifiable; legacy only when no producer key is present. Unknown
  reason/terminal labels map to `<unrecognized>` and a field defect; names each
  anchored non-pass against the cache-inclusive `terminal_input`, in integers
- `src/commands/opening_accuracy/verdict.rs` -- `Numerical` (integer
  `pass * 100 >= 95 * anchored`, `Insufficient` at zero) folded with legacy
  completeness, the data-quality veto and backend provenance into `Verdict`
  (`Pass` exit 0 only; `Fail` 1, `Insufficient`/`NoLedger` 2, `Indeterminate`
  3, `BackendPending` 4, `ERROR_EXIT_CODE` 5)
- `src/commands/opening_accuracy/lane.rs` -- the lane key
  `kind:provider/model@upstream` from persisted columns, each component
  printable ASCII and bounded, so repoints split and no value can add a line
- `src/commands/opening_accuracy/render.rs` -- ASCII rendering: reconciliation,
  defects, unverified counts, cohort and rate, error buckets by source,
  cold-start buckets, lanes, then exactly one `verdict:` line and
  `PROVENANCE_NOTICE`; the title is sanitized to one line
- `src/commands/prices.rs` -- `routectl prices refresh [--from <url|file>]`:
  the only network path for prices. Its own reqwest client (no default
  headers, no cookie store, redirects off with a 3xx rendering only the
  Location's `scheme://host[:port]`, 5 s connect / 15 s total, userinfo removed from the URL)
  or a bounded file read (metadata length plus `take(limit + 1)`), both capped
  at `prices::MAX_INPUT_BYTES`; converts through `prices::from_models_dev`,
  then writes `<config_dir>/prices.json` by same-directory temp, fsync,
  rename, dir fsync (on Unix a failed dir fsync logs a WARN with its error kind);
  with no config folder it fails with `PricesError::NoConfigFolder` and writes
  nothing. Logs the URL without userinfo, query or fragment; output
  is counts and the table date. Tests in `prices_tests.rs`
- `src/commands/probe/mod.rs` -- `routectl provider probe [<name>]` (`run`):
  the read-only reachability report; a config file that is there but does not
  load is its redacted error and exit 1, no file reads as no providers
  (`load_config_or_default`). `probe_all(config, store, seats, now,
  deadline)` is the orchestration doctor reuses (`probe_default_stores` /
  `probe_stores_at` open the stores); `oauth_entry_outcome` / `own_seat_probe`
  judge an `oauth://` entry by its own seat in `read_stored_seats_at`'s strict
  read; `probe_finding(name, &ProbeOutcome, login_hint)` + `login_hint_for` are
  the outcome->finding seam doctor's probe section shares
- `src/commands/probe/fixture.rs` -- `cfg(test)` `Seat` + `seed_seats`: a
  0600 credentials.json holding made-up tokens for the seats a probe or
  doctor test needs
- `src/commands/doctor/mod.rs` -- `routectl doctor` entry (`run`) + report
  assembly. Read-only posture: config, credentials and usage DB are
  byte-identical after a doctor run; beside the gather it reads the
  running daemon's needs-attention list (`daemon_attention`) and its learned
  model restrictions (`daemon_model_access`) once each, which never feed the
  exit code. The aggregator is a
  FIXED ordered `SECTIONS` sequence of pure `fn(&DoctorContext) ->
  Vec<Finding>` producers (`inventory`, `version`, `config`, `auth`, `pools`,
  `seats`, `secrets`, `probe`, `capability`, `pricing`, `knobs`, `tuning`) -- one
  extension point per
  new section (producer + `section_title`); `NO_NETWORK_SECTIONS` is that list
  MINUS `probe` for the offline status surface. `DoctorContext` (plus the
  `CapabilityInputs` config-unavailable line, the `CapabilityMatrixSource`
  availability tri-state -- `Available { entries, refusal_answers, now, now_ms, .. } | Empty |
  Unavailable(class)`, consumed by the capability matrix panel -- the
  `PricingRow`s (resolved prices, their `PriceSources` and the
  `PriceTableDates`, plus the subscription class), the `KnobRow`s (the
  model's `FillCeiling`, lowered by a resident learned ceiling), the leftover
  catalog files present in the config folder (`LEFTOVER_CATALOG_FILES`) and the
  legacy folders) holds every
  read-only input, gathered once. `build_report`/`build_report_no_network` run
  the producers over a context, flatten, and deterministically sort (section,
  name, status) via `build_report_over` into `DoctorReport { schema_version,
  findings, panels }` (the number and its per-bump history live on the
  `SCHEMA_VERSION` const's own doc comment; UNSTABLE pre-1.0: a removed or
  renamed field or a changed meaning bumps it, an added one does not, and the
  `--json` `attention` and `model_access` members never do); `run` joins the gather with the
  daemon read (`AttentionRead`), renders human (`render_human_with_attention`)
  or `--json` (`report_json::to_ascii_json`) and returns `overall_exit` of the
  findings alone. Data
  collection lives in `gather.rs`, the section producers in `sections.rs`, the
  capability matrix panel builder in `matrix.rs`, human rendering in
  `render.rs`. `run(config_path, legacy_dirs, json)` takes the old config
  folders to list; `DoctorContext::legacy_folders` drops `Absent` folders and
  holds one `LegacyFolder` (`Entries` / `InspectError`) per old folder that
  still holds files or could not be listed
- `src/commands/doctor/attention.rs` -- pure needs-attention builder: plain
  snapshots (`AttentionInputs`, `now_ms` an input) -> active items of the
  closed `AttentionKind` list, each with severity, plain-words cause, raw
  token, fix and view target. Open circuits on two or more routes of one
  provider entry with the same last outcome fold into one `provider_failing`
  item (subject `<entry>/<outcome>`, its route keys in `targets`); a route
  behind a blocked account is subsumed by that account's item;
  `cause_key_for_route` names the item key covering a route (for the models
  panel). `pool_empty_key_naming` maps a pools-section doctor failure to
  its `pool_empty` key for both the builder and `attention_memory.rs`.
  An open circuit whose window has lapsed reads "retrying"
  (`RETRYING_SUFFIX`), which `AttentionItem::into_recovered` strips.
  `Attention::from_items` folds any item list
  (active or recovered) into `{verdict, counts}`; `credential_cause` is the
  shared plain-words credential wording. No I/O, clock or state
- `src/commands/doctor/attention/model_load.rs` -- the `model_not_loaded`
  item: `LoadFailureSnapshot` (the router's `ModelLoadFailure` with its
  entry's account and `SeatFix`) -> one item per provider entry and `LoadFailureCause`
  (`model_items`), each cause's words and fix, whether the item links to
  Accounts (`view_of`), both wordings of an item over several models
  (`several_failed`: the item's cause and the verdict's), and
  `names_unloaded_login`, which decides whether a failing refresh is folded
  into it
- `src/commands/doctor/attention/refresh.rs` -- a login whose token refresh
  fails: `RefreshFailure`, the words and the advice (`Remedy`) of each reason,
  and `failure_behind`, which decides whether a credential state is explained
  by it
- `src/commands/doctor/attention/request_limit.rs` -- the
  `request_limit_reached` item: the rule over the router's
  `RequestLimitStatus` and the item's words
- `src/commands/doctor/daemon_attention.rs` -- the running daemon's
  needs-attention list read over the wire: `fetch(&Config)` sends one
  `GET /status/attention` through `daemon_client` (body capped) and returns
  `DaemonAttention` (address, as_of, raw `data`, the lenient `AttentionList`
  with tokens as strings) or `Unavailable` with a `Reason` from the closed
  set (`not_running`, `timeout`, `no_loopback_address`, `config_unreadable`,
  `auth_refused`, `busy`, `not_served`, `unrecognized`); `parse` refuses any
  `schema_version` but 1, more than `MAX_ITEMS` (512) items and an
  `unavailable` envelope. `render` / `render_unavailable` build the
  `[Needs attention]` lines, every wire string through
  `sanitize_for_log_with_cap` at a module cap; never imports the builder's
  enums. `read_route` is the shared read `daemon_model_access.rs` uses too
- `src/commands/doctor/daemon_model_access.rs` -- the running daemon's
  learned model restrictions: `fetch_within` keeps only the `model_access`
  rows of `GET /status/health` through `daemon_attention::read_route`;
  `render` / `render_unavailable` build the `[Model access]` lines
- `src/commands/doctor/matrix.rs` -- capability matrix panel builder:
  `build_capability_matrix_panel(&DoctorContext) -> CapabilityMatrixPanel`;
  `capability_columns(seed, lanes, entries, overrides)` is the column rule it
  shares with the models panel.
  Rows are LEARNED LANES (`StateKey` serialized `provider_entry#upstream`):
  every lane a configured model dispatches to (a pooled model one lane per
  member entry), each carrying the nicknames that map to it and its provider
  kind, then every learned key the config no longer maps as a `routed: false`
  row. Learned entries join on `state_key == lane`; overrides
  resolve through the lane's nicknames (`provider:nickname` before bare
  `provider`, via `OverrideRegistry::resolve`). Columns are the well-known
  keys then every observed other key, uncapped (an override naming a beta flag
  in another letter case folds into that flag's existing column via
  `beta_override_key`). Each cell
  resolves through `crate::lane_cell::resolve_cell` (the router's
  `resolve_display` once per nickname on the lane, so the operator wire pin
  and the Converse representability check reach the matrix as they reach
  dispatch); when the nicknames disagree on the shown verdict the
  cell's verdict is `mixed` with no lane-wide source, layer or age, when they
  disagree on the action it is `mixed`, and either way the cell lists each
  nickname's verdict, layer, `overrode_layer`, evidence and action. A cell carries its
  shown layer (`pin` / `representability` / `override` / `learned` / `seed`),
  the shown learned signal's `evidence` grade
  (`Resolution::display_evidence`), the resident entry's output `ceiling` /
  `ceiling_usable` (`lane_cell::LearnedCeiling`), and `overrode_layer`
  (`Resolution::overridden`, the tier the winner beat). It then layers on
  the display-only age and stale flag (only a verified learned cell past the
  fixed `STALENESS_HINT_DAYS` = 14 hint is stale), and the
  learned entry's epoch-ms timestamps mapped through the reader's pinned
  `now`/`now_ms` anchor pair, and its `value` via `lane_cell::encoded_value`.
  The shipped beta seed is its own layer: its
  flags become `beta:<flag>` columns whenever a lane
  of the seed's kind exists, and a covered cell resolves `seed` (withhold) or,
  under a replayed seed-clear marker, cleared (allow). Lane-keyed coverage
  lives in the `#[path]`-included `lane_matrix_tests.rs`, the seed layer's in
  `seed_matrix_tests.rs`, and the re-check backstop's (doctor action equals
  the runtime decision on both sides of `RECHECK_BACKSTOP`) in
  `recheck_backstop_matrix_tests.rs`, and the seam tiers dispatch applies
  ahead of the learned layer (a pinned beta flag, a Converse lane that cannot
  carry a client flag, the tier each winner beat) in
  `precedence_matrix_tests.rs`, the cell value (JSON, grid, and the key
  copied into a `force_supported` override) in `value_matrix_tests.rs`, and
  the learned evidence grade (JSON token and grid word, mixed and stale
  cells) in `evidence_matrix_tests.rs`
- `src/commands/doctor/fixture.rs` -- `cfg(test)` `offline_report`: the
  no-network sections over a context built from given state, no gather
- `src/commands/doctor/served.rs` -- the served gather's inputs.
  `GatherSources::{Disk, Served(Box<ServedInputs>)}` selects the layers;
  `ServedInputs` (built only by the status facade's `served_doctor_inputs`)
  carries the daemon's accepted config, the resident learned
  snapshot (`ResidentLearned`, pinned `now` / `now_ms`), the boot
  `WarmReport`, and `ServedPrices` (the daemon's `PriceBook`, pinned once on
  the gather's worker); `with_reload_failure` attaches the daemon meta's last rejected
  reload (set at `handlers/status/doctor.rs`, `None` from the disk layers),
  which the config section renders as one `reload` Warn finding naming the
  class and age; `with_parked_seats` attaches the daemon's credential-parked
  seats (`ParkedSeat`: state key, reason, epoch-ms deadline; empty from the
  disk layers, so the CLI doctor reports no parks), which the auth section
  renders through `parked_seat_finding` as one `parked seat <state_key>` Warn
  each naming the reason and the RFC3339 deadline; `with_unusable_seats`
  likewise attaches `UnusableSeat`s (state key, cause, since, fix line from
  `SeatFix` / `unusable_seat_fix`; `SeatFix::bare_command` is the copyable
  login command, `None` without an exact printable form, and
  `SeatFix::correction` the sentence for a fix no command makes, including
  `rerun::no_exact_login_sentence` on the `Configured` surface for such a
  login seat), rendered by `unusable_seat_finding` as one
  `unusable seat <state_key>` Warn each. `served_layers` folds them into the shared
  gather's layers with
  `MatrixOrigin::Resident` (panel `source: resident`, `warm` set with an
  `unreadable` warm's class, no replay tally) and the accepted config's
  version, which the version finding reports instead of preflighting the
  disk file; `resident_matrix` applies the empty-registry rule: empty after an
  `unreadable` / `restate_failed` warm -> `Unavailable(<warm token>)`, empty
  otherwise -> `Empty`, any resident entry -> `Available`. Sidecar
  `served_tests.rs` also scans that the served arm never names the disk loads
  or the replay
- `src/commands/doctor/gather.rs` -- doctor data collection.
  `derive_tuning_rows(config)` reads the effective view's tuning rows.
  `derive_pricing_rows(config, view)` maps each `ModelCell` of the effective
  view (derived once per gather against the pinned price tables) to a
  `PricingRow`, with `pricing::is_subscription` deciding the row's class before
  any price does;
  `derive_knob_rows(config, view, matrix)` maps each cell's
  `fill` to a `KnobRow`, lowered by the learned ceilings `LearnedFills`
  resolves from the same capability matrix source the panel shows.
  `gather_context_no_network(config_path, sources, legacy_dirs)` is the SINGLE shared
  gather body; `sources` (`served.rs`) picks the config / learned / price
  layers: `Disk` -> `disk_layers` (`server::parse_config_only`, the default
  price book pinned once, plus the read-only ledger replay: `rebuild_capabilities_with_values`, each
  `owned_recorded_snapshot` row given its replayed value before
  `into_entry`; pinned by the `#[path]`-included `gather_value_tests.rs`),
  `Served` -> the daemon's accepted state; then the raw-bytes read for
  the validation findings, then on both paths auth, secret checks, orphan
  scan, `gather_leftover_catalog_files` over the config
  folder, and `gather_legacy_folder` per old folder, where a folder holding the config in use reads as `Absent`; the
  version preflight that never stamps the file is applied in `sections.rs`
  from `accepted_config_version`); `gather_context(config_path, legacy_dirs)` =
  that body PLUS one `gather_probe_results` `probe_all` pass (the only
  `CompositeStore` dial), so the two entry points cannot drift; the
  `gather_context_at` / `gather_context_no_network_at` variants take the
  credentials file path. `gather_auth_at` takes read-only oauth probes + seats,
  `seat_snapshot` turns them into the strict seat read the secret checks
  (`oauth_presence`, via `probe::own_seat_probe`) and the probe pass judge
  `oauth://` refs from; `StoreOpenError` holds a store-open failure as its
  cause and path-free class, and the file for the terminal output. Secret
  presence:
  `gather_secret_checks`/`classify_secret_ref`/`classify_file`/`scheme_label`
  (SCHEME label only, never a value/path/env var/AWS profile name; the
  `aws://` forms and `forwarded` read through `CredentialRef`) ->
  discriminant-only `SecretCheck`/`SecretPresence`.
  `gather_orphan_secrets`/`referenced_secret_files` is a read-only
  managed-secret-dir vs `file://`-refs diff (never deletes).
  `gather_orphan_seats`/`referenced_seat_coverage` is the STORED-OAuth-seat
  sibling of that diff: every `oauth://` ref names exactly ONE seat, so it
  splits them into default-seat providers (a bare `oauth://<provider>` reaches
  the DEFAULT seat alone -- config schema version 4 retired the old
  `list_seats` expansion, and `[pools]` is the multi-seat shape) and
  label-pinned seat keys (`oauth://<provider>#<label>` covers that seat ONLY,
  never the default or a sibling label). `SeatCoverage::covers` is the single
  predicate both classes route through, so a labelled seat is covered only by a
  ref naming it -- in a pooled config, that pool member's own pinned ref. It
  then reports the stored seat keys no ref reaches -- seat key only, never
  token material or a storage path, and nothing is refreshed or removed.
  A config parse error becomes the capability section's redacted "panel
  unavailable" line (via `parse_error_redaction`).
  `gather_capability_matrix` builds the `CapabilityMatrixSource` tri-state: an
  unparseable config -> `Unavailable("config_unavailable")`, else it resolves
  this run's replay boundary (the frozen `FROZEN_CATALOG_VERSION` /
  `FROZEN_OVERLAY_REVISION` stamps) via `server::ledger_reader::classify_boundary`, reads the slice
  through the typed `try_read_events` (a failed read ->
  `Unavailable("open_failed" | "query_failed")`), and replays only a slice
  that was read, through `SliceReader` into a bare, config-sized
  `LearnedCapabilityRegistry` bounded by the doctor's `beta_seed` input
  (`Available`, or honest `Empty` when nothing stays resident), both carrying
  the `MatrixReplaySummary` tally and the replay's seed-clear markers -- never
  a silent empty. Read-only throughout (usage DB byte-identical)
- `src/commands/doctor/sections.rs` -- the fixed `section_*` producers plus
  their `*_finding`/`*_remediation` helpers, each a pure mapping of the
  gathered `DoctorContext` to findings: inventory via `compute_activation`
  (route-referenced-but-unusable -> WARN + login remediation), version via
  `preflight_config_version` (too-old or missing -> FAIL +
  `CONFIG_VERSION_REMEDIATION`, too-new ->
  FAIL + upgrade, present-but-broken -> FAIL not all-PASS), config via the
  shared `validation_report` (BOTH halves rendered -- each error a `Fail`, each
  advisory a `Warn` through the same `sanitize_for_log_with_cap` seam, and the single
  `Pass` only when both halves are empty; short-circuited to one `Warn`
  "validation skipped" + the secret checks when the typed load failed, so a
  broken file never emits a spurious validation `Pass`) + the leak-safe
  secret-presence scan + the served `reload` Warn (`reload_failure_finding`)
  + one informational `leftover catalog files` Pass
  (`leftover_catalog_files_finding`) naming the old catalog files still in the
  config folder, absent when none is, auth (no seats/expired -> WARN, store-open error ->
  FAIL, plus the served gather's parked and unusable seat findings; a login
  remediation names `oauth_login_command` (`None`, and then
  `rerun::no_exact_login_sentence`, without an exact printable form), `--label` and
  shell-quoting included; an expired seat's names `rerun::seat_login_hint` for that seat
  and the context's `login_config`, on the `SeatSurface` the context gives it:
  `ConfigUnloaded` when the config did not load, else `Unused` for a seat in
  `orphan_seats`, else `Configured`), pools
  (`section_seat_pools` + `pool_finding`: one finding per `[pools.<name>]`
  block from `seat_report::describe_pool` -- Warn naming a member with no
  stored credential, Fail when no member has one, so this section CAN move the
  exit code -- then one purely informational `Pass` per `oauth://` ref on an
  entry NO pool claims, detail from `seat_report::describe_row`. Presence is
  config-plus-store only, since a doctor pass builds no router; an
  `auth_store_error` yields unknown presence and neither Warn nor Fail), seats
  (`section_seat_orphans`: a stored OAuth seat no provider entry references ->
  WARN naming the seat key, remediation via `orphan_seat_remediation` so a
  labelled seat's `routectl logout` hint carries `--label` rather than wiping
  the default, and names no command when it has no exact printable form or
  cannot sit in backticks; it reports nothing when the config did not load,
  since no seat can then be called unused), secrets
  (orphan managed file -> WARN, never auto-deleted), probe via the shared
  `probe_finding` seam, and `capability` -- the config-unavailable
  degradation line, or for a config that loads one Warn `learning` finding when
  `[capability] enabled = false`, saying stored entries are neither used nor
  updated while post-rejection repair stays active (`reports_learning_off`
  is the one test for it, which the grid renderer reads; the override / seed
  / learned cells are on the capability matrix panel); it NEVER emits a
  `Fail`, so it never flips the exit code.
  `section_pricing` leads with one `price tables` Pass naming the table dates
  (`price_tables_finding`), then `pricing_finding` maps each `PricingRow` to
  one informational `Pass` named by the model: a subscription row its API
  prices and what the API-equivalent value lacks (`subscription_detail`,
  `render_api_prices`), a priced row its known prices, those its own
  `[models.X.pricing]` sets (`own_priced_clause`) and its unpriced dimensions
  (`priced_detail`), an unpriced row the dimensions to set
  (`unpriced_detail`, `missing_price_clause`); each notes a write lifetime
  double-spelled at different values (`render_write_conflicts`).
  `section_knobs`/`knob_finding` are the fill sibling: one informational
  `Pass` per configured model naming its `max_output_tokens` and the
  `FillSource` (`model-config` / `learned` / `default`), or that the egress
  forwards an omitted limit, naming a configured value as sizing the
  window-gate reserve (and Converse's legacy-thinking fill on `bedrock`).
  Neither section can `Fail`.
  `section_tuning`/`tuning_finding`: one informational `Pass` per tuning row,
  naming only the target's own settings (`tuning_overrides`).
  `legacy_folder_finding` adds one config-section `legacy folder` Warn per old
  folder that still holds files or could not be listed, naming it only by its
  home-free display.
  NEVER auto-fixes: every WARN/FAIL names the fix
- `src/commands/doctor/report_json.rs` -- the `doctor --json` document:
  the `DoctorReport` flattened beside the top-level `attention` and
  `model_access` members (each `source`, `reason`, `address`,
  `schema_version`, `as_of` and `data`: the daemon's raw data, or the kept
  `restrictions` rows), written by `to_ascii_json` through a pretty formatter that escapes
  every non-ASCII character and DEL as `\uXXXX`, so stdout is pure ASCII
- `src/commands/doctor/render.rs` -- human-text rendering of the
  `DoctorReport`: `render_human_with_attention` prints the daemon's
  `[Needs attention]` block (or its one reason line) above the checks, then
  walks `SECTIONS` in render order (per-section
  battery via `render_section`/`section_title`/`status_label`, then the
  capability matrix panel block (rendered learning-off aware via
  `sections::reports_learning_off`), then a
  `summary: PASS n WARN n FAIL n` line via `render_summary`). `file_line` shows
  where an unreadable credentials file is; tests in `render_tests.rs`
- `src/commands/text_table.rs` -- `render_table`, the shared plain-text
  aligner (column 0 left, the rest right, two-space gutter, trailing spaces
  trimmed) used by `doctor_panels.rs`'s capability matrix grid and the
  `routectl usage` report
- `src/commands/doctor_panels.rs` -- human render of doctor's capability matrix:
  `render_capability_matrix_panel_for(panel, is_learning_off)` renders the
  `CapabilityMatrixPanel` as a lane-by-capability grid: a distinct honest state line for the learned
  availability tri-state (Available / Empty / Unavailable(code)) worded for
  the source (`resident` vs `replayed`; a resident unavailable is marked
  `(boot warm)`), a source line, a "warm at boot" line when the panel carries
  a warm (with an `unreadable` warm's class), the replay
  tally line, `render_table` alignment, two header rows (each column's
  `capability_label`, then its technical key as `[capability.overrides]`
  takes it), lane / kind / nicknames leading
  columns (the lane printed exactly as `capability purge` accepts it),
  compact `word[source]->action` cells via `cell_token_for` (the word is a
  learned cell's evidence grade, `withheld by default` for the seed's
  withhold, else the verdict; a learned suspicion says `routing unaffected`
  and names a deciding seed after `; `; an authoritative learned output
  ceiling reads `limit <n> tokens` or `unusable limit` with a fallback note
  under `route_away`, or a usable one's lowered-limit note under `adjust`; with learning off a learned withhold reads `not in use`
  over the seed's) with a `(stale)` marker and an `(unrouted)` lane tag
- `src/commands/daemon_client.rs` -- the CLI's client for the local daemon
  (crate-private module). `control_url(bind, port, path)` derives the URL from
  `[server] host`: a loopback literal verbatim, a wildcard bind translated to
  the matching family's loopback address, anything else `None` -- a SPECIFIC
  non-loopback bind (rewriting it would dial whatever other process holds that
  port) and EVERY hostname, `localhost` included (a name picks no address
  family, and resolving it would let a resolver choose the destination); the
  authority is rendered through `SocketAddr` so an IPv6 literal is bracketed.
  `build_client(timeout)` pins `.no_proxy()` (reqwest reads `HTTP_PROXY` /
  `ALL_PROXY` from the env by default, and a loopback call must not hand its
  token to an outbound hop) and `redirect::Policy::none()` (`x-api-key` is not
  on reqwest's cross-host strip list), matching the
  `routectl-providers::http_client` posture; `REQUEST_TIMEOUT` is the 5 s
  default. `first_listener_token` resolves the first `[server.auth]` token
  (silently `None` when unresolvable; an unknown login provider is not looked
  up). `read_capped_body` reads at most
  `MAX_BODY_BYTES` (1 MiB) and returns `BodyError::TooLarge` past it
- `src/commands/capability_purge.rs` -- `routectl capability purge <lane>
  <capability>`: parses `<lane>` through `StateKey::parse` (refusing an
  unparseable lane locally, non-zero), POSTs the two keys to the daemon's
  loopback purge route and maps the answer to an exit code (0 on a purge or a
  clean no-op, non-zero on an unreachable daemon, a refusal, a 3xx, or an
  unrecognized body). The destination, client, listener token and capped
  body read all come from `daemon_client` (`control_url`, `build_client`,
  `first_listener_token`, `read_capped_body`); an underivable `[server] host`
  is refused LOCALLY before a credential is resolved or a socket is touched.
  An untrusted
  `error.code` from the daemon is sanitized and capped by `render_refusal_code`
  before it reaches a terminal (a raw newline or ANSI run would forge routectl's
  own diagnostics). Sends the first configured
  `[server.auth]` token as `x-api-key` when one is set, since the control route
  sits behind the same listener gate as `/v1/*`. Holds NO database or registry
  API by design -- pinned by a source-text guard beside the behavioral ones -- so
  a learned verdict is never edited out from under a running daemon; on a purge
  it points the operator at `[capability.overrides]` for a durable decision

### Tests

- `tests/common/mod.rs` -- thin re-export shim of `routectl_core::test_utils`
  (single source of truth for the canonical scenario builders) and the
  testkit `file_ref` secret helper, plus the cli-only `replay` harness and
  `readiness` submodules; the builders are enabled via the `test-utils`
  dev-dependency feature on core, and this crate's own `test-utils` feature
  fences the usage poll client off the network for every booted daemon
- `tests/common/bounded_child.rs` -- one-shot child runner
  (`run_to_exit`, deadline + poll-interval consts) for binaries that spawn
  the real CLI; included by `#[path]`, it fails the test when the child is
  still running at the deadline
- `tests/common/readiness.rs` -- shared `/health` readiness poll
  (`await_health`, deadline + cadence consts) used by every integration
  binary that boots `serve_on_listener`; readiness is a served response,
  never a sleep
- `tests/common/replay/mod.rs` -- replay-harness module root; re-exports the
  loader, comparators, gated-lane reader, and shared scaffolding, plus
  `DiffMessage`; the helper modules carry no tests of their own (their unit
  tests live under `tests/replay_harness/`)
- `tests/common/replay/loader.rs` -- on-disk fixture format (`FixtureMeta`,
  `Fixture`, `ReplayError`), `load_fixture`, and the two corpus walks:
  `discover_fixtures` (flat live-box root) / `discover_driver_fixtures`
  (`<root>/<lane>/<case_id>__<driver>__<config_variant>`); the driver-leaf
  grammar (`LEAF_SEP`, `is_leaf_token`) and the diagnostic fixture name
  (`fixture_label` by `NameForm`: a committed driver leaf prints as is,
  any other name by walk position and length only)
- `tests/common/replay/plant.rs` -- the one writer of a synthetic fixture
  corpus in a tempdir (`plant_fixture`, `plant_fixture_with_bodies`,
  `plant_driver_case`, `plant_unloadable_driver_case`, `current_meta`,
  `write_required_files`, `write_response_bodies`)
- `tests/common/replay/gated_lanes.rs` -- the `gated_lanes.txt` reader:
  `read_gated_lanes`, `parse_gated_lanes`, `is_lane_gated`, `GatedLaneError`
- `tests/common/replay/front_proxy.rs` -- front-proxy reachability per ingress
  (`front_proxy_reachability`, `Reachability`, `reachability_for_pin`,
  `SETTLED_PIN`), keyed on the MITM host pin parsed out of routectl-cli's
  `src/proxy/pin.rs` by a comment-and-literal-stripped top-level-item scan
  (`mitm_pinned_host`, `parse_mitm_pinned_host`, `PinError`)
- `tests/common/replay/harness.rs` -- the two fixture roots (`local_root`,
  `driver_root`), the private-corpus loader and run outcome
  (`load_private_corpus`, `CorpusUnavailable`, `CorpusCounts`, `ReplayTally`,
  `DiagnosticOutcome`: UNAVAILABLE / UNUSABLE / DIFFERENCE / pass),
  `error_class`, `headers_from_pairs` (refused pairs reported through
  `malformed_header_note`), `private_root_label`, `FixtureOutcome`, the
  `meta.ingress_kind` adapter lookup (`ingress_for_kind`,
  `parse_fixture_canonical`), the residual enrichment skip
  (`enrichment_skip_reason`), and the bounded failure reporter
  (`bounded_body_diff`, `bounded_path`, `diverges_only_in_messages`)
- `tests/common/replay/lane.rs` -- derived lane class (`lane_class`,
  `resolve_egress`), the closed-list diagnostic labels for captured kinds
  (`ingress_kind_label`, `provider_kind_label`), and the wire-conservation
  exception table
  (`all_exceptions`, `unexplained`, `unexplained_for_fixture`,
  `normalize_ingress_for_lane`, and the pair-aware form a corpus walk uses,
  `normalize_ingress_for_pair` / `system_turns_were_lifted` /
  `in_band_system_turns`, which applies the system-turn rewrite only to a
  pair that evidences the lift) plus the fixture-level tool-identity check a
  matcher cannot express (`tool_identity_preserved` / `ToolIdentityError` /
  `mcp_tool_rename_explained`: injectivity and cardinality over the two
  bodies, since a per-divergence predicate cannot see two tool names
  collapsing onto one)
- `tests/common/replay/conservation.rs` -- the conservation adjudicator:
  compares a fixture's captured `ingress_request.json` against its captured
  `outgoing_request.json` through the lane class and exception table
  (`adjudicate`, `ConservationRun`, `Verdict`, `LaneSummary`), the
  gated-lane resolver that maps only the deliberately-empty list onto "no
  lane gated" (`resolve_gated_lanes`, `GatedLanes`), and the
  `translation_baseline.txt` reader (`read_translation_baseline`,
  `BaselineEntry`)
- `tests/common/replay/json_diff.rs` -- structural JSON divergence comparator
  (`diff_all`, `Divergence`, `DivergenceKind`, `Segment`) plus the header-bag comparator
  and its redacting allowlist
- `tests/common/replay/sse_diff.rs` -- SSE event-sequence parser
  (`parse_sse_events`, `SseEventCmp`) and pairwise-equality comparator
- `tests/common/replay/vocabulary.rs` -- the closed protocol vocabulary
  (`Scope`, `KeyRule`, `key_rule`) deciding which key names and values the
  bounded divergence reporter may print at each structural position, plus
  the same closed-list rule for other captured tokens: `closed_label` for
  kinds and `header_name_label` over `STANDARD_HEADER_NAMES` for header
  names
- `tests/server.rs` -- end-to-end axum server tests with wiremock upstreams
- `tests/hot_reload.rs` -- file-watch hot-reload integration tests;
  boots `serve_on_listener` against a tempdir-rooted config.toml +
  credentials.json and polls for the live `Router` swap
- `tests/prices_no_network.rs` -- real-binary start-up network proof, alone in
  its binary: boots a hermetic `serve` whose child env points every proxy
  variable at a recording loopback listener and whose one provider is a second
  recorder, prices one `/status/query`, and asserts neither recorder saw a
  connection; the control runs `prices refresh` under the same env and asserts
  exactly one `CONNECT`
- `tests/wire_check_sample_env.rs` -- real-binary boot tests of
  `ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN`, set on the hermetic child only: `1`
  checks every successful attempt against a loopback mock and logs the INFO
  status line with `source="env"`; unset samples only first-N past 8; an
  invalid value refuses start naming the variable, never the value
- `tests/usage_poll_fence.rs` -- holds that an integration-test build's
  usage poll client (the one every booted daemon builds) resolves neither
  vendor host, so no test daemon can send a token to a vendor, and that a stored
  login due for renewal asks for no provider host either
- `tests/unreadable_logins.rs` -- the real binary over a `credentials.json` it
  cannot read (damaged, another version, not a file, closed or open to others):
  the advice of each surface, where the location shows, and what brings the
  logins back, SIGHUP included
- `tests/serve_shutdown.rs` -- real-binary signal integration tests (graceful
  SIGTERM shutdown, SIGHUP reload-trigger log line); signals and reaps a
  hermetic child process; also boots the shipped example
  config (oauth-backed entries removed) in a cleared env, Bedrock default chain
  included, to a serving `/health` and a clean SIGTERM exit, and pins the
  alias nesting limit at startup
- `tests/doctor_daemon_env.rs` -- real-binary `doctor` beside a real daemon
  that lacks a credential variable doctor's own shell has: the needs-attention
  block shows the daemon's state, the checks below it doctor's shell
- `tests/usage_clear_start_e2e.rs` -- real-binary starts on a ledger that still
  holds `would_trim_*` values and again once they are cleared, each with and
  without a capability boundary to restate: serves, records every row, warms
  calibration, logs no WARN or ERROR, and drains on SIGTERM
- `tests/usage_upgrade_start_e2e.rs` -- real-binary starts on a ledger whose
  schema step fails: one attempt and one ERROR line per start, still serving
- `tests/count_tokens_operator_extra_revert.rs` -- real-binary token-count
  revert: boots a hermetic child daemon whose anthropic-api provider declares
  an operator payload extra, against a wiremock upstream that refuses it, and
  asserts the count is re-sent once without the extra and served
- `tests/deadline_retry_class.rs` -- through the real config loader and
  anthropic-api egress, a router attempt deadline classifies as `timeout` and a
  refused loopback connection as `network-error`, each retried up to its own
  `[retry.classes]` cap (an unset `timeout` inheriting `network-error`'s)
- `tests/status_poll_log_invariance.rs` -- real-binary log-volume guard: boots
  a hermetic child daemon over unmappable ledger rows plus a leftover
  soft-defect catalog overlay file the daemon no longer reads, polls `/status`
  and `/status/doctor` repeatedly, and asserts the WARN/ERROR, field-verdict,
  rebuild-skip and overlay-defect line counts do not grow with the poll count;
  then corrupts the config and asserts the doctor reports the rejected reload
  while still rendering the served state
- `src/server/preflight_daemon_tests.rs` -- ASSEMBLED-DAEMON verification (a
  `cfg(test)` sidecar declared from `serve.rs`; see item 4 relocation): a real
  `serve_on_listener` daemon, real HTTP inference traffic over loopback, and the
  status/doctor surfaces that daemon serves. Everything goes through the daemon's own
  wiring -- listener, layer stack, ingress handler, usage capture, request boundary --
  which the router-level proofs are structurally blind to: a pipeline wired into a
  handler the request never reaches passes all of them. Covers feature-present rewrite
  and feature-absent forward over HTTP, a canary disproof whose clear is visible in the
  daemon's LIVE router and whose next HTTP request forwards unchanged, a populated
  verdict row on the health panel plus a configured doctor envelope, and a lane
  activating on a real request and running FREE validation (the probe pass is driven
  on the daemon's exact live Router, which the daemon publishes through a per-call
  observer). Also covers the fidelity INFO line at
  the REAL endpoints, observed through the daemon-scoped event observer
  (`handlers::status::test_hooks`): `/status/health`, the configured
  `/status/doctor`, the no-config `/status/doctor` branch, and the `/status`
  aggregate each emit EXACTLY ONE populated event per request. The count is the whole
  point and only an observer can see it -- the line is log-only by design, so no
  response body distinguishes one emission from two, and the aggregate builds BOTH
  fidelity-carrying panels in one request. The health-failure fallback is exercised
  by INJECTING a health-builder failure through the same hooks (a panic, the shape
  `guard_panel` really degrades, landing before the emitter): the response marks
  health unavailable and doctor still emits the one event, which is the regression
  the shared CLAIM replaced a pre-assigned emitter to prevent -- a designated
  emitter that degraded took the whole observability floor down with it. Paired with
  a no-injection control, so the degradation is attributable to the injection.
  Needs the `test-utils`-gated
  `serve_on_listener_with_injected_router` seam, and the reason is a safety rule rather
  than convenience: pre-flight and probe activation both refuse a target whose base URL
  names a local hop, every in-process mock binds loopback, so a daemon aimed at a mock
  is a lane where the feature is CORRECTLY inert. The daemon is handed a Router whose
  CONFIG is remote-looking (what the gates read) while its provider answers in process.
  Every daemon task is SUPERVISED: an early exit fails with a named diagnosis rather
  than as a confusing connection error, and teardown aborts AND awaits, accepting only
  a cancellation. The observer is per-call, not a process global -- measured: a global
  one-shot is claimed by whichever daemon boots first and failed all six concurrent
  cases. Shared fixtures stay in this host file; the scenario bodies above are split
  across `include!`d fragments kept under the size ceiling (the tier fragment is
  `preflight_daemon_tier_tests.rs`):
  `preflight_daemon_rewrite_tests.rs` (feature rewrite/forward and the canary),
  `preflight_daemon_observability_tests.rs` (status/doctor INFO snapshots, the
  cap-zero free-validation lane, and per-endpoint event emission),
  `preflight_daemon_health_tests.rs` (the LIVE acknowledgment path and its
  incarnation/confirmation guards), and `preflight_daemon_probe_clear_tests.rs`
  (a re-check probe the upstream accepts, after a router rebuild, writes one
  durable `cleared` row through the daemon's own writer, and a warm rebuild from
  that ledger does not resurrect the negative), and
  `preflight_daemon_chain_tests.rs` (two refused fields in one client request
  over a real anthropic-api egress: both repairs converge and both verdicts
  land on the ledger; a loopback base URL is repaired on every request and
  learns nothing, also across a restart, in its nested fragment
  `preflight_daemon_local_evidence_tests.rs`; a refused verdict
  write still serves, is reported on `capability_writes`, and lands no row; which
  of two targets serves after the first refused a setting, and what it is sent,
  also across a restart, in its nested fragment `preflight_daemon_order_tests.rs`),
  and `preflight_daemon_effort_tests.rs` (an adaptive turn's `xhigh` refused
  with the committed `Supported levels` capture over a real anthropic-api
  egress is retried at `high` and learned with its value on the ledger; the
  next turn leaves pre-flighted at `high` and draws no refusal; a level refused
  with thinking omitted stays learned on its lane across a restart),
  `preflight_daemon_one_call_tests.rs` (a refused `parallel_tool_calls` on a
  direct Chat egress, for a Messages, a Responses and a Chat client: retried
  once without it, learned, left out next time, retested after a restart; the
  chain order, `payload_extras`, and the Responses and Mantle lanes; a local
  server, retried once per request and unknown after a restart, in its nested
  fragment `preflight_daemon_local_server_tests.rs`; a refused `payload_extras`
  setting left out after a restart and sent again after a purge, in
  `preflight_daemon_config_value_tests.rs`; a refused member of an input item
  left out after a restart, in `preflight_daemon_input_member_tests.rs`; the
  `restricted` flag of `/status/models` after a refusal in either wording, in
  `preflight_daemon_restricted_tests.rs`; an output limit below the
  minimum and a temperature above the range, each answered at the bound on every
  turn and kept nowhere, in `preflight_daemon_low_limit_tests.rs` and
  `preflight_daemon_temperature_range_tests.rs`),
  `preflight_daemon_thinking_adaptive_tests.rs` (a `thinking.type.adaptive`
  turn refused on a Bedrock Converse model behind an inference profile is
  retried as `enabled` and learned; a Claude model's accepted turn is
  forwarded as sent), `preflight_daemon_thinking_haiku_tests.rs` (a Claude
  model refusing adaptive thinking, on each Claude lane for a Chat and a
  Responses client, is retried once as `enabled` and pre-flighted next
  turn; a thinking budget below the minimum, whole, streamed and counted, in its
  nested fragment `preflight_daemon_low_budget_tests.rs`), and
  `preflight_daemon_mantle_tests.rs` (on each Bedrock Mantle sub-lane, a real
  Mantle egress against a mock origin answering the committed Mantle capture:
  an admitted row draws one repaired retry, is learned and pre-flighted on the
  next turn; each sub-lane's control capture is forwarded unrepaired and
  counted unlocalized; a reasoning model's renamed output limit is served on
  the first attempt with no refusal)
- `tests/preflight_observability_e2e.rs` -- hermetic runtime acceptance for the
  pre-flight observability floor: a real `serve_on_listener` daemon on an
  OS-assigned loopback port, a per-test tempdir usage ledger, and a provider
  pointed at a DEAD local port (so nothing dials out and no background dial can
  change state under a purity assertion). Covers the two surfaces the floor names
  (health and doctor are asserted separately -- doctor builds through a blocking
  gather behind a runtime handle, so a read wired into only one of them would pass
  a health-only test), the runtime purity contract (twenty polls leave the learned
  set and every target's gate state byte-identical, each poll's availability
  asserted so a run of shed polls cannot satisfy it vacuously), and a fresh
  daemon's learned set reported as an empty array rather than an absent field.
  Never touches the live daemon's port or the real `~/.config` ledger
- `tests/test_env_isolation.rs` -- pins the workspace `.cargo/config.toml`
  test sandbox: cargo sets `XDG_CONFIG_HOME` to `<workspace>/target/test-xdg`,
  and the default usage-db path resolves under it, never under the real
  `$HOME/.config`
- `tests/config_folder.rs` -- real-binary pins of the config folder: a
  config only in the old macOS folder stops `config check`, `config show`,
  `serve` and `init` naming both paths (init creates nothing) while `whoami`
  and `doctor` still run, one only in
  `$APPDATA/routectl` stops `config check`, `--config` and
  `ROUTECTL_CONFIG` each get past the check (one table row each),
  and an empty `XDG_CONFIG_HOME` reads `$HOME/.config/routectl/config.toml`.
  With no absolute config folder `config show` refuses instead of reading a
  cwd-relative config, and an explicit config is read.
  `doctor` lists a file left in either old folder by its home-free name
  (`~/Library/...` or `%APPDATA%\routectl`) and shows nothing for an empty
  old folder; `served_doctor_names_a_file_left_in_the_appdata_folder` pins
  that a running `serve` lists a file left in `$APPDATA/routectl` on its
  served doctor panel
- `tests/derived_path_refusal.rs` -- real-binary pins, with `HOME` and
  `XDG_CONFIG_HOME` removed and an empty cwd: `serve`, the usage commands
  and `rc env` refuse an empty `usage.db_path` / `mitm.cert_dir` by key and
  create nothing under the cwd, setting the keys (or `--db`) proceeds,
  `prices refresh` errors without writing, and files planted under a
  cwd-relative `.config/routectl` are ignored by `config show --effective`
  and `doctor`
- `tests/commands.rs` -- `test` / `config` / `login` subcommand integration
  tests
- `tests/config_check_listener.rs` -- real-binary pins for `config check` over
  `[server.auth].tokens`: each source startup refuses fails check at the same
  entry, usable tokens and auth-off pass, a FIFO token is refused without
  blocking, and no failing line carries the ref, value, variable name or file path
- `tests/unknown_login_provider.rs` -- real-binary pins for a config that names a
  login provider this build does not know: every config command refuses it and
  leaves the file, and no output carries the reference's text
- `tests/probe_config_load.rs` -- real-binary pins of `provider probe` over a
  config file that is there but does not load: the redacted error on stderr, or
  as one finding in `--json`, exit 1, no config value on either stream; no file
  and a file that only fails validation keep the normal report
- `tests/provider_add.rs` -- integration floor for `provider add`: drives the
  REAL command into a temp current-version config for each credential shape (`env://`,
  managed `file://`, `oauth://`, `forwarded`) and asserts the
  learnings-mandated pair -- `config check` passes AND the provider factory
  builds -- plus a serve-boot `/health` smoke; also the real binary's
  refusals (the retired `--kind`, the AWS cloud carrier flags, `--pool`
  without `--login`), the non-interactive
  no-hang guarantee, comment/section-order preservation on a round-trip add,
  and a secret-never-leaks scan across the capture paths. Every config is a
  temp copy with XDG-scoped credential + usage-DB isolation so no live file is
  touched
- `tests/opening_accuracy_exit.rs` -- real-binary exit statuses of `usage
  --opening-accuracy` over temp ledgers seeded with the producer's label
  constants: clean direct PASS 0, BACKEND_PENDING 4, FAIL 1, empty
  INSUFFICIENT 2, missing NO_LEDGER 2 (creates nothing), unreadable DB and
  missing window 5
- `tests/init.rs` -- integration floor for `routectl init`: drives the REAL
  guided-setup command into a temp fresh-machine config via both the wizard (a
  non-interactive `StubInitIo`) and the `--yes` flag path, then asserts the
  learnings-mandated trio (`config check` passes, the provider factory builds,
  the server boots to a live `/health`), plus the idempotence floor
  (byte-identical re-run no-op + a partial-failure re-run that duplicates
  nothing and mints no new secret), the `--scaffold` refusal/output shape, the
  pre-side-effect `--yes` error, the no-hang guarantee, a detected login
  written as the vendor's own entry, and the forwarded
  end-to-end path. XDG scoped to a fresh tempdir (isolating the managed secret
  store + credentials.json) with an isolated usage DB; env-mutating cases are
  serialized and readiness is polled off `/health`
- `tests/documented_provider_blocks.rs` -- docs-vs-schema tripwire: every
  fenced `toml` block in `docs/CONFIGURATION.md`, `docs/PROVIDER-QUIRKS.md`,
  `docs/REMOTE-CONTROL.md` and each `DOC_PAGES` row (`README.md` and the
  `docs/SETUP-*.md` pages, each with its own block and whole-config floors,
  checked by `doc_page_config_blocks_parse_and_whole_configs_validate`), plus
  all of `examples/config.toml`, must deserialize into `Config` (every section, not
  just `[providers.X]`), so a key documented on a table that has none fails here
  (`deny_unknown_fields`) instead of at an operator's next startup. A block
  carrying `version` is a WHOLE config an operator can save, so it also runs
  the version preflight plus `commands::config::validation_report` (alias
  cycles and patterns, model/pool references) -- parse-clean is not
  load-clean. Every source is `include_str!`d; fragment blocks (a
  placeholder table missing its required keys) are skipped by design, and
  per-source floors (non-zero everywhere but `README.md`, which carries no
  config block) keep the skip rule from going vacuous
- `tests/anthropic_ingress.rs` -- `/v1/messages` end-to-end (cache_control
  round-trip, forward-compat, listener auth, `thinking.display` verbatim
  forwarding on the non-streaming, streaming, and count_tokens legs)
- `tests/responses_ingress.rs` -- `/v1/responses` end-to-end (Responses body
  -> openai-compat upstream -> Responses-shaped completion,
  `previous_response_id` -> 400, `store:true` accepted, listener auth)
- `tests/tool_pairing_ingress.rs` -- malformed tool call / result pairing:
  chat completions, messages and responses (complete and stream) forward it
  unchanged with exactly one call to a two-target chain's upstream;
  so does count_tokens; paired control reaches upstream;
  `every_committed_fixture_transcript_passes_pairing_validation` over the
  driver corpus, plus the ignored private-corpus diagnostic
  `every_private_fixture_transcript_passes_pairing_validation`
- `tests/tool_choice_egress_e2e.rs` -- chained tool_choice path: a flat
  Responses `{type:function,name:X}` through the `/v1/responses` ingress
  reaches the Anthropic egress as `{type:tool,name:X}` and the openai-compat
  egress as `{type:function,function:{name:X}}` (asserts the upstream body)
- `tests/responses_structured_output_egress_e2e.rs` -- cross-lane pin for the
  canonical `response_format` shape contract: a flat Responses
  `text.format = {type:json_schema, name, schema, strict}` through the
  `/v1/responses` ingress reaches every structured-output egress (responses,
  openai-compat, anthropic-api, gemini, bedrock-invoke) carrying the caller's
  schema; an unknown tag reaches the responses egress verbatim and drops on the
  gemini, anthropic-api and bedrock-invoke egresses
- `tests/responses_tool_output_file_egress_e2e.rs` -- a tool-result file part
  through the `/v1/chat/completions` ingress reaches the openai-responses
  upstream as `input_file` inside `function_call_output.output`
- `tests/responses_claude_reasoning_replay.rs` -- a Claude reply's thinking
  served as Responses reasoning items and echoed back: it reaches the
  Anthropic egress as the signed thinking block, never a Responses upstream,
  and a reply with redacted thinking serves none
- `tests/responses_reasoning_replay_egress_e2e.rs` -- same-dialect reasoning
  replay through the `/v1/responses` ingress, asserted on the upstream bytes:
  a signed reasoning item ships byte-for-byte, a summary-only item ships its
  summary with neither id nor signature
- `tests/responses_item_order_egress_e2e.rs` -- the order of a Responses
  client's `input[]` items from the ingress to the upstream body, on every auth
  surface and across a fallback; Anthropic and Chat upstreams get the folded turn
- `tests/anthropic_thinking_tokens_ledger_e2e.rs` -- Anthropic thinking tokens
  (`usage.output_tokens_details.thinking_tokens`, buffered and on the closing
  `message_delta`) reach the usage ledger's `reasoning_tokens` column through
  a real server and mock anthropic-api upstream; a non-thinking response
  records none
- `tests/long_tool_request_ledger_e2e.rs` -- a long tool-heavy conversation
  through a real server and mock anthropic-api upstream (complete, stream,
  fallback): every message arrives whole, the row's ten trim columns are NULL,
  and the calibration, reduction, cache-decision and prefix-epoch columns hold;
  a caller's cache marker keeps its place when a later tool result is minified
- `tests/served_provider_wire_absence.rs` -- no ingress puts
  `routectl_provider` on the client body, while the ledger row still records
  the served provider
- `tests/gemini_ingress_extras_boundary.rs` -- HTTP ingress through the server
  to a mock Gemini upstream: which extras reach the upstream body and logs
- `tests/contract_ingress.rs` -- request wire body -> canonical `ChatRequest`
  shape per ingress
- `tests/contract_response_ingress.rs` -- canonical `ChatResponse` ->
  Anthropic wire body via `render_response`
- `tests/contract_stream_ingress.rs` -- canonical chunk sequences -> Anthropic
  SSE events (asserts terminal-event ordering)
- `tests/replay_egress.rs` -- replay-driven egress contract test: drives each
  captured ingress request through the matching egress provider's
  `normalize_request` and structurally diffs the result against the captured
  `outgoing_request.json`; `egress_replay_all` is an ignored private-corpus
  diagnostic run by exact name, its outcomes driven from planted corpora
- `tests/conservation.rs` -- wire-conservation driver: adjudicates each
  fixture's captured ingress body against its captured outgoing body (no code
  re-runs; both files came from one real request) and prints one bounded line
  per lane plus a `PASS|FAIL|DEGRADED` verdict.
  `conservation_over_the_committed_corpus` reads only the committed driver
  corpus and emits `NO_DRIVER_CORPUS` (the `conservation: NOT RUN ...` line)
  when it loads nothing; CI's conservation step asserts the verdict and fails
  on that line or on a gated lane with zero asserted fixtures.
  `conservation_over_the_private_corpus` is an ignored diagnostic run by exact
  name. Also pins that every committed driver fixture records a non-empty
  `ingress_kind` and `wire_pattern`
- `tests/replay_ingress.rs` -- replay-driven ingress contract test: mounts the
  captured upstream response in wiremock, drives egress `complete()`, and
  diffs the `AnthropicIngress::render_response` body against the captured
  egress response; `ingress_replay_all` is an ignored private-corpus
  diagnostic run by exact name, its outcomes driven from planted corpora
- `tests/replay_harness.rs` -- unit coverage over hand-built fixtures for the
  `meta.ingress_kind` adapter lookup, the residual enrichment skip, and the
  bounded failure reporter (`bounded_body_diff`); owns the `replay_harness/*_tests.rs`
  modules that test the shared `common::replay` helpers
- `tests/replay_harness/conservation_tests.rs` -- tests of the conservation
  adjudicator, gated-lane resolver, and translation baseline reader
- `tests/replay_harness/front_proxy_tests.rs` -- tests of front-proxy
  reachability and the MITM host-pin parse
- `tests/replay_harness/gated_lanes_tests.rs` -- tests of the
  `gated_lanes.txt` reader, including the committed list
- `tests/replay_harness/harness_tests.rs` -- tests of the fixture roots, the
  private-corpus loader and outcome classification, `error_class`, and the
  bounded diagnostics (vocabulary-gated paths and values, fixture and root
  labels, malformed-header notes)
- `tests/replay_harness/json_diff_tests.rs` -- tests of the structural JSON
  and header comparators
- `tests/replay_harness/lane_tests.rs` -- tests of lane-class derivation and
  the wire-conservation exception table
- `tests/replay_harness/loader_tests.rs` -- tests of the fixture loader and
  both corpus walks
- `tests/replay_harness/plant_tests.rs` -- tests of the synthetic driver-case
  writer
- `tests/replay_harness/sse_diff_tests.rs` -- tests of the SSE parser and
  comparator
- `tests/scrub_gate_provider_shapes.rs` -- drift detector over the
  sentinel-delimited `PROVIDER_SHAPE_KINDS` / `PROVIDER_SHAPE_EXCLUDED`
  classification block in `scripts/scrub-fixture.sh`
  ; ALSO pins the root `.gitleaks.toml` the local pre-commit hook loads: only
  `[extend]` / `[allowlist]` / `[[rules]]` at the top level, `[extend]`
  exactly `useDefault = true`, `[[rules]]` exactly the one
  `google-oauth-client-secret` rule, and the global allowlist carrying only
  `description` / `regexTarget = "secret"` / `regexes`, with `regexes`
  exactly the `^...$`-anchored `CLIENT_SECRET` read from
  `routectl-auth/src/oauth/providers/antigravity.rs`; and asserts no root
  `.gitleaksignore` exists; and pins the pre-commit gitleaks hook block to
  the upstream defaults (no `args` / `entry` override) with its `rev` a full
  40-hex lowercase commit sha, optionally followed by a `# ...` release
  comment (`is_valid_rev_line` / `is_commit_sha`; a tag, short or uppercase
  sha is rejected)
- `tests/cross_mode_pair.rs` -- pins the committed cross-mode fixture pair
  (`driver/anthropic-api/plain-turn-01__claude-code__anthropic-api` and its
  `plain-turn-01-fp__claude-code__anthropic-api.front-proxy` twin): asserts each
  half's `meta.client.connection_mode`, the MITM seam header and
  `authorization` present on the front-proxy half and absent on the base-url
  half, an equal in-band `role:"system"` turn count (a client-release fact;
  one tolerated release gap), and equal `lane` / `ingress_kind` /
  `wire_pattern`; fails by name when either half is absent, and runs the same
  predicate over planted pairs with one clause flipped as the paired controls
- `tests/driver_corpus_key.rs` -- weld over the committed driver corpus:
  every `driver/<lane>/<leaf>` directory equals the key its own `meta.json`
  composes (`<lane>/<case_id>__<client.driver>__<config_variant>`, each a
  landing-key token), no two directories compose one key, and the walk
  covers at least the seven committed cases and exactly the loader's driver
  walk; synthetic entries with one clause broken are the paired controls
- `tests/wire_pattern_weld.rs` -- cross-language weld over the wire-pattern
  vocabulary: parses `WIRE_PATTERNS` from `scripts/drivers/lib/validate_case.py`
  and the predicate table from `scripts/drivers/lib/verify_pattern.py` as text
  and pins the covered set exactly (plus the deferred list), and runs
  `scripts/drivers/lib/wire_pattern_classification.tsv` through the Rust
  reference logic for the three structural predicates -- the other half of the
  cross-check `scripts/drivers.test.sh` runs in Python
- `tests/client_fingerprint_pin.rs` -- exact-pins the five client-fingerprint
  dimensions the committed `driver/anthropic-api/` corpus carries, each with a
  reviewed `Relation` against routectl's minted values. Only UNPINNED reds
- `tests/mitm_forward_proxy_policy.rs` -- isolated binary pinning the MITM
  forwarder's per-leg environment-proxy policy
- `tests/cc_pin_drift_log.rs` -- pins the ingress version-drift warning's log
  target, exact field set, dedup and cap, and that no header value is logged
- `tests/log_sink.rs` -- byte-exact record-integrity tests for the production
  subscriber builder against a stock `DefaultFields` control and the
  `fixtures/ucd_escape_extract.txt` Unicode oracle
- `tests/request_access_log.rs` -- request-span lines through the production
  sink: no span close line without a debug directive, one per request with
  one, and the span fields kept on events inside a request
- `tests/rate_limit_client_gone_log.rs` -- a client that closes its connection
  while a later chain entry holds the request leaves the earlier entry's 429
  as one WARN with its `request_id`, through the real server and the
  production sink
- `tests/request_refused_log.rs` -- a request that fails without a usage row
  leaves one INFO line at the default filter; recorded requests, successful
  unrecorded ones and polls leave none
- `tests/cross_dialect_render.rs` -- pins the per-egress-allowlist contract;
  asserts that a foreign upstream (openai-compat DeepSeek dialect) through
  canonical normalize and Anthropic ingress render does not leak vendor
  envelope keys or a `signature:null` thinking block into the Anthropic-shape
  response; also that a zero-argument function call from an OpenAI Responses
  upstream renders its arguments as an empty object on every ingress
- `tests/cross_ingress_reasoning_roundtrip.rs` -- pins that routectl accepts
  its OWN output across dialects: captures an assistant turn from
  `AnthropicIngress::render_response` and replays it into
  `OpenAiIngress::parse_request` unmodified, both as content blocks and as a
  `reasoning_details` array still spelled in Anthropic vocabulary. Also pins
  the closing lap (re-render to Anthropic blocks with text and signature
  intact) and that the inbound aliases never leak back onto the OpenAI wire
- `tests/e2e_reasoning.rs` -- end-to-end reasoning round-trip across DeepSeek
  / vLLM / Anthropic dialects
- `tests/live_matrix.rs` -- shared harness for the live provider matrix
  (request builders, `run_complete` / `run_stream` / `run_matrix`,
  `sanitize_provider_name`, `alias_nickname` -- the prefixed nickname every
  submodule must derive its alias target through, so a dot-free model id
  can never collide with its own alias key) plus `#[path]` wiring of the
  per-scenario submodules; one test binary, gated by the `live-integration`
  feature and declared `test = false`, so it runs only when a `--test`
  names or globs it
- `tests/live_matrix/openai_compat.rs` -- openai-compat matrices (OpenRouter /
  opencode-go / NIM)
- `tests/live_matrix/bedrock_invoke.rs` -- Anthropic-on-Bedrock via
  InvokeModel + bearer key, plus ingress-through-bedrock end-to-end rows
- `tests/live_matrix/bedrock_converse.rs` -- Bedrock Converse matrix
  (`format = "bedrock-converse"`)
- `tests/live_matrix/mantle_anthropic.rs` -- Bedrock mantle lane matrix
  (Anthropic Messages vocabulary over
  `bedrock-mantle.<region>.api.aws/anthropic`, bearer-signed): sync complete,
  stream, and count_tokens on one current Claude model with a bare model id;
  gated on `AWS_BEARER_TOKEN_BEDROCK` (region from `AWS_REGION`, defaults
  `us-east-1`)
- `tests/live_matrix/mantle_responses.rs` -- Bedrock mantle lane matrix
  (OpenAI Responses vocabulary over
  `bedrock-mantle.<region>.api.aws/openai/v1`, bearer-signed): complete +
  stream on a bare gpt-oss model id; same env gating as `mantle_anthropic.rs`
- `tests/live_matrix/mantle_chat_completions.rs` -- Bedrock mantle lane matrix
  (OpenAI Chat Completions vocabulary over
  `bedrock-mantle.<region>.api.aws/openai/v1`, bearer-signed): complete +
  stream on a bare gpt-oss model id; same env gating as `mantle_anthropic.rs`
- `tests/live_matrix/openai_responses.rs` -- OpenAI Responses matrix against
  the chatgpt-oauth Codex endpoint
- `tests/live_matrix/gemini.rs` -- native Google Gemini matrix (x-goog-api-key
  header)
- `tests/live_matrix/oauth_codex.rs` -- OpenAI Responses via routectl-managed
  `oauth://codex` bearer source
- `tests/live_matrix/responses_ingress_live.rs` -- `POST /v1/responses`
  ingress over HTTP via the real axum server
- `tests/live_matrix/oauth_antigravity.rs` -- Cloud Code matrix (gemini +
  claude ids, complete / stream / tool call / thinking) via
  routectl-managed `oauth://antigravity` bearer source, plus an
  `#[ignore]`d sweep over the whole servable-model set
- `tests/live_anthropic_oauth.rs` -- live OAuth-bearer test against
  `api.anthropic.com`; `test = false` behind `live-integration`, then gated
  by env token file
- `tests/anthropic_forward_compat_stream.rs` -- full-pipeline integration
  tests for the Anthropic SSE forward-compat opaque-events fix; hand-crafted
  SSE wire-byte fixtures driven egress -> canonical -> ingress, asserting
  verbatim re-emission of unknown content_block types

## routectl-testkit

Dev-dependency crate: shared test doubles and harnesses every other crate's
  suites consume. It is a regular workspace member with a public API and its
  own `public-api/` baseline, so its modules get rows here like any other
  crate's -- what the header's sidecar exclusion omits is `*_tests.rs`
  companions, not this crate. A helper lives here rather than in a `tests/`
  support module whenever its callers span both compilation shapes
  (`#[cfg(test)]` inside `src/` and `tests/` integration binaries), since a
  dev-dependency crate is the only home that reaches both.

- `src/lib.rs` -- crate root; the in-process `tracing` capture double
  (`CapturedEvent` + `capture_events` / `with_capture` / `capture_lines`,
  thread-local subscriber for the captured closure's own thread only;
  `with_subscriber` runs a closure under a subscriber the caller brings, with
  the same protection), and
  `block_on_with_capture`, which drives a future on its own `current_thread`
  runtime with the capture installed on every runtime thread too, so
  `spawn_blocking` events are captured (call from a plain `#[test]`). One silent
  dispatch lives for the whole process so that no capture misses a shared line's
  first use (`capture_tests.rs`). Also `ClosingServer`, a loopback server that
  answers and hangs up; plus the
  `ScopedEnv` / `secret_file_ref` re-exports. Carries `#![warn(missing_docs)]`
- `src/scoped_env.rs` -- `ScopedEnv`, a restore-on-drop guard over one
  environment variable; std-only, and its `#[serial_test::serial]` requirement
  at call sites is a caller contract the guard cannot enforce
- `src/jwt.rs` -- `unsigned_jwt`, `openai_access_token`: synthetic tokens with
  given claims
- `src/loopback_vectors.rs` -- `LOOPBACK_BASE_URLS` / `NON_LOOPBACK_BASE_URLS`,
  the shared vectors that keep the router's cleartext check and the providers'
  proxy bypass classifying loopback hosts identically
- `src/redirect_pin.rs` -- `CrossHostRedirect`, the two-mock-server
  cross-host-redirect pin every credentialed egress lane's redirect regression
  test drives (`start` / `origin_uri` / `assert_not_followed` /
  `assert_target_untouched`)
- `src/tls_front.rs` -- `TlsFront`, a TLS listener with a freshly minted
  test root and leaf for one host that relays each connection to a plain-http
  mock, so a test can reach an egress decision that holds only for an
  `https` base with no port
- `src/bench_alloc.rs` -- `CountingAllocator` global allocator plus the
  deterministic `BenchCase` / `run_alloc_count` measurement harness the perf
  benches share (simple and batched case shapes, wall-time via criterion or
  allocation counts under `BENCH_ALLOC_COUNT=1`)
- `src/bench_fixtures.rs` -- `SpectrumProfile` -> `BenchFixture` synthetic
  request fixtures for the perf benches: the canonical `ChatRequest` plus raw
  wire bytes in both ingress dialects, seeded pseudo-random so two runs are
  byte-identical
- `src/temp_reaper.rs` -- `create_usage_dir`, `create_mitm_dir`,
  `reap_stale_test_dirs`: exclusive nonce-named per-process test temp dirs
  and their start-of-run reaper; safety rules in the module doc
- `src/secret_file.rs` -- `secret_file_ref`, a `file://` ref to an
  owner-only file in this process's reapable secret dir
- `src/reserved_port.rs` -- `reserve_port`, a loopback port for a server a
  test starts later, held on Linux until the test process ends
- `src/child_process.rs` -- `in_child(module, test, extra_env, body)` /
  `is_child`: runs one test's body in a child copy of the test binary over a
  scratch config home and an allowlisted environment, with a bounded wait, a
  bounded pipe drain that fails when a descendant keeps a pipe open or a read
  fails, a drop that never waits on the pipes and reports any still open, and
  a pass marker; callable from any crate's tests
- `src/cookie_probe.rs` -- `CookieFileProbe` (a FIFO at a scratch cookie-jar
  path reporting blocking reads and atomic replacement separately) and
  `in_child_with_cookie_override`, which runs a test body in a child whose
  `ROUTECTL_COOKIE_FILE` names a scratch path; unix only

## routectl-wiremock

- `src/lib.rs` -- what the workspace dependency `wiremock` names: `MockServer` and
  `MockServerBuilder` around the published ones, plus its re-exports;
  dev-only

## scripts/ -- the capture container path and fixture promotion

Shell, not Rust, and scoped: this section covers the container way to run a
capture, the shared `--out` confinement helper, the promotion step into the
committed corpus, and the commit-gate / repo-hygiene scripts with no other
named home. The rest of `scripts/` (the host capture rig, the scrub gate,
and everything else named by exact path with a runnable command) is not
mapped here -- reach it through [DEVELOPMENT.md](DEVELOPMENT.md). Shell
self-tests ARE listed because no cargo target runs them, so nothing else
names their paths.

Rule for adding to this section: before touching a file under `scripts/`,
grep both this file and `DEVELOPMENT.md` for its basename. Already named in
either -> no action here. Named in neither -> one row below, file-level
depth, navigation-only (what the file IS, not how it behaves) -- never a
new section or a second doc.

- `container/Dockerfile` -- the capture-cell image: a digest-pinned base,
  pinned installers for each shipped client (claude, codex, pi, hermes), and
  the runtime deps the shipped drivers invoke; its ARG defaults are the
  committed record of the claude, codex and hermes pins (each enforced at
  build time) and `ARG PINS_AS_OF` the date they were last refreshed
- `container/build.sh` -- local build of that image (`--claude-version`,
  `--codex-version`, `--hermes-version` with `--hermes-commit`, `--tag`,
  `--dry-run`, which prints the resolved pins); the pins default to the
  Dockerfile ARG defaults and the pi version is read from
  `container/pi/package-lock.json`
- `container/pi/package.json` -- the npm manifest for the image's pi client:
  its one pinned package
- `container/run_capture.sh` -- host wrapper that runs ONE capture inside the
  image; a caller of `capture_driver.sh`, taking `--scratch` / `--image` /
  `--name` / repeatable `--provider` / `--max-seconds` / `--tmp-size` plus a
  verbatim `--` passthrough of the runner's own argv. The one owner of the
  `ROUTECTL_DRIVER_<PROVIDER>_API_KEY` credential convention: per-provider
  resolution from the seat or the environment for its known providers
  (anthropic, openai, gemini, ollama, deepseek, opencode, nvidia,
  openrouter), with the chatgpt-oauth account-id variable, and `ROUTECTL_CAPTURE_ANTHROPIC_SEAT_LABEL` selecting
  the labelled anthropic seat; `bedrock` instead takes
  `--aws-profile` / `--aws-config` / `--aws-credential-file` and mounts a
  generated one-profile config plus the credential file read-only
- `container/aws_profile.py` -- host-side strict extractor of ONE AWS
  shared-config profile into the cell's minimal config (`/bin/cat <file>`
  credential_process only; fails closed, never echoes a value)
- `container/run_capture.test.sh` -- self-test for that wrapper: its
  per-code argument refusals plus an accept leg against a stub binary, stub
  seat, and stub driver, each refusal paired with its resolvable control
- `container/run_capture_aws.test.sh` -- sourced by that self-test: the
  bedrock AWS profile legs (mounted bytes, no foreign profile or file
  crossing, one refusal row per reader ambiguity)
- `container/image_scan.test.sh` -- per-layer credential scan of the image,
  driven by the repo's own scrub gate, with a planted positive control
- `container/isolation.test.sh` -- default-bridge network probe of the image;
  paired negative and control legs through one probe function
- `drivers/lib/cell_evidence.py` -- per-cell evidence writer the capture
  driver's cleanup trap runs (`extract-lines`, `settle`, `finalize`): the
  trace-derived artifacts and `client_result.json`, the request-row count,
  the post-stop usage verdict (clean daemon stop required), and error
  excerpts with upstream request ids rewritten; held credentials are looked for
  with percent and JSON escapes undone
- `drivers/lib/refused_replies.py` -- `RefusedReplies`: why routectl refused a
  provider's reply, each refusal counted once from the router's and the
  handler's trace lines; imported by `cell_evidence.py`
- `drivers/lib/kept_trace.py` -- keeps the end of a stopped run's trace as
  `.cell-evidence/stopped_trace.log`, or drops it when it holds a credential
- `drivers/lib/client_version.py` -- `--compare <binary> <wire>` verdict on a
  fixture's two client-version statements; the one owner of the comparison both
  promotion boundaries run
- `drivers/lib/confine.sh` -- sourced path-confinement helper
  (`abspath_lexical`, `abspath_physical`, `confine_out_under`); the one copy of
  the resolution pair and containment test every script taking a
  caller-supplied output directory uses
- `drivers/lib/ingress_kinds.sh` -- sourced ingress-dialect vocabulary
  (`INGRESS_KINDS`, `ingress_kind_is_known`, `ingress_kinds_list`); the one
  copy the capture rig, the driver runner, and the promotion script validate
  their expected-ingress pin against, welded to `IngressAdapter::id()` by
  the shell self-tests
- `drivers/lib/structural_shape.sh` -- sourced drift check for the shell
  self-tests' hand-written structural summary lines (`structural_line_drift`,
  `assert_structural_replica`, `assert_trace_replicas`): field shape derived
  from `log_safe.rs`'s emitter, plus the claimed pattern via `verify_pattern.py`
- `drivers/lib/pattern_applicability.tsv` -- the (pattern, dialect, driver)
  pairs whose captures can never show the case's wire pattern, each with its
  reason; `verify_pattern.py --applies` reads it and `capture_driver.sh`
  records such a cell `rig_skipped` instead of running the rig
- `drivers/config/bedrock-invoke.toml` -- committed lane config for Bedrock
  InvokeModel (the Anthropic Messages body) on bedrock-runtime (us-west-2),
  one `[models.<nick>]` entry per Claude model the lane runs (its primary
  and extras)
- `drivers/config/bedrock-converse.toml` -- committed lane config for the
  Converse API on bedrock-runtime (us-west-2), one `[models.<nick>]` entry
  per chat model the lane runs (its primary and extras)
- `drivers/config/bedrock-mantle.toml` -- committed lane config for the
  bedrock-mantle endpoint (us-east-1): its Messages, Responses and Chat
  Completions vocabularies, one `[models.<nick>]` entry per model the lane
  runs (its primary and extras)
- `drivers/config/openai-compat.ollama.toml` -- the `openai-compat` lane's
  Ollama Cloud variant: Chat Completions wire shape against ollama.com
- `drivers/config/openai-compat.deepseek.toml` -- the `openai-compat` lane's
  direct DeepSeek variant, on DeepSeek's reasoning dialect (paid, required)
- `drivers/config/anthropic-api.deepseek.toml` -- the `anthropic-api` lane's
  direct DeepSeek variant on its Anthropic Messages endpoint (paid, required)
- `drivers/config/openai-compat.opencode.toml` -- the `openai-compat` lane's
  opencode Go endpoint variant, billed models only (paid, opt-in)
- `drivers/config/openai-compat.nim.toml` -- the `openai-compat` lane's
  NVIDIA NIM variant (integrate.api.nvidia.com)
- `drivers/config/openai-compat.openrouter.toml` -- the `openai-compat`
  lane's OpenRouter variant, `:free` models only
- `drivers/config/openai-compat.openrouter-paid.toml` -- the `openai-compat`
  lane's one billed OpenRouter model (paid, opt-in)
- `drivers/config/gemini-cloud-code.toml` -- committed lane config for Gemini
  on the Cloud Code surface, credentialed by a managed `oauth://antigravity`
  login (no key file); held in `wire_watch/held_lanes.tsv`
- `drivers/config/lane_configs.py` -- stdlib checker behind
  `lane_configs.test.sh` (`wire-check`, `weld`, `regions`): `check_weld`,
  the one definition of the lane config / `models.tsv` /
  `model_sources.tsv` weld that `matrix.load_rows` also runs (including the
  switch-alias rule, `switch_alias_failures` over `SWITCH_ALIASES`, and the
  free-only rule for an unpaid OpenRouter lane, `free_only_failures` via
  `base_url_host`), and `read_model_sources`, the one `model_sources.tsv`
  reader
- `wire_watch/README.md` -- the wire-watch run's navigation home: the file
  table, the denominator, key files, cell states, evidence, running, report
- `wire_watch/cells.tsv` -- the committed denominator: one row per (driver,
  lane, connection mode) the run owes a result for, with its expected
  ingress, providers, key file and sweep tables
- `wire_watch/models.tsv` -- the models every `cells.tsv` lane runs or
  lists: one row per (lane, model) with its upstream id, tier (`primary`,
  `extra`, `listed`), family and thinking flag
- `wire_watch/model_sources.tsv` -- where each `models.tsv` lane's list came
  from: one row per lane with its state (`refreshed` / `hand`), as-of date,
  public source and support-window rule
- `wire_watch/matrix.py` -- `validate` / `expand`: runs the lane config weld
  (`lane_configs.check_weld`) and checks `cells.tsv` against the closed
  vocabularies in `load_rows` (keyless providers in `KEYLESS_PROVIDERS`,
  managed logins in `OAUTH_PROVIDERS`), expands it into cells (a
  `switch_model` case only on `switch_lanes` and outside
  `SWITCH_EXCLUDED_DRIVERS`), records the run's inputs (`run_inputs`, with
  the digest of each case file and lane config the planned cells use),
  applies lane holds (`read_holds`, `add_flag_holds`, `apply_holds`),
  preflights key files (`open_key_file`, `preflight`, `build_ledger`)
- `wire_watch/held_lanes.tsv` -- the held-lanes table: one row per lane the
  run plans but never launches, with its `NOT_RUN(held)` detail and a note
- `wire_watch/ledger.py` -- the run ledger: `CellState` / `Outcome` /
  reason vocabularies (`held` among the NOT_RUN reasons), the `advance`
  state machine, `ran`, `RunLedger` with its run identity, token budgets
  and `cell_timeout_s`, atomic `run.json` (schema 3 written,
  schemas 2 and 1 read; `write_atomic`, `load`); `RunInputs` records the
  harness pins, compiled clients, every `models.tsv` and `model_sources.tsv`
  row, the image, the `--only` globs and the case file and lane config
  digests
- `wire_watch/evidence.py` -- reader of one cell's `.cell-evidence/` into
  `CellEvidence` or `Incomplete(IncompleteReason)` (`read_dir`, `read_cell`)
- `wire_watch/run.py` -- the matrix runner: one `container/run_capture.sh`
  per cell under the concurrency, timeout, deadline, size and paid-lane
  token-budget bounds, with `run.json` written after every transition;
  `--commit` / `--binary-sha256` / `--seat-label` identity flags, the
  binary hash gate, `--image` recorded in `run.json`, repeatable `--hold`
  for a one-run lane hold, a 600 s default cell time limit recorded as
  `cell_timeout_s`, and `--plan` (with `--estimate-from`), which starts no
  cell
- `wire_watch/binary_snapshot.py` -- `resolve` / `digest` / `snapshot`: the
  routectl binary a run tests, hashed and copied into the run dir every cell
  mounts
- `wire_watch/lane_use.py` -- `use_by_lane` / `lane_use` / `LaneUse`: the
  one per-lane sum of a ledger's requests and tokens
- `wire_watch/paid_lanes.py` -- `load` / `dollars` / `lanes_admitted`: the
  paid-lanes table loader, its per-token dollar pricing, and the lanes of
  one admission (`required` or `opt-in`)
- `wire_watch/paid_lanes.tsv` -- the paid-lanes table: one row per paid
  lane with its admission, input, output and cache-read prices, source and
  date
- `wire_watch/budget.py` -- `parse_flags` / `check` / `mark_not_opted_in` /
  `Admission`: the `--token-budget` flags, the required-lane refusal, the
  `NOT_RUN(token-budget)` marking of an opt-in lane given no budget, and
  paid-lane launch admission
- `wire_watch/estimate.py` -- `render`: the text `run.py --plan` prints (the
  recorded image, harness pins, cell time limit, compiled-vs-harness lines
  and model sources, then cells per lane with their not-run lines by reason),
  with the `--estimate-from` per-lane use estimate
  (`load_source`)
- `wire_watch/compiled_clients.py` -- `read`: the Claude Code and Codex
  versions routectl presents upstream, read from the identity sources
- `wire_watch/harness_pins.py` -- `read`: the harness pins the capture image
  builds (Dockerfile ARG defaults, pi's lock) and `PINS_AS_OF`, read the way
  `container/build.sh` reads them
- `wire_watch/harness_summary.py` -- `pins` / `presents`: the harness pin
  lines and the compiled-vs-harness gap per presented client, shared by the
  report and the plan
- `wire_watch/sources_summary.py` -- `summarize` / `refreshed_line`: the
  per-lane model sources rows and refreshed count, shared by the report and
  the plan
- `wire_watch/cell_process.py` -- stops and reaps one cell's process group
  and removes its container (`stop`, `remove_container`, `sweep`, `close_out`,
  `spawn_runner`)
- `wire_watch/launch_key.py` -- `read_key`: one cell's key, read at launch
  from the descriptor `matrix.open_key_file` checked
- `wire_watch/scratch_size.py` -- `tree_size` / `runner_log_bytes`: a
  cell's scratch size, measured by descriptor without following links
- `wire_watch/seat_horizon.py` -- `read_expiry` / `cell_life`: the Claude
  seat token's expiry, read on the host, and the time one seat cell needs
- `wire_watch/report.py` -- turns a run dir into a dated `report-<stamp>/`
  holding `report.md` (run identity, cell time limit, image, harness pins,
  baseline, changes, new findings, lane verdict, wire shape not verified,
  harness x lane table, standing findings, findings set apart, findings kept
  from stopped or refused sessions, failed attempts, counts shown only, model
  sources, use per lane, cells), `cells.jsonl` and a byte copy of `run.json`,
  published only after a scrub check (`--report-dir`, `--key-dir`,
  `--root`, `--baseline`)
- `wire_watch/classify.py` -- `classify`: one final outcome per cell from
  `run.json` and the cell's evidence, keeping a rejection finding's
  provenance, the refusal reason, `driver_rc`, the shown-only `rig_rc`, the
  request counts, the learned verdicts, the FINDING markers (request errors,
  no request answered and unfinished wire checks among them) and, apart, what
  a stopped, refused or wrong-format session found (`Uncounted`);
  `completed` / `covers`: the one coverage rule (PASS or FINDING, driver exit
  0, none of `UNCOVERING_MARKERS`)
- `wire_watch/cells_record.py` -- `records` / `text` / `load`: writer and
  strict loader of `cells.jsonl`, the per-cell record kept with every
  report (writes schema `routectl-wire-watch-cells/3`; also reads `/2` and
  `/1`, with what each could not say about a cell in `Record.unrecorded`)
- `wire_watch/compare.py` -- `diff_inputs` / `compare_cells` /
  `finding_keys`: the inputs diff (edited case files and lane configs
  included) and per-cell comparison of two runs, each newly broken cell and
  each of its new items labelled against the baseline (`Change`), a changed
  cause with the one the baseline held
- `wire_watch/left_out.py` -- `missing_cells` / `missing_reasons` /
  `older_lines`: the planned cells `run.json` has no record of and no `--only`
  glob left out, and the header lines for a `run.json` too old to tell
- `wire_watch/set_apart.py` -- `classifier`: the findings `report.md` shows
  apart instead of as new keys (an overflow row beside detailed rows of the
  same lane and class)
- `wire_watch/baseline.py` -- `load` / `check`: loads a named kept report
  dir (`run.json` schema 2 or later) as the baseline and refuses an
  ineligible one by token; `--check DIR [--root REPO]` checks it before a run
- `wire_watch/lane_verdict.py` -- `denominator` / `verdicts` /
  `harness_lane_rows`: the per-lane verdict (`LaneState`) and finding counts
  (`FindingCounts`: new, standing, set apart and not in the baseline) over
  the full planned matrix, and the harness x lane rows
- `wire_watch/decide_md.py` -- renders the lane verdict, the harness x lane
  table, the changes, the new and standing findings, the findings set apart
  (`set_apart_section`), the findings kept from stopped or refused sessions
  (`uncounted_section`), and the wire shape not verified
  (`rig_refused_section`) sections of `report.md`, and the cell details on
  request counts and lost coverage
- `wire_watch/traffic.py` -- `read`: one cell's shown-only usage counts, the
  targets that answered it and its failed upstream attempts; decides nothing
- `wire_watch/traffic_md.py` -- renders the counts and failed attempts
  sections of `report.md` and the cell details for a refused cell that was
  answered and a PASS on a translated route
- `wire_watch/wire_dialects.py` -- `is_translated`: whether a wire lane's
  client and upstream speak different dialects
- `wire_watch/legs.py` -- `landing_leaf` / `legs_captured`: a cell's fixture
  directory name and which of the four wire legs that landed fixture holds
- `wire_watch/refusal.py` -- `load_rules` / `first_match` over
  `refusal_rules.tsv`, plus `key_expiry` for short-term Bedrock keys
- `wire_watch/refusal_rules.tsv` -- the upstream-refusal table that fixes a
  cell's outcome (NOT_RUN or FAILED) before its wire rows are read
- `wire_watch/mdtext.py` -- the report's Markdown escaper (`Md`, `esc`,
  `lit`, `num`, `cat`, `code`, `join`, `lines_text`)
- `wire_watch/strict_json.py` -- `loads`: strict JSON decoding for every
  file the wire-watch scripts read back
- `wire_watch/nofollow.py` -- `open_dir`: opens a caller-named directory
  without following a symlink at its final component
- `wire_watch/wire_watch.test.sh` -- self-test: `python3 -m unittest` over
  `wire_watch/tests/`
- `wire_watch/tests/report_cells.py` -- shared run-directory builders for the
  report tests, written through the real ledger and evidence writers
- `wire_watch/tests/test_report.py` -- unit tests of `report.py` and
  `classify.py` over those run directories
- `wire_watch/tests/test_report_inputs.py` -- unit tests of the report's
  recorded-inputs header and model sources table, and of `sources_summary.py`
- `wire_watch/tests/test_report_baseline.py` -- unit tests of
  `report.py --baseline` against kept report dirs
- `wire_watch/tests/test_report_rig_refused.py` -- unit tests of the
  report's per-lane wire shape not verified count from each cell's `rig_rc`
- `wire_watch/tests/test_baseline.py`, `test_cells_record.py`,
  `test_compare_cells.py`, `test_compare_inputs.py`, `test_decide_md.py`,
  `test_lane_verdict.py`, `test_mdtext.py` -- unit tests of the module each
  names
- `wire_watch/tests/test_classify_facts.py` -- unit tests of the facts
  `classify.py` keeps beside an outcome (provenance, driver exit, markers,
  learned verdicts)
- `wire_watch/tests/test_completion.py` -- tests of coverage by completed
  session through the lane verdict, the comparison and the rendered report,
  the baseline labels, and findings kept from stopped or refused sessions
- `wire_watch/tests/test_check_incomplete.py` -- tests that a wire check that
  did not finish is a finding by itself and removes coverage, against
  baselines of each record schema
- `wire_watch/tests/test_request_errors.py` -- tests of request errors and
  sessions with no answered request through the outcome, coverage, the
  comparison and the report; welds the error classes to the Rust source
- `wire_watch/tests/test_cause_change.py` -- tests that a changed rejection
  cause or learned verdict is new and names the one the baseline held
- `wire_watch/tests/test_lane_states.py` -- tests of the states and finding
  counts in the lane verdict and harness x lane tables
- `wire_watch/tests/test_left_out.py` -- tests of planned cells with no
  record, edited case files and lane configs, and older `run.json` files in
  the report
- `wire_watch/tests/test_traffic.py` -- tests of the counts, failed attempts,
  answering targets and translated-route notes, and that none changes a
  result; welds the count names to the Rust source
- `wire_watch/tests/test_wire_dialects.py` -- unit tests of
  `wire_dialects.py`, welded to the Rust source
- `wire_watch/tests/inputs_fixture.py` -- a schema 3 `RunInputs` for tests
  that do not test the inputs, plus a copier of the committed files
  `matrix.run_inputs` reads into a throwaway repo root
- `wire_watch/tests/held_clock_run.py` -- launcher that runs `run.py`'s
  `main` with the wall clock held and the monotonic clock advanced per cell
  spawn, both set by `WIRE_WATCH_TEST_*` environment variables
- `wire_watch/tests/ledger_write_run.py` -- launcher that runs `run.py`'s
  `main` with one `run.json` write held back, or added by a run the lock
  refused, both set by `WIRE_WATCH_TEST_*` environment variables
- `wire_watch/tests/recorded_start_run.py` -- launcher that runs `run.py`'s
  `main` with each runner spawn held until the stub records its start;
  `hold_until_recorded` is the same hold for a test in process
- `wire_watch/tests/test_compiled_clients.py` -- unit tests of
  `compiled_clients.py` over the committed tree and planted trees
- `wire_watch/tests/test_harness_pins.py` -- unit tests of `harness_pins.py`,
  welded to `container/build.sh --dry-run` over the committed tree and a
  planted copy
- `wire_watch/tests/test_usage_settlement.py` -- unit tests of the
  request-row count, the usage verdict and `settle`, driven through
  `cell_evidence.py` against a lagging stub ledger
- `wire_watch/testdata/run-schema1.json` -- a schema 1 `run.json` sample
  the ledger, lane-use, plan, baseline and report tests read back
- `wire_watch/testdata/run-schema2.json` -- a schema 2 `run.json` sample
  the ledger, plan, baseline and report tests read back
- `wire_watch/testdata/cells-schema1.jsonl` -- a schema 1 `cells.jsonl`
  sample, written from synthetic cells
- `wire_watch/testdata/cells-schema2.jsonl` -- a schema 2 `cells.jsonl`
  sample, written from the same cells
- `wire_watch/testdata/clean-control.health.json` -- recorded `/status/health`
  snapshot of the planted-drop clean-control cell
- `wire_watch/testdata/request-leg-plant.health.json` -- recorded
  `/status/health` snapshot of the planted-drop request-leg cell
- `wire_watch/tests/test_refused_replies.py` -- the refused-reply reader over
  recorded lines, its welds to the Rust emitters, and the report section
- `wire_watch/tests/test_kept_trace.py` -- unit tests of `kept_trace.py`
- `wire_watch/testdata/refused-replies.trace.log` -- recorded styled lines of
  refused and cut-off replies over one-target and two-target chains
- `wire_watch/testdata/request-finished.trace.log` -- recorded styled
  `request finished` trace lines the request-row count fixtures are checked
  against
- `promote_fixture.sh` -- promotion of one captured fixture from a scratch
  root into the committed driver corpus (`--from`, `--scratch-root`,
  `--expected-ingress`, `--to`); re-runs the landing gates on the staged copy
  (scrub `--check`, the wire-pattern predicate, the connection-mode /
  MITM-seam-header coherence check, the traced-ingress-vs-pin check, and the
  client-version comparison) because a scratch fixture is hand-editable
- `promote_fixture.test.sh` -- self-test for the promotion script
- `public-api.sh` -- informational public-API drift check: diffs each
  library crate's cargo-public-api surface against its checked-in baseline
  (`generate`, `--check` per crate or `all`); CI reports it through
  `public-api-report.sh` without failing, locally it runs on demand
- `public-api-report.sh` -- informational wrapper over `public-api.sh
  --check all`: passes its output through, then prints one GitHub Actions
  annotation (and one `GITHUB_STEP_SUMMARY` line when set) classifying the
  run as clean, drift (crates named), or could-not-run (reason); always
  exits 0. Self-tested in `test-gate.test.sh`, which also pins that CI's
  `public-api` job runs it, continues on error, and is not in
  `required.needs`, and that no hook runs the check
- `bench.sh` -- perf bench runner: the workspace's criterion targets plus
  the allocation-count pass, with a two-run noise contract, writing a
  distilled baseline record to an output dir
- `check-internal-ids.sh` -- internal-planning-ID scanner shared by the
  pre-commit, commit-msg, and CI stages (`--staged`, `--commit-msg`,
  `--range`, `--history`, `--commit-range`), plus `--push-inputs`, which
  resolves the CI job's per-scan inputs; the single source of truth for
  the pattern set and for its two line-level exemptions (the self-test's
  control slug, and a `package-lock.json` integrity checksum line)
- `check-internal-ids.test.sh` -- self-test for the internal-ID scanner, its
  exit contract, and its gate wiring
- `check-log-display.sh` -- production log-sink inventory entry point: fails
  unless `routectl-cli/src/log_sink.rs` is the only production subscriber and
  wires the escaping formatter
- `check-log-display.py` -- the inventory checker `check-log-display.sh` runs:
  a Rust lexer, `cargo metadata` target walk, and the approved-module pin
- `check-log-display.test.sh` -- self-test for the log-sink inventory
- `check-subject-length.sh` -- commit-msg stage gate rejecting a commit
  subject line over the configured character limit
- `check-subject-length.test.sh` -- self-test for the subject-length gate
- `check-aws-lc-pin.sh` -- commit-gate and CI check that `ci.yml` and
  `release.yml` pin `aws-lc-sys` to its vendored, static AWS-LC build in the
  top-level `env:`, set no AWS-LC override anywhere else, and run
  `assert-aws-lc-env.sh` right after checkout in every non-exempt job
- `check-aws-lc-pin.test.sh` -- self-test for the AWS-LC build-pin check
- `assert-aws-lc-env.sh` -- CI preflight, the step after checkout in every
  non-exempt job, that fails when the process environment carries any AWS-LC
  build override other than the two exact workflow pins; prints variable
  names only
- `assert-aws-lc-env.test.sh` -- self-test for the AWS-LC environment
  preflight
- `check-release-linkage.sh` -- release-workflow check that a staged Linux
  binary has no NEEDED `libssl` / `libcrypto` entry and does have
  `libc.so.6` (via `readelf -d`)
- `check-release-linkage.test.sh` -- self-test for the release linkage
  check; compiles its control binaries with `cc`
- `check-nav-index.sh` -- check that every `crates/**/*.rs` (minus
  `*_tests.rs` sidecars) and every `scripts/**/*.sh` appears by path in this
  file or `DEVELOPMENT.md`; existence only, never row wording or freshness.
  The bare run is the advisory full report; `--enforce` is the commit-stage
  leg, failing only on a gap outside `check-nav-index.allowlist`, a stale
  allowlist entry, or an entry absent from the base revision's allowlist
  (HEAD, or `NAV_INDEX_BASE`); CI runs it too
- `check-nav-index.allowlist` -- the pre-existing gaps `--enforce` tolerates;
  sorted, one path per line, only ever shrinks
- `check-nav-index.test.sh` -- self-test for the navigation-index check,
  both modes, with new-file and stale-entry failing controls
- `check-live-gate-isolation.sh` -- hostile-environment check proving the
  standard all-features gate (`test-gate.sh workspace-all-features`) makes
  zero network attempts under planted credentials inside private network
  and mount namespaces, every leg under a scratch HOME and XDG_CONFIG_HOME;
  CI's only workspace test run
- `check-live-gate-isolation.test.sh` -- self-test for that check's static
  contract: deadline budget vs the CI step timeout, the fixed planted
  credential names, run-from-anywhere source resolution, its live-target
  list matching every live `test = false` target in the crate manifests,
  the gate registry's conservation selection matching workspace-all-features,
  and each leg's scratch HOME / XDG_CONFIG_HOME with the toolchain homes
  passed through
- `net-oracle.py` -- the loopback packet-capture attempt recorder (plus DNS
  responder) that check runs inside the namespace
- `install/README.md` -- the release install script's navigation home: its
  files (`install.sh`, `install.test.sh`), environment variables and output
- `install/install.sh` -- the POSIX sh release install script each release
  publishes as an asset (`ROUTECTL_INSTALL_DIR`, `ROUTECTL_INSTALL_BASE_URL`)
- `install/install.test.sh` -- behavior test for the install script against
  `file://` release stages with stub `uname` and `cosign`; run by CI and by
  the release workflow
