//! OpenAI Responses request body -> canonical `ChatRequest`.
//!
//! Inverse of the openai-responses egress. The Responses wire body is a
//! flat tagged-union `input[]` array plus top-level controls
//! (`instructions`, `tools`, `tool_choice`, `reasoning`,
//! `max_output_tokens`, `text`, `store`, `previous_response_id`, ...).
//! `translate_request` walks the union back into canonical
//! `messages[]` and lifts the top-level controls into their canonical
//! homes:
//!
//! - `instructions` (string)            -> `system`
//! - `input` (string | item array)      -> `messages[]`
//!   - `message`                        -> `Message` (user/assistant/system)
//!   - `function_call`                  -> assistant `tool_calls[]`
//!   - `function_call_output`           -> `Role::Tool` message
//!   - `reasoning`                      -> assistant `reasoning_details[]`
//!   - unknown item kind                -> preserved verbatim for a
//!     same-dialect Responses egress to replay (never 500)
//! - `tools`                            -> `tools[]` (ToolDef)
//! - `additional_tools` input item      -> its function declarations merged
//!   into `tools[]`, a later same-name function replacing the earlier one;
//!   every other flat declaration stays out of `tools[]` (the item is still
//!   preserved verbatim for same-dialect replay). "Function declaration"
//!   means one `CustomTool::from_responses_function` accepts; the Responses
//!   egress applies the same predicate, `CustomTool::responses_function_name`,
//!   to the replayed item.
//! - `namespace` containers (either carrier) -> members flattened into
//!   `tools[]` under their bare names (see `tools.rs`)
//! - `tool_choice`                      -> `tool_choice` (named-forcing shape normalized to nested)
//! - `reasoning` (object)               -> `reasoning` (ReasoningConfig)
//! - `max_output_tokens`                -> `max_tokens`
//! - `text.format`                      -> `response_format`
//! - `model`                            -> `model` (alias-header override)
//! - everything else                    -> `provider_extras` (forward-compat)
//!
//! Statefulness contract (deterministic, never a silent wrong answer):
//! - `previous_response_id` or `conversation` present (non-null) -> 400
//!   (`Error::Validation`). The client omitted prior context expecting the
//!   server to resolve it; routectl is stateless and cannot, so answering
//!   would be wrong.
//! - `background: true` -> 400. It asks the server to keep the response
//!   for later retrieval, which a stateless proxy cannot do.
//! - `store: true` (no previous_response_id) -> accepted, persistence
//!   ignored with a WARN (once per process). The full turn is present, so the answer is
//!   correct; retrieval-by-id later just won't work because routectl
//!   never stores.
//! - `store: false` / absent -> normal stateless path.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::HeaderMap;
use serde_json::{Map, Value};

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite};
use routectl_core::{
    ChatRequest, ContentPart, Error, KnownContentPart, Message, MessageContent, ReasoningConfig,
    ReasoningDetail, ReasoningDetailKind, RefusalReason, ResponsesInputItemMembers,
    ResponsesPassthroughItem, Result, Role, SystemContent,
};

use routectl_providers::openai_responses::{
    FUNCTION_CALL_OUTPUT_ITEM_KEYS, INPUT_IMAGE_FILE_KEYS, INPUT_IMAGE_KEYS, INPUT_TEXT_KEYS,
    MESSAGE_ITEM_KEYS, OUTPUT_TEXT_KEYS, TOOL_OUTPUT_TEXT_KEYS,
};

use super::breakpoints::BREAKPOINT_KEY;
use super::item_order::ItemOrder;
use crate::ingress::read_alias_header;
use crate::ingress::session_key::{first_session_header, resolve_session_key};
use routectl_core::OPENAI_RESPONSES_V1;

/// Responses `input[]` item kind that declares tools inline instead of in
/// the top-level `tools` array (responses-lite clients omit `tools`
/// entirely and send every declaration this way).
const ADDITIONAL_TOOLS_ITEM: &str = "additional_tools";

/// Members of a `message` input item the canonical message models: the
/// names the Responses egress writes on the item. Every other member rides
/// the message's carrier.
const MESSAGE_ITEM_MEMBERS: &[&[&str]] = &[MESSAGE_ITEM_KEYS];

/// Members of a `function_call_output` input item the canonical tool message
/// models; every other member rides the message's carrier.
const FUNCTION_CALL_OUTPUT_MEMBERS: &[&[&str]] = &[FUNCTION_CALL_OUTPUT_ITEM_KEYS];

/// Members of an `input_text` / `output_text` block the canonical text part
/// models: every name a Responses text block the egress rebuilds it as
/// writes, plus the per-block cache breakpoint, which the breakpoint record
/// owns.
const TEXT_BLOCK_MEMBERS: &[&[&str]] = &[
    INPUT_TEXT_KEYS,
    OUTPUT_TEXT_KEYS,
    TOOL_OUTPUT_TEXT_KEYS,
    &[BREAKPOINT_KEY],
];

/// Members of an `input_image` block the canonical image part models, plus
/// the per-block cache breakpoint.
const IMAGE_BLOCK_MEMBERS: &[&[&str]] = &[INPUT_IMAGE_KEYS, &[BREAKPOINT_KEY]];

/// As [`IMAGE_BLOCK_MEMBERS`], for a block that names its image by file id.
const FILE_IMAGE_BLOCK_MEMBERS: &[&[&str]] =
    &[INPUT_IMAGE_KEYS, INPUT_IMAGE_FILE_KEYS, &[BREAKPOINT_KEY]];

/// Top-level Responses request fields handled explicitly below. Anything
/// NOT in this set is swept into `provider_extras` so a future Responses
/// field reaches the egress without a code edit (forward-compat seam,
/// mirroring the openai / anthropic ingress sweeps).
const HANDLED_TOP_LEVEL_FIELDS: &[&str] = &[
    "model",
    "instructions",
    "input",
    "tools",
    "tool_choice",
    "reasoning",
    "max_output_tokens",
    "text",
    "stream",
    "temperature",
    "top_p",
    "store",
    "previous_response_id",
];

pub(super) fn translate_request(headers: &HeaderMap, body: Value) -> Result<ChatRequest> {
    let mut obj = match body {
        Value::Object(map) => map,
        _ => {
            return Err(Error::Validation(
                "openai-responses ingress: request body is not an object".into(),
                RefusalReason::Unparseable,
            ));
        }
    };

    // Statefulness contract: reject server-side conversation state before
    // doing any other work. previous_response_id or conversation means the
    // client omitted prior context expecting the server to resolve it, and
    // background asks the server to keep the response -- routectl never
    // holds that state, so answering would be a silent wrong answer.
    reject_server_state(&obj)?;
    // store:true is accepted (the turn is self-contained) but the
    // persistence intent is ignored; warn so the operator knows
    // retrieval-by-id won't work against a stateless proxy.
    warn_on_store(&obj);

    // model (overridden by the alias header when present).
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut req = ChatRequest {
        model,
        ..Default::default()
    };

    // instructions -> system.
    let sent_instructions = obj.contains_key("instructions");
    if let Some(system) = take_instructions(&mut obj) {
        req.system = Some(system);
    }

    // input -> messages[]. Unmodeled item kinds are captured verbatim
    // into routectl_internal for a same-dialect Responses egress replay
    // (see build_messages) rather than dropped. Tool declarations from
    // `additional_tools` items are held until the top-level tools parse.
    let mut origins = InputOrigins::default();
    let mut breakpoint_sites = Vec::new();
    let mut item_edits = Vec::new();
    let mut item_order = ItemOrder::default();
    let additional_tools: Vec<Value> = match obj.remove("input") {
        Some(input) => {
            breakpoint_sites = super::breakpoints::collect_sites(&input);
            let ParsedInput {
                messages,
                passthrough,
                additional_tools,
                origins: input_origins,
                item_members,
                item_edits: edits,
                item_order: order,
                thinking_left_out,
            } = build_messages(input);
            if thinking_left_out {
                super::claude_reasoning::count_thinking_after_search();
            }
            req.routectl_internal.responses_thinking_left_out = thinking_left_out;
            item_edits = edits;
            item_order = order;
            req.messages = messages.into();
            req.routectl_internal.responses_input_passthrough = passthrough;
            req.routectl_internal.responses_item_members = item_members;
            origins = input_origins;
            additional_tools
        }
        None => Vec::new(),
    };

    // Lift the leading in-array system/developer messages into req.system;
    // a later one stays at its index as Role::System for the egress to
    // place, recorded below when it was a developer item.
    let lifted = crate::ingress::lift_system_messages(&mut req);
    let lift_edits = system_lift_edits(sent_instructions, &lifted, &origins);
    req.routectl_internal.declared_edits.extend(lift_edits);
    req.routectl_internal
        .declared_edits
        .extend(kept_item_edits(item_edits, &lifted, &origins));
    req.routectl_internal.responses_item_order = item_order.without(&lifted.indices);
    req.routectl_internal.responses_developer_turns = kept_developer_turns(&origins, &lifted);
    req.routectl_internal.responses_cache_breakpoints = super::breakpoints::resolve(
        breakpoint_sites,
        &req.messages,
        &origins.items,
        &lifted.indices,
    );

    // tools -> ToolDef[], namespace containers flattened.
    let (tools, namespaces) =
        super::tools::build_tools(obj.remove("tools").as_ref(), &additional_tools);
    req.tools = tools;
    req.routectl_internal.responses_namespaces = namespaces;

    // tool_choice -> canonical tool_choice. The Responses wire uses a
    // flat named-forcing shape; normalize it to the nested OpenAI form
    // every egress mapper already consumes (see normalize_tool_choice).
    if let Some(tc) = obj.remove("tool_choice")
        && !tc.is_null()
    {
        req.tool_choice = Some(normalize_tool_choice(tc));
    }

    // reasoning object -> ReasoningConfig (effort) + a provider_extras
    // remainder carrying the Responses-dialect sub-keys (summary/context/
    // mode/any future field) canonical ReasoningConfig does not model.
    // Mirrors the text/text_without_format remainder handling below; the
    // remainder is merged into provider_extras after the sweep.
    let reasoning_remainder = match obj.remove("reasoning") {
        Some(reasoning) => {
            let (cfg, remainder) = build_reasoning(reasoning);
            req.reasoning = cfg;
            req.routectl_internal.anthropic_thinking_display =
                remainder.as_ref().and_then(summary_display);
            remainder
        }
        None => None,
    };

    // max_output_tokens -> max_tokens.
    if let Some(max) = obj.remove("max_output_tokens").and_then(|v| v.as_u64()) {
        req.max_tokens = Some(clamp_u32(max));
    }

    // text.format -> response_format (canonical structured-output slot).
    // The unhandled remainder of the text object (e.g., text.verbosity)
    // is saved for forward-compat: "text" is in HANDLED_TOP_LEVEL_FIELDS
    // so the extras sweep never sees it; we forward the remainder manually.
    let text_remainder = if let Some(text) = obj.remove("text") {
        if let Some(format) = extract_text_format(&text) {
            req.response_format = Some(format);
        }
        text_without_format(text)
    } else {
        None
    };

    // Plain scalar passthroughs that canonical models directly.
    if let Some(stream) = obj.remove("stream").and_then(|v| v.as_bool()) {
        req.stream = Some(stream);
    }
    if let Some(temp) = obj.remove("temperature").and_then(|v| v.as_f64()) {
        req.temperature = Some(temp);
    }
    if let Some(top_p) = obj.remove("top_p").and_then(|v| v.as_f64()) {
        req.top_p = Some(top_p);
    }

    // Forward-compat sweep: anything left that this ingress did not
    // consume is stashed in provider_extras so the egress can forward it
    // verbatim. store / previous_response_id are removed here so neither
    // leaks downstream (previous_response_id already 400'd above; store
    // is intentionally not forwarded -- the upstream the request lands on
    // is chosen by the router, and forwarding a stale persistence flag
    // could surprise it).
    let mut extras = sweep_extras(obj);
    // Merge the text remainder (subfields other than "format") so they
    // survive the boundary even though "text" is a handled top-level key.
    if let Some(rem) = text_remainder {
        extras.insert("text".into(), Value::Object(rem));
    }
    // Merge the reasoning remainder (summary/context/mode/future) so the
    // Responses egress can re-emit it; every non-Responses egress drops it
    // as a routectl-managed key (leak-guard lives on those egresses).
    if let Some(rem) = reasoning_remainder {
        extras.insert("reasoning".into(), Value::Object(rem));
    }
    if !extras.is_empty() {
        req.provider_extras = Some(Value::Object(extras));
    }

    // Alias header override (mirrors openai / anthropic ingress): the
    // wire model passes through verbatim unless the harness pins an alias.
    if let Some(alias) = read_alias_header(headers) {
        req.model = alias;
    }

    req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;

    // Capture the INBOUND per-conversation key: a curated allowlist header
    // first, else the body's top-level `prompt_cache_key`. Read AFTER the
    // sweep installs the extras so one read covers the whole body-side
    // vocabulary. The copy in provider_extras is left untouched, so the
    // egress still forwards it verbatim.
    // Owned so the read is finished before the assignment borrows `req`.
    let body_session_key = req
        .provider_extras
        .as_ref()
        .and_then(|extras| extras.get("prompt_cache_key"))
        .and_then(Value::as_str)
        .map(str::to_string);
    req.routectl_internal.inbound_session_key =
        resolve_session_key(first_session_header(headers), body_session_key.as_deref());

    Ok(req)
}

// ---------------------------------------------------------------------------
// Statefulness contract
// ---------------------------------------------------------------------------

/// Reject a request that relies on server-side state. routectl is
/// stateless: it never persists prior turns, conversations or responses,
/// so it cannot resolve a reference to one (`previous_response_id`,
/// `conversation`) or keep a response for later retrieval (`background:
/// true`). Answering anyway would be a silent wrong answer, so this is a
/// hard 400. An explicit `null` (and `background: false`) is the "not set"
/// shape and passes.
fn reject_server_state(obj: &Map<String, Value>) -> Result<()> {
    let Some(member) = server_state_member(obj) else {
        return Ok(());
    };
    Err(Error::Validation(
        format!(
            "openai-responses ingress: routectl is stateless and does not support server-side \
             conversation state ({member}). Configure the client to send the full \
             conversation input each turn (disable store / unset {member})."
        ),
        RefusalReason::PreviousResponseId,
    ))
}

/// The first top-level member of `obj` that asks for server-side state.
fn server_state_member(obj: &Map<String, Value>) -> Option<&'static str> {
    let is_set = |key: &str| obj.get(key).is_some_and(|v| !v.is_null());
    if is_set("previous_response_id") {
        return Some("previous_response_id");
    }
    if is_set("conversation") {
        return Some("conversation");
    }
    if obj.get("background").and_then(Value::as_bool) == Some(true) {
        return Some("background");
    }
    None
}

/// Latch for [`warn_on_store`]: a client that sends `store: true` sends it
/// on every turn, so the heads-up is useful once per process, not per request.
static STORE_IGNORED_WARNED: AtomicBool = AtomicBool::new(false);

/// Warn when the client asked the server to persist the response
/// (`store: true`) without a `previous_response_id`. The current turn is
/// self-contained, so routectl answers it correctly; it simply never
/// persists, which means a later retrieval-by-id against this proxy would
/// find nothing. Not an error -- only a heads-up for the operator.
fn warn_on_store(obj: &Map<String, Value>) {
    warn_on_store_once(obj, &STORE_IGNORED_WARNED);
}

pub(super) fn warn_on_store_once(obj: &Map<String, Value>, warned: &AtomicBool) {
    if obj.get("store").and_then(Value::as_bool) == Some(true)
        && !warned.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            "openai-responses ingress: store=true ignored (routectl is stateless; the current \
             turn is answered from the full input, but the response is never persisted, so a \
             later retrieval by response id will not work)"
        );
    }
}

// ---------------------------------------------------------------------------
// instructions -> system
// ---------------------------------------------------------------------------

/// Lift the top-level `instructions` string into canonical `system`.
/// An empty string is treated as "no system prompt" and dropped.
fn take_instructions(obj: &mut Map<String, Value>) -> Option<SystemContent> {
    let s = obj.remove("instructions")?;
    let text = s.as_str()?;
    if text.is_empty() {
        return None;
    }
    Some(SystemContent::Text(text.to_string()))
}

// ---------------------------------------------------------------------------
// input -> messages[]
// ---------------------------------------------------------------------------

/// The result of walking a Responses `input` field: the canonical
/// conversation turns plus any `input[]` items whose `type` this ingress
/// does not model. The unmodeled items are carried verbatim so a
/// same-dialect Responses egress can replay them (see the passthrough
/// note on [`build_messages_from_items`]).
struct ParsedInput {
    messages: Vec<Message>,
    passthrough: Vec<ResponsesPassthroughItem>,
    /// Tool declarations carried by `additional_tools` input items, in
    /// input order.
    additional_tools: Vec<Value>,
    origins: InputOrigins,
    /// Unmodeled members of `function_call` and `reasoning` items.
    item_members: ResponsesInputItemMembers,
    /// The normalization edits each item takes on the way back out, keyed
    /// by its `input[]` index.
    item_edits: Vec<(usize, DeclaredEdit)>,
    item_order: ItemOrder,
    /// Whether Claude thinking after a search of its turn was left out.
    thinking_left_out: bool,
}

/// Where each canonical message came from in the client's `input[]`. Items
/// and messages do not correspond one to one: a `function_call` or
/// `reasoning` item attaches to the message before it, and an unmodeled
/// item is no message at all.
#[derive(Default)]
struct InputOrigins {
    /// The `input[]` index of each message, by message index.
    items: Vec<usize>,
    /// The `input[]` indices of the `developer`-role message items.
    developer: Vec<usize>,
}

/// The edits the system-message lift makes to a Responses body: every
/// lifted leading item leaves `input[]` and its text lands in `instructions`, which
/// is rewritten when the client sent the field and added when it did not. A
/// `developer` item the lift kept in place, later or carrying what stays in
/// place, keeps its role (see
/// [`kept_developer_turns`]), so it is no edit.
fn system_lift_edits(
    sent_instructions: bool,
    lifted: &crate::ingress::LiftedSystem,
    origins: &InputOrigins,
) -> Vec<DeclaredEdit> {
    let mut edits = Vec::new();
    let mut declare = |path: String, kind: EditKind| {
        if let Ok(edit) = DeclaredEdit::new(EditSite::SystemMessageLift, path, kind) {
            edits.push(edit);
        }
    };
    let lifted_items: Vec<usize> = lifted
        .indices
        .iter()
        .filter_map(|&message| origins.items.get(message).copied())
        .collect();
    if !lifted_items.is_empty() {
        let kind = if sent_instructions {
            EditKind::Rewrite
        } else {
            EditKind::Add
        };
        declare("/instructions".to_string(), kind);
    }
    for item in &lifted_items {
        declare(format!("/input/{item}"), EditKind::Remove);
    }
    edits
}

/// The post-lift `messages` index of every `developer` item the lift kept in
/// place, ascending. Canonical has no developer role, so the item became a
/// system turn; this record lets the Responses egress send it back as the
/// client wrote it.
fn kept_developer_turns(
    origins: &InputOrigins,
    lifted: &crate::ingress::LiftedSystem,
) -> Vec<usize> {
    origins
        .items
        .iter()
        .enumerate()
        .filter(|(message, _)| lifted.indices.binary_search(message).is_err())
        .enumerate()
        .filter(|(_, (_, item))| origins.developer.binary_search(item).is_ok())
        .map(|(kept, _)| kept)
        .collect()
}

/// Turn the Responses `input` field into canonical `messages[]`. `input`
/// is either a bare string (one user message) or an array of tagged
/// items. Tool calls collected from `function_call` items attach to the
/// most recent assistant message so the canonical assistant turn carries
/// its `tool_calls`. Item kinds this ingress does not model are captured
/// into `ParsedInput::passthrough` rather than dropped.
fn build_messages(input: Value) -> ParsedInput {
    match input {
        Value::String(text) => ParsedInput {
            messages: vec![user_text_message(text)],
            passthrough: Vec::new(),
            additional_tools: Vec::new(),
            origins: InputOrigins::default(),
            item_members: ResponsesInputItemMembers::default(),
            item_edits: text_input_edit()
                .into_iter()
                .map(|edit| (0, edit))
                .collect(),
            item_order: ItemOrder::default(),
            thinking_left_out: false,
        },
        Value::Array(items) => build_messages_from_items(items),
        // Any other shape is unusable as conversation input; degrade to
        // an empty message list rather than panicking. The request will
        // still carry instructions / tools, and the upstream surfaces its
        // own error if it needs input.
        other => {
            tracing::warn!(
                kind = %value_type_name(&other),
                "openai-responses ingress: `input` is neither a string nor an array; ignoring"
            );
            ParsedInput {
                messages: Vec::new(),
                passthrough: Vec::new(),
                additional_tools: Vec::new(),
                origins: InputOrigins::default(),
                item_members: ResponsesInputItemMembers::default(),
                item_edits: Vec::new(),
                item_order: ItemOrder::default(),
                thinking_left_out: false,
            }
        }
    }
}

fn build_messages_from_items(items: Vec<Value>) -> ParsedInput {
    let mut messages: Vec<Message> = Vec::with_capacity(items.len());
    let mut passthrough: Vec<ResponsesPassthroughItem> = Vec::new();
    let mut additional_tools: Vec<Value> = Vec::new();
    // Count of modeled (non-passthrough) input items seen so far. Recorded
    // on each preserved item as its "modeled-prefix index" so the Responses
    // egress can splice the item back at its original conversation position
    // instead of appending it after every modeled item.
    let mut modeled_prefix: usize = 0;
    let mut origins = InputOrigins::default();
    let mut item_members = ResponsesInputItemMembers::default();
    let mut item_edits = Vec::new();
    let mut item_order = ItemOrder::default();
    let mut turn_search = super::claude_reasoning::TurnSearch::default();
    let mut thinking_left_out = false;
    for (index, item) in items.into_iter().enumerate() {
        item_edits.extend(
            item_normalize_edits(index, &item)
                .into_iter()
                .map(|edit| (index, edit)),
        );
        let leaves_out = turn_search.leaves_out(&item);
        thinking_left_out |= leaves_out;
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        let is_message = kind == "message" || (kind.is_empty() && item.get("role").is_some());
        if is_message && item.get("role").and_then(Value::as_str) == Some("developer") {
            origins.developer.push(index);
        }
        match kind {
            // A `message` item that omits `type` is tolerated: the
            // Responses API treats a `{role, content}` object as an
            // implicit message. Handle the empty-kind case as a message
            // when it carries a role.
            "message" => {
                push_message_item(&mut messages, &item);
                item_order.message(&messages, index);
                modeled_prefix += 1;
            }
            "" if item.get("role").is_some() => {
                push_message_item(&mut messages, &item);
                item_order.message(&messages, index);
                modeled_prefix += 1;
            }
            "function_call" => {
                super::item_members::capture_function_call(&mut item_members, index, &item);
                attach_function_call(&mut messages, &item);
                item_order.function_call(&messages, index);
                modeled_prefix += 1;
            }
            "function_call_output" => {
                messages.push(function_call_output_message(&item));
                item_order.tool_output(&messages, index, &item);
                modeled_prefix += 1;
            }
            "reasoning" => {
                super::item_members::capture_reasoning(&mut item_members, index, &item);
                if !leaves_out {
                    attach_reasoning(&mut messages, &item);
                }
                item_order.reasoning(&messages, index, &item);
                modeled_prefix += 1;
            }
            other => {
                if other == ADDITIONAL_TOOLS_ITEM
                    && let Some(declared) = item.get("tools").and_then(Value::as_array)
                {
                    additional_tools.extend(declared.iter().cloned());
                }
                // Unmodeled item kind: preserve it verbatim for a
                // same-dialect Responses egress to replay, mirroring how
                // unknown CONTENT blocks survive as `ContentPart::Other`.
                // codex's native kinds (local_shell_call,
                // custom_tool_call(_output), tool_search_call,
                // agent_message, ...) would otherwise vanish on replay and
                // degrade multi-turn context. Never panic, never error --
                // the known items still parse. `other` is client-controlled,
                // so sanitize it before it reaches a structured log field
                // (log-injection guard, per routectl_core::log_safe). Logged
                // at debug: these kinds appear on every codex turn, so a
                // WARN would spam a normal session.
                tracing::debug!(
                    item_kind = %routectl_core::sanitize_for_log(other),
                    "openai-responses ingress: preserving unmodeled input item kind for round-trip replay"
                );
                passthrough.push(ResponsesPassthroughItem {
                    modeled_prefix,
                    item,
                });
            }
        }
        origins.items.resize(messages.len(), index);
    }
    ParsedInput {
        messages,
        passthrough,
        additional_tools,
        origins,
        item_members,
        item_edits,
        item_order,
        thinking_left_out,
    }
}

/// The edit the Responses egress makes to an `input` sent as plain text: it is
/// written as a list of one user message. An empty text is left out whole,
/// which stays visible.
fn text_input_edit() -> Option<DeclaredEdit> {
    DeclaredEdit::text_to_user_message(EditSite::ResponsesItemNormalize, "/input").ok()
}

/// The edits the Responses egress makes to the client's item at `index` when
/// it rebuilds the item from canonical. An implicit `{role, content}` message
/// is written with its `type`; a string message content is rebuilt as a
/// content array; empty reasoning content is left out; a reasoning item
/// restored to Claude thinking is foreign to the Responses egress, which
/// drops it whole; an image by file id loses its null members. Nothing is
/// declared for an empty message content: the egress drops the whole item,
/// which stays visible.
fn item_normalize_edits(index: usize, item: &Value) -> Vec<DeclaredEdit> {
    let kind = item.get("type").and_then(Value::as_str);
    let implicit = kind.is_none() && item.get("role").is_some();
    let content = item.get("content");
    let mut edits = Vec::new();
    let mut declare = |site: EditSite, member: &str, kind: EditKind| {
        if let Ok(edit) = DeclaredEdit::new(site, format!("/input/{index}/{member}"), kind) {
            edits.push(edit);
        }
    };
    for member in null_members_of_images_by_file_id(item) {
        declare(EditSite::EmptyValueOmit, &member, EditKind::Remove);
    }
    if implicit || kind == Some("message") {
        if content.is_some_and(|c| c.as_str().is_some_and(|s| !s.is_empty())) {
            declare(
                EditSite::ResponsesItemNormalize,
                "content",
                EditKind::Rewrite,
            );
        }
        if implicit && !content.is_none_or(is_empty_content) {
            declare(EditSite::ResponsesItemNormalize, "type", EditKind::Add);
        }
    } else if kind == Some("reasoning") && super::claude_reasoning::restore(item, None).is_some() {
        if let Ok(edit) = DeclaredEdit::new(
            EditSite::HistoryReasoningStrip,
            format!("/input/{index}"),
            EditKind::Remove,
        ) {
            edits.push(edit);
        }
    } else if kind == Some("reasoning") && content.is_some_and(is_empty_content) {
        declare(EditSite::EmptyValueOmit, "content", EditKind::Remove);
    }
    edits
}

/// The item-relative path of each null `image_url` or `detail` on an image
/// `item` names by file id. The rebuilt block leaves a null member out.
fn null_members_of_images_by_file_id(item: &Value) -> Vec<String> {
    let field = match item.get("type").and_then(Value::as_str) {
        Some("function_call_output") => "output",
        Some("message") | None => "content",
        Some(_) => return Vec::new(),
    };
    let blocks = item.get(field).and_then(Value::as_array);
    blocks
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, block)| {
            block.get("type").and_then(Value::as_str) == Some("input_image")
                && block.get("file_id").is_some_and(Value::is_string)
                && !block.get("image_url").is_some_and(Value::is_string)
        })
        .flat_map(|(index, block)| {
            ["image_url", "detail"]
                .into_iter()
                .filter(|member| block.get(*member).is_some_and(Value::is_null))
                .map(move |member| format!("{field}/{index}/{member}"))
        })
        .collect()
}

/// `[]`, `null` or `""`.
const fn is_empty_content(content: &Value) -> bool {
    match content {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

/// The item normalization edits of every item still in `input[]` after the
/// system-message lift: a lifted item leaves the array whole, so nothing
/// inside it reaches the wire.
fn kept_item_edits(
    item_edits: Vec<(usize, DeclaredEdit)>,
    lifted: &crate::ingress::LiftedSystem,
    origins: &InputOrigins,
) -> Vec<DeclaredEdit> {
    let lifted_items: Vec<usize> = lifted
        .indices
        .iter()
        .filter_map(|&message| origins.items.get(message).copied())
        .collect();
    item_edits
        .into_iter()
        .filter(|(index, _)| !lifted_items.contains(index))
        .map(|(_, edit)| edit)
        .collect()
}

/// Build a `message` input item into a canonical `Message`. Maps
/// `input_text` / `output_text` parts to text; preserves images and any
/// other part shape so nothing is silently dropped. Every item member the
/// message does not model (codex sends an `id` on each) rides its carrier.
fn push_message_item(messages: &mut Vec<Message>, item: &Value) {
    let role = parse_role(item.get("role").and_then(Value::as_str));
    let content = parse_message_content(item.get("content"));
    if matches!(role, Role::Assistant)
        && let Some(last) = messages.last_mut()
        && holds_only_claude_thinking(last)
    {
        last.content = content;
        last.extras = members_outside(item, MESSAGE_ITEM_MEMBERS);
        return;
    }
    messages.push(Message {
        role,
        content,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: members_outside(item, MESSAGE_ITEM_MEMBERS),
    });
}

/// Whether `msg` is the assistant turn a restored Claude thinking item
/// opened and nothing else has joined. The assistant text that follows
/// joins it, as on the reply it came from: an Anthropic-format lane takes
/// the thinking block and its text as one turn.
fn holds_only_claude_thinking(msg: &Message) -> bool {
    matches!(msg.role, Role::Assistant)
        && matches!(msg.content, MessageContent::Null)
        && msg.tool_calls.is_none()
        && msg.extras.is_empty()
        && !msg.reasoning_details.is_empty()
        && msg
            .reasoning_details
            .iter()
            .all(super::claude_reasoning::is_claude)
}

/// Every member of `node` whose name none of the `modeled` lists holds,
/// cloned. Empty for a non-object node.
fn members_outside(node: &Value, modeled: &[&[&str]]) -> Map<String, Value> {
    node.as_object()
        .map(|members| {
            members
                .iter()
                .filter(|(key, _)| !modeled.iter().any(|names| names.contains(&key.as_str())))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_role(role: Option<&str>) -> Role {
    match role {
        Some("assistant") => Role::Assistant,
        Some("system" | "developer") => Role::System,
        Some("user") | None => Role::User,
        // Each egress decides how to carry a tag it does not know; collapsing
        // it onto user here would erase the choice for the egresses that can
        // forward it verbatim.
        Some(other) => Role::Other(other.to_owned()),
    }
}

/// Parse a Responses `message.content` value into canonical
/// `MessageContent`. `content` is either a bare string or an array of
/// typed content blocks (`input_text` / `output_text` / `input_image` /
/// ...). Text blocks collapse; non-text and unknown blocks are preserved
/// as canonical parts (`Other` for unknown) so nothing is dropped.
fn parse_message_content(content: Option<&Value>) -> MessageContent {
    match content {
        None | Some(Value::Null) => MessageContent::Null,
        Some(Value::String(s)) => MessageContent::Text(s.clone()),
        Some(Value::Array(blocks)) => parse_content_blocks(blocks),
        // A non-string scalar content is unexpected; stringify so the
        // text survives rather than dropping it.
        Some(other) => MessageContent::Text(other.to_string()),
    }
}

fn parse_content_blocks(blocks: &[Value]) -> MessageContent {
    let mut parts: Vec<ContentPart> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if let Some(part) = parse_content_block(block) {
            parts.push(part);
        }
    }
    collapse_parts(parts)
}

/// Translate one Responses content block to a canonical `ContentPart`.
/// `input_text` / `output_text` -> canonical text; `input_image` ->
/// canonical OpenAI-shape `ImageUrl`; everything else is sworn to the
/// forward-compat `Other` so an unknown block type survives the ingress.
/// A modeled block's other members ride the part's carrier, except a
/// `prompt_cache_breakpoint`, which the breakpoint record owns.
fn parse_content_block(block: &Value) -> Option<ContentPart> {
    let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "input_text" | "output_text" => {
            let text = block.get("text").and_then(Value::as_str).unwrap_or("");
            Some(ContentPart::Known(KnownContentPart::Text {
                text: text.to_string(),
                citations: None,
                cache_control: None,
                extras: members_outside(block, TEXT_BLOCK_MEMBERS),
            }))
        }
        "input_image" => {
            // Responses names the image by a flat `image_url` (a data: URI
            // or https URL) or by an uploaded file's `file_id`, plus optional
            // `detail`. Canonical's OpenAI-shape ImageUrl carries them in a
            // nested `image_url` object, as `url` or `file_id`. A block with
            // neither names no image; it drops with a WARN.
            let string_member = |key: &str| block.get(key).and_then(Value::as_str);
            let (key, reference, members) = if let Some(url) = string_member("image_url") {
                ("url", url, IMAGE_BLOCK_MEMBERS)
            } else if let Some(file_id) = string_member("file_id") {
                ("file_id", file_id, FILE_IMAGE_BLOCK_MEMBERS)
            } else {
                tracing::warn!(
                    "openai-responses ingress: input_image block has neither image_url nor file_id; dropping"
                );
                return None;
            };
            let mut image_url = Map::new();
            image_url.insert(key.into(), Value::String(reference.to_string()));
            if let Some(detail) = block.get("detail").and_then(Value::as_str) {
                image_url.insert("detail".into(), Value::String(detail.to_string()));
            }
            Some(ContentPart::Known(KnownContentPart::ImageUrl {
                image_url: Value::Object(image_url),
                cache_control: None,
                extras: members_outside(block, members),
            }))
        }
        // Unknown / future block type: preserve verbatim as Other so the
        // payload is not silently dropped at the ingress boundary.
        _ => Some(other_part_from_block(kind, block)),
    }
}

/// Build a forward-compat `ContentPart::Other` from an unknown content
/// block, preserving the `type` tag and every other field verbatim.
fn other_part_from_block(kind: &str, block: &Value) -> ContentPart {
    let mut extras = match block {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    extras.remove("type");
    ContentPart::Other {
        type_tag: if kind.is_empty() {
            "unknown".to_string()
        } else {
            kind.to_string()
        },
        cache_control: None,
        extras,
    }
}

/// Collapse a parts vector: empty -> Null, a single text part with no
/// carried members -> Text, anything else -> Parts. Matches the canonical
/// convention that a pure-text turn carries a flat `content` string; a flat
/// string has nowhere to keep a part's members.
fn collapse_parts(parts: Vec<ContentPart>) -> MessageContent {
    if parts.is_empty() {
        return MessageContent::Null;
    }
    if parts.len() == 1
        && let ContentPart::Known(KnownContentPart::Text { text, extras, .. }) = &parts[0]
        && extras.is_empty()
    {
        return MessageContent::Text(text.clone());
    }
    MessageContent::Parts(parts)
}

fn user_text_message(text: String) -> Message {
    Message {
        role: Role::User,
        content: MessageContent::Text(text),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: Map::new(),
    }
}

// ---------------------------------------------------------------------------
// function_call -> assistant tool_calls[]
// ---------------------------------------------------------------------------

/// Attach a Responses `function_call` item to the conversation as an
/// OpenAI-shape `tool_calls` entry. It attaches to the trailing assistant
/// message when one exists; otherwise a fresh assistant turn is opened so
/// the call has a home. This mirrors the egress, which emits a
/// `function_call` input item per assistant tool call.
fn attach_function_call(messages: &mut Vec<Message>, item: &Value) {
    let call_id = item
        .get("call_id")
        .or_else(|| item.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // The Responses wire carries arguments as a JSON STRING; OpenAI-shape
    // tool_calls also use a string `arguments`, so forward it verbatim.
    let arguments = item
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let tool_call = serde_json::json!({
        "id": call_id,
        "type": "function",
        "function": { "name": name, "arguments": arguments }
    });

    if let Some(last) = messages.last_mut()
        && matches!(last.role, Role::Assistant)
    {
        last.tool_calls.get_or_insert_with(Vec::new).push(tool_call);
        return;
    }
    messages.push(Message {
        role: Role::Assistant,
        content: MessageContent::Null,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![tool_call]),
        refusal: None,
        extras: Map::new(),
    });
}

// ---------------------------------------------------------------------------
// function_call_output -> Role::Tool message
// ---------------------------------------------------------------------------

/// Build a canonical `Role::Tool` message from a Responses
/// `function_call_output` item. The `output` field is either a flat
/// string or an array of typed content items; both collapse to canonical
/// text content (the canonical tool message carries `tool_call_id` +
/// content, matching the openai chat shape). Every other item member rides
/// the message's carrier.
fn function_call_output_message(item: &Value) -> Message {
    let call_id = item
        .get("call_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let content = match item.get("output") {
        Some(Value::String(s)) => MessageContent::Text(s.clone()),
        Some(Value::Array(blocks)) => parse_content_blocks(blocks),
        Some(Value::Null) | None => MessageContent::Null,
        Some(other) => MessageContent::Text(other.to_string()),
    };
    Message {
        role: Role::Tool,
        content,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: if call_id.is_empty() {
            None
        } else {
            Some(call_id)
        },
        tool_calls: None,
        refusal: None,
        extras: members_outside(item, FUNCTION_CALL_OUTPUT_MEMBERS),
    }
}

// ---------------------------------------------------------------------------
// reasoning item -> assistant reasoning_details[]
// ---------------------------------------------------------------------------

/// Attach a Responses `reasoning` input item to the conversation as
/// canonical `reasoning_details`, tagged with `openai-responses-v1` so
/// the egress's reasoning-replay path recognizes it on the next turn.
/// The item carries `summary` (array of `summary_text`), `content`
/// (array of `reasoning_text` / `reasoning_encrypted`), and a top-level
/// `encrypted_content` signature. Each surface becomes one
/// `ReasoningDetail`. An item this ingress rendered from Claude thinking
/// is restored to that one thinking detail instead (see
/// `claude_reasoning`). Attaches to a trailing assistant turn or opens a
/// fresh one.
fn attach_reasoning(messages: &mut Vec<Message>, item: &Value) {
    let id = item.get("id").and_then(Value::as_str).map(str::to_string);
    let details = super::claude_reasoning::restore(item, id.clone())
        .map_or_else(|| responses_reasoning_details(item, id), |d| vec![d]);
    if details.is_empty() {
        return;
    }

    if let Some(last) = messages.last_mut()
        && matches!(last.role, Role::Assistant)
    {
        last.reasoning_details.extend(details);
        return;
    }
    messages.push(Message {
        role: Role::Assistant,
        content: MessageContent::Null,
        reasoning: None,
        reasoning_details: details,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: Map::new(),
    });
}

/// The `openai-responses-v1` details of a Responses `reasoning` item.
fn responses_reasoning_details(item: &Value, id: Option<String>) -> Vec<ReasoningDetail> {
    let mut details: Vec<ReasoningDetail> = Vec::new();

    if let Some(summary) = item.get("summary").and_then(Value::as_array) {
        for entry in summary {
            if let Some(text) = entry.get("text").and_then(Value::as_str) {
                details.push(reasoning_detail(
                    ReasoningDetailKind::Summary,
                    id.clone(),
                    serde_json::json!({ "text": text }),
                ));
            }
        }
    }

    if let Some(content) = item.get("content").and_then(Value::as_array) {
        for entry in content {
            push_reasoning_content_detail(&mut details, id.clone(), entry);
        }
    }

    // The replay signature rides on its own Encrypted detail (mirrors the
    // egress response walk), so a multi-turn round-trip can re-inject it.
    if let Some(sig) = item
        .get("encrypted_content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        details.push(reasoning_detail(
            ReasoningDetailKind::Encrypted,
            id,
            serde_json::json!({ "encrypted_content": sig }),
        ));
    }
    details
}

/// Map one inner `content` entry of a reasoning item to a
/// `ReasoningDetail`. `reasoning_text` (and the plain `text` alias) ->
/// Text; `reasoning_encrypted` -> Encrypted. Unknown entry kinds are
/// skipped.
fn push_reasoning_content_detail(
    details: &mut Vec<ReasoningDetail>,
    id: Option<String>,
    entry: &Value,
) {
    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
    match kind {
        "reasoning_text" | "text" => {
            if let Some(text) = entry.get("text").and_then(Value::as_str) {
                details.push(reasoning_detail(
                    ReasoningDetailKind::Text,
                    id,
                    serde_json::json!({ "text": text }),
                ));
            }
        }
        "reasoning_encrypted" => {
            if let Some(sig) = entry.get("encrypted_content").and_then(Value::as_str) {
                details.push(reasoning_detail(
                    ReasoningDetailKind::Encrypted,
                    id,
                    serde_json::json!({ "encrypted_content": sig }),
                ));
            }
        }
        _ => {}
    }
}

fn reasoning_detail(
    kind: ReasoningDetailKind,
    id: Option<String>,
    payload: Value,
) -> ReasoningDetail {
    ReasoningDetail {
        kind,
        id,
        format: Some(OPENAI_RESPONSES_V1.to_string()),
        index: None,
        payload,
    }
}

// ---------------------------------------------------------------------------
// tool_choice
// ---------------------------------------------------------------------------

/// Normalize a Responses named-forcing `tool_choice` into the canonical
/// nested form every egress mapper already consumes.
///
/// The Responses wire forces a named tool with the flat shape
/// `{"type":"function","name":"X"}`. Canonical -- and the shape both the
/// Anthropic and openai-compat egress mappers already translate
/// successfully -- is the nested OpenAI form
/// `{"type":"function","function":{"name":"X"}}`. Normalizing here means
/// every egress sees one shape (the Responses egress reads
/// `function.name` too, so its path is unaffected). Every other shape
/// (bare strings, already-nested objects, unrecognized objects) passes
/// through verbatim.
fn normalize_tool_choice(tc: Value) -> Value {
    let Value::Object(map) = &tc else {
        return tc;
    };
    if map.get("type").and_then(Value::as_str) != Some("function") || map.contains_key("function") {
        return tc;
    }
    match map.get("name").and_then(Value::as_str) {
        Some(name) => serde_json::json!({"type": "function", "function": {"name": name}}),
        None => tc,
    }
}

// ---------------------------------------------------------------------------
// reasoning object -> ReasoningConfig
// ---------------------------------------------------------------------------

/// The split of a Responses `reasoning` object: the canonical config
/// (effort only) and the Responses-dialect remainder destined for
/// `provider_extras["reasoning"]`.
type ReasoningSplit = (Option<ReasoningConfig>, Option<Map<String, Value>>);

/// Split a Responses `reasoning` object into (canonical config, remainder).
///
/// `effort` lifts into `ReasoningConfig.effort` -- the single knob canonical
/// models. Every other sub-key (`summary`, `context`, `mode`, any future
/// field) is a Responses-dialect control with no canonical home; it is
/// returned as a remainder map the caller stashes under
/// `provider_extras["reasoning"]` so the Responses egress can re-emit it.
/// Sub-key vocabulary is not policed here -- values and types ride verbatim
/// onto the Responses wire, so upstream owns their validity. Returns
/// `(None, None)` when the value is not an object.
fn build_reasoning(reasoning: Value) -> ReasoningSplit {
    let mut obj = match reasoning {
        Value::Object(m) => m,
        _ => return (None, None),
    };

    let effort = obj
        .remove("effort")
        .and_then(|v| v.as_str().map(str::to_string));
    let cfg = effort.map(|e| ReasoningConfig {
        effort: Some(e),
        ..Default::default()
    });

    // A null-valued sub-key means "unset" -- drop it so it neither rides
    // to the egress nor blocks the egress "auto" summary default.
    obj.retain(|_, v| !v.is_null());
    let remainder = if obj.is_empty() { None } else { Some(obj) };
    (cfg, remainder)
}

/// The Anthropic `thinking.display` that carries a summary the remainder
/// asks for (`summary`, or its older spelling `generate_summary`). Anthropic
/// has one summary setting, so `concise` and `detailed` map to the same
/// value as `auto`. Only the Anthropic-shaped egresses read this carrier; the
/// summary itself stays in the remainder for the Responses egress.
fn summary_display(remainder: &Map<String, Value>) -> Option<String> {
    ["summary", "generate_summary"]
        .iter()
        .filter_map(|key| remainder.get(*key).and_then(Value::as_str))
        .any(|value| matches!(value, "auto" | "concise" | "detailed"))
        .then(|| "summarized".to_string())
}

// ---------------------------------------------------------------------------
// text.format -> response_format
// ---------------------------------------------------------------------------

/// Extract `text.format` (the Responses structured-output surface) into
/// the canonical `response_format` slot, normalized to the nested
/// OpenAI Chat-Completions shape every egress mapper already consumes.
/// Returns None when no `format` is present.
///
/// The Responses wire spells a schema format FLAT
/// (`{"type":"json_schema","name":X,"schema":{...},"strict":B}`).
/// Canonical is the nested form
/// (`{"type":"json_schema","json_schema":{name,schema,strict}}`) --
/// what the openai and anthropic ingresses already produce and what
/// all five egresses read. Normalizing here means every egress sees
/// one shape; the openai-compat egress in particular has no reader at
/// all and serializes the slot verbatim, so a flat value reaches a
/// strict host as an unsupported `response_format` and is rejected.
/// Every other tag (unknown tags, non-objects, objects with no string
/// `type`) passes through verbatim, mirroring `normalize_tool_choice`.
fn extract_text_format(text: &Value) -> Option<Value> {
    let format = text.as_object()?.get("format").cloned()?;
    Some(nest_json_schema_format(format))
}

/// Move every non-`type` key of a flat `json_schema` format into a
/// `json_schema` member. Wholesale rather than a named `name`/`schema`/
/// `strict` triple, so a future sibling on the Responses wire survives
/// the trip. The inverse lives at the Responses egress, which carries
/// the whole member back out.
///
/// A schema-less `json_schema` gains an empty member rather than riding
/// through flat, so an egress reader meets one shape for the tag. The
/// rewrite is total on the tag EXCEPT a format already carrying a
/// `json_schema` object, which is already canonical and rides through.
fn nest_json_schema_format(format: Value) -> Value {
    let Value::Object(mut map) = format else {
        return format;
    };
    // An already-nested value is canonical: a Chat-shaped `text.format`
    // reaches this ingress too, and nesting it again buries the schema one
    // level deeper than every egress reader looks. Same guard as
    // `normalize_tool_choice`.
    if map.get("type").and_then(Value::as_str) != Some("json_schema")
        || map.get("json_schema").is_some_and(Value::is_object)
    {
        return Value::Object(map);
    }
    map.remove("type");
    let mut out = Map::new();
    out.insert("type".into(), Value::from("json_schema"));
    out.insert("json_schema".into(), Value::Object(map));
    Value::Object(out)
}

/// Strip `format` from a `text` object and return the remaining fields
/// for forward-compat storage in `provider_extras`. Returns `None` when
/// `text` is not an object or when no subfields remain after removing
/// `format` (e.g., a text object that only carried `format`).
fn text_without_format(text: Value) -> Option<Map<String, Value>> {
    let mut obj = match text {
        Value::Object(m) => m,
        _ => return None,
    };
    obj.remove("format");
    if obj.is_empty() { None } else { Some(obj) }
}

// ---------------------------------------------------------------------------
// forward-compat sweep
// ---------------------------------------------------------------------------

/// Move every key NOT handled above out of the request object into a
/// provider_extras map. `store` and `previous_response_id` are dropped
/// (not forwarded): previous_response_id already 400'd, and store is a
/// persistence intent routectl never honors. Mirrors the openai /
/// anthropic ingress forward-compat sweep so a new Responses field
/// reaches the egress without a code edit.
fn sweep_extras(obj: Map<String, Value>) -> Map<String, Value> {
    let mut extras = Map::new();
    for (k, v) in obj {
        if HANDLED_TOP_LEVEL_FIELDS.contains(&k.as_str()) {
            // store / previous_response_id are in the handled set and are
            // intentionally not forwarded.
            continue;
        }
        extras.insert(k, v);
    }
    extras
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Saturating cast of a JSON `max_output_tokens` (u64) to the canonical
/// `max_tokens` (u32). Values above u32::MAX saturate with a WARN rather
/// than wrapping silently (mirrors the anthropic ingress budget clamp).
fn clamp_u32(n: u64) -> u32 {
    if n > u64::from(u32::MAX) {
        tracing::warn!(
            requested = n,
            capped = u32::MAX,
            "openai-responses ingress: max_output_tokens exceeds u32::MAX; saturating"
        );
        u32::MAX
    } else {
        n as u32
    }
}

const fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}
