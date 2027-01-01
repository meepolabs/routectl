//! Zero-detection harness: every committed driver fixture, plus the
//! representative request shapes of each FIDELITY lane and of Bedrock
//! Converse, through the real ingress and a real egress against a mock
//! upstream, with every request checked on each leg its lane compares. Any
//! finding is either an intended routectl edit, which must be declared at
//! the site that makes it, or a known loss listed in [`KNOWN_UNDECLARED`] by
//! lane, leg, path and case with its reason.
//!
//! The Responses lane through Bedrock Mantle is walked with a real Mantle
//! egress aimed at the mock.
//!
//! Bedrock Converse is a TRANSLATION lane: its request leg is checked for
//! client extras the Converse body does not carry, and its response leg is
//! not compared at all, since the upstream answers in a dialect no ingress
//! speaks. Its cases count the request leg only.
//!
//! The harness prints what it walked per lane and leg, and fails when it
//! walks nothing: a green run over an empty corpus proves nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use routectl_core::Provider;
use routectl_core::wire_check::Leg;
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_router::wire_check_state::{CheckOutcome, WireCheckParams, WireCheckSnapshot};
use routectl_router::{
    AliasValue, CURRENT_CONFIG_VERSION, Config, ModelEntry, ProviderEntry, ResolvedModel,
    RetryPolicy, Router, parse_config,
};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

pub(super) const ALIAS: &str = "zero-detection";
const NICKNAME: &str = "m";
pub(super) const PROVIDER: &str = "p";
pub(super) const UPSTREAM: &str = "upstream";

/// A finding the harness tolerates in one case, keyed by lane, leg and the
/// path the check names, with why it is not declared.
struct KnownUndeclared {
    lane: &'static str,
    leg: Leg,
    path: &'static str,
    case: &'static str,
    reason: &'static str,
}

impl KnownUndeclared {
    fn matches(&self, seen: &Seen) -> bool {
        self.lane == seen.lane
            && self.leg == seen.leg
            && self.path == seen.path
            && self.case == seen.case
    }
}

const CHAT: &str = "chat->openai-compat";
const RESPONSES: &str = "responses->openai-responses";
const BEDROCK_INVOKE: &str = "anthropic->bedrock-invoke";
const BEDROCK_CONVERSE: &str = "anthropic->bedrock-converse";
const RESPONSES_MANTLE: &str = "responses->openai-responses-mantle";
const CHAT_MANTLE: &str = "chat->openai-compat-mantle";
const ANTHROPIC_MANTLE: &str = "anthropic->anthropic-api-mantle";
const ANTHROPIC_TO_RESPONSES: &str = "anthropic->openai-responses";
const CHAT_TO_RESPONSES: &str = "chat->openai-responses";

/// Findings the check correctly reports that no declaration explains.
const KNOWN_UNDECLARED: &[KnownUndeclared] = &[KnownUndeclared {
    lane: RESPONSES,
    leg: Leg::Request,
    path: "/input",
    case: "responses/empty-text-input",
    reason: "the Responses egress leaves out a message without content, so an empty text \
             input goes out as an empty list and nothing of it is left to explain",
}];

/// The client dialect a case speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ingress {
    Anthropic,
    Chat,
    Responses,
}

impl Ingress {
    const fn lane(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic->anthropic-api",
            Self::Chat => "chat->openai-compat",
            Self::Responses => "responses->openai-responses",
        }
    }
}

/// The Bedrock API a case's provider speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BedrockShape {
    Invoke,
    Converse,
}

/// What carries a case's request upstream: a provider entry the router
/// builds aimed at the mock, or a real Bedrock provider whose transport is
/// aimed at the mock (a Bedrock entry derives its host from its region).
#[derive(Clone, Copy)]
pub(super) enum Egress {
    Entry(fn(&str) -> ProviderEntry),
    Bedrock {
        shape: BedrockShape,
        model_id: &'static str,
    },
    /// A real openai-responses provider on the Bedrock Mantle surface.
    ResponsesMantle,
    /// A real openai-compat provider on the Bedrock Mantle surface.
    ChatMantle,
    /// A real anthropic-api provider on the Bedrock Mantle surface.
    AnthropicMantle,
    /// A real openai-responses provider on the ChatGPT-OAuth surface.
    ResponsesChatgptOauth,
    /// A provider entry speaking another dialect than the client, recorded
    /// on `lane`: a TRANSLATION lane, so only its request leg is compared.
    Translation {
        provider: fn(&str) -> ProviderEntry,
        lane: &'static str,
    },
}

/// One request through the harness: what the client sends, how the
/// upstream answers, and the provider config the lane uses.
pub(super) struct Case {
    name: String,
    pub(super) ingress: Ingress,
    pub(super) headers: HeaderMap,
    pub(super) body: Value,
    pub(super) upstream: ResponseTemplate,
    pub(super) egress: Egress,
    pub(super) model: fn() -> ModelEntry,
    /// A member the router's tap removes from the deposited egress body, so
    /// the check sees a body that lost it; `None` for real traffic.
    tap_drop: Option<&'static str>,
}

impl Case {
    /// The lane the check records this case's findings on.
    const fn lane(&self) -> &'static str {
        match self.egress {
            Egress::Entry(_) | Egress::ResponsesChatgptOauth => self.ingress.lane(),
            Egress::ResponsesMantle => RESPONSES_MANTLE,
            Egress::ChatMantle => CHAT_MANTLE,
            Egress::AnthropicMantle => ANTHROPIC_MANTLE,
            Egress::Translation { lane, .. } => lane,
            Egress::Bedrock {
                shape: BedrockShape::Invoke,
                ..
            } => BEDROCK_INVOKE,
            Egress::Bedrock {
                shape: BedrockShape::Converse,
                ..
            } => BEDROCK_CONVERSE,
        }
    }

    /// The legs the check compares on this case's lane.
    const fn legs(&self) -> &'static [Leg] {
        match self.egress {
            Egress::Bedrock {
                shape: BedrockShape::Converse,
                ..
            }
            | Egress::Translation { .. } => &[Leg::Request],
            Egress::Entry(_)
            | Egress::ResponsesMantle
            | Egress::ChatMantle
            | Egress::AnthropicMantle
            | Egress::ResponsesChatgptOauth
            | Egress::Bedrock {
                shape: BedrockShape::Invoke,
                ..
            } => &[Leg::Request, Leg::Response],
        }
    }
}

pub(super) fn json_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    headers
}

pub(super) fn anthropic_provider(base: &str) -> ProviderEntry {
    ProviderEntry::anthropic_api(crate::test_secret::file_ref("k")).with_base_url(base)
}

pub(super) fn chat_provider(base: &str) -> ProviderEntry {
    ProviderEntry::openai_compat(base, crate::test_secret::file_ref("k"))
}

pub(super) fn responses_provider(base: &str) -> ProviderEntry {
    ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
        .with_openai_responses_auth_kind(routectl_providers::openai_responses::AuthKind::ApiKey)
        .with_openai_responses_base_url(base)
}

fn plain_model() -> ModelEntry {
    ModelEntry::new(PROVIDER, UPSTREAM)
}

// ---------------------------------------------------------------------------
// Upstream answers
// ---------------------------------------------------------------------------

pub(super) fn sse(frames: &[(Option<&str>, Value)], done: bool) -> String {
    let mut wire = String::new();
    for (event, data) in frames {
        if let Some(event) = event {
            wire.push_str(&format!("event: {event}\n"));
        }
        wire.push_str(&format!("data: {data}\n\n"));
    }
    if done {
        wire.push_str("data: [DONE]\n\n");
    }
    wire
}

pub(super) fn sse_response(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

pub(super) fn anthropic_complete() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1}
    }))
}

fn anthropic_stream() -> ResponseTemplate {
    sse_response(sse(
        &[
            (
                Some("message_start"),
                json!({"type": "message_start", "message": {
                    "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                    "content": [], "stop_reason": null, "stop_sequence": null,
                    "usage": {"input_tokens": 3, "output_tokens": 0}}}),
            ),
            (
                Some("content_block_start"),
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
            ),
            (
                Some("content_block_delta"),
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": "ok"}}),
            ),
            (
                Some("content_block_stop"),
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                Some("message_delta"),
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                       "usage": {"input_tokens": 3, "output_tokens": 1}}),
            ),
            (Some("message_stop"), json!({"type": "message_stop"})),
        ],
        false,
    ))
}

/// A complete Anthropic answer whose tool_use block carries members the
/// wire types do not model, as Claude Code's upstream sends them.
fn anthropic_complete_with_part_members() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "looking"},
                    {"type": "tool_use", "id": "toolu_1", "name": "lookup",
                     "input": {"q": "rust"}, "caller": {"type": "direct"},
                     "estimated_tokens": 12}],
        "stop_reason": "tool_use", "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1}
    }))
}

/// A complete Anthropic answer made only of text blocks, the first carrying
/// a member the wire types do not model.
fn anthropic_complete_text_with_block_member() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "o", "zz_block_future": {"k": "caf\u{e9}"}},
                    {"type": "text", "text": "k"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1}
    }))
}

/// A complete Anthropic answer of thinking, then plain, empty and cited text
/// blocks, whose usage counts a server tool.
fn anthropic_complete_cited() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "thinking", "thinking": "h", "signature": "sig"},
                    {"type": "text", "text": "a"}, {"type": "text", "text": ""},
                    {"type": "text", "text": "b"},
                    {"type": "text", "text": "c", "citations": [
                        {"type": "web_search_result_location", "cited_text": "caf\u{e9}",
                         "url": "https://example.com/a", "title": "t",
                         "encrypted_index": "aW5kZXg="}]},
                    {"type": "text", "text": "d", "citations": null}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1,
                  "server_tool_use": {"web_search_requests": 2}}
    }))
}

/// A complete Anthropic answer whose top level and usage each carry a member
/// no canonical field models.
fn anthropic_complete_with_top_level_and_usage_members() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "sentinel_top": {"k": "caf\u{e9}"},
        "usage": {"input_tokens": 3, "output_tokens": 1, "sentinel_usage": {"usd": 0.5}}
    }))
}

fn anthropic_complete_without_stop_sequence() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "output_tokens": 1}
    }))
}

pub(super) fn chat_complete() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    }))
}

fn chat_complete_with_tool_call() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "tool_calls",
                     "message": {"role": "assistant", "content": null,
                                 "tool_calls": [{"id": "call_1", "type": "function",
                                     "function": {"name": "search",
                                                  "arguments": "{\"q\":\"rust\"}"}}]}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    }))
}

fn chat_stream() -> ResponseTemplate {
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk",
               "created": 1_700_000_000_i64, "model": UPSTREAM,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    sse_response(sse(
        &[
            (
                None,
                chunk(json!({"role": "assistant", "content": "ok"}), Value::Null),
            ),
            (None, chunk(json!({}), json!("stop"))),
        ],
        true,
    ))
}

fn chat_stream_with_usage(fingerprint: Option<&str>) -> ResponseTemplate {
    let mut first = json!({"id": "c1", "object": "chat.completion.chunk",
        "created": 1_700_000_000_i64, "model": UPSTREAM,
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"},
                     "finish_reason": null}]});
    if let Some(fp) = fingerprint {
        first["system_fingerprint"] = json!(fp);
    }
    sse_response(sse(
        &[
            (None, first),
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM,
                       "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
            ),
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM, "choices": [],
                       "usage": {"prompt_tokens": 8, "completion_tokens": 1, "total_tokens": 9,
                                 "prompt_tokens_details": {"cached_tokens": 4}}}),
            ),
        ],
        true,
    ))
}

/// A Chat answer whose choice message and its typed part carry members no
/// canonical field models.
fn chat_complete_with_message_members() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant",
                                 "sentinel_message": {"k": "caf\u{e9}"},
                                 "content": [{"type": "text", "text": "ok",
                                              "sentinel_part": 1}]}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    }))
}

/// A Chat stream whose terminal usage object carries a member no usage
/// field models.
fn chat_stream_with_usage_members() -> ResponseTemplate {
    sse_response(sse(
        &[
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM,
                       "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"},
                                    "finish_reason": "stop"}]}),
            ),
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM, "choices": [],
                       "usage": {"prompt_tokens": 8, "completion_tokens": 1, "total_tokens": 9,
                                 "sentinel_usage": {"usd": 0.5}}}),
            ),
        ],
        true,
    ))
}

/// A complete Chat answer whose top level and usage each carry a member no
/// canonical field models.
fn chat_complete_with_top_level_and_usage_members() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "sentinel_top": {"k": "caf\u{e9}"},
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4,
                  "sentinel_usage": {"usd": 0.5}}
    }))
}

/// The chunk members a Chat host stamps beside the modeled ones, as
/// (name, value); each value is unique in a client body.
const CHAT_CHUNK_MEMBERS: [(&str, &str); 3] = [
    ("provider", "zd-provider"),
    ("service_tier", "zd-tier"),
    ("obfuscation", "zd-obfuscation"),
];

/// The choice member a Chat host stamps beside the modeled ones.
const NATIVE_FINISH_REASON: (&str, &str) = ("native_finish_reason", "zd-native-finish");

/// `node` with every Chat chunk member set.
fn with_chat_chunk_members(mut node: Value) -> Value {
    for (name, value) in CHAT_CHUNK_MEMBERS {
        node[name] = json!(value);
    }
    node
}

/// A Chat stream whose every chunk carries the host's chunk members and
/// whose finishing choice carries `native_finish_reason`.
fn chat_stream_with_chunk_members() -> ResponseTemplate {
    let chunk = |choice: Value| {
        with_chat_chunk_members(json!({"id": "c1", "object": "chat.completion.chunk",
            "created": 1_700_000_000_i64, "model": UPSTREAM, "choices": [choice]}))
    };
    sse_response(sse(
        &[
            (
                None,
                chunk(
                    json!({"index": 0, "delta": {"role": "assistant", "content": "ok"},
                             "finish_reason": null}),
                ),
            ),
            (
                None,
                chunk(json!({"index": 0, "delta": {}, "finish_reason": "stop",
                             NATIVE_FINISH_REASON.0: NATIVE_FINISH_REASON.1})),
            ),
        ],
        true,
    ))
}

/// A complete Chat answer carrying the host's chunk members at the top
/// level and `native_finish_reason` on its choice.
fn chat_complete_with_choice_members() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(with_chat_chunk_members(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     NATIVE_FINISH_REASON.0: NATIVE_FINISH_REASON.1,
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    })))
}

fn chat_complete_with_reasoning_content() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "42",
                                 "reasoning_content": "six times seven"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    }))
}

fn chat_complete_with_cached_tokens() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 8, "completion_tokens": 1, "total_tokens": 9,
                  "prompt_tokens_details": {"cached_tokens": 4}}
    }))
}

fn chat_stream_with_reasoning_content() -> ResponseTemplate {
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk",
               "created": 1_700_000_000_i64, "model": UPSTREAM,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    sse_response(sse(
        &[
            (
                None,
                chunk(
                    json!({"role": "assistant", "reasoning_content": "six times seven"}),
                    Value::Null,
                ),
            ),
            (None, chunk(json!({"content": "42"}), Value::Null)),
            (None, chunk(json!({}), json!("stop"))),
        ],
        true,
    ))
}

/// A Chat `usage` object carrying every vendor detail member: DeepSeek's
/// cache hit and miss counts, nonzero audio and video prompt tokens beside
/// the cache counts, and a completion details bag.
fn vendor_detail_usage() -> Value {
    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
           "prompt_cache_hit_tokens": 60, "prompt_cache_miss_tokens": 40,
           "prompt_tokens_details": {"cached_tokens": 60, "cache_write_tokens": 12,
                                     "audio_tokens": 3, "video_tokens": 5},
           "completion_tokens_details": {"reasoning_tokens": 7, "audio_tokens": 0,
                                         "accepted_prediction_tokens": 2}})
}

/// The `usage` members a Chat client must get as [`vendor_detail_usage`]
/// sent them.
const VENDOR_DETAIL_MEMBERS: [&str; 4] = [
    "prompt_cache_hit_tokens",
    "prompt_cache_miss_tokens",
    "prompt_tokens_details",
    "completion_tokens_details",
];

fn chat_complete_with_vendor_detail_usage() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": vendor_detail_usage()
    }))
}

fn chat_stream_with_vendor_detail_usage() -> ResponseTemplate {
    sse_response(sse(
        &[
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM,
                       "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"},
                                    "finish_reason": "stop"}]}),
            ),
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM, "choices": [],
                       "usage": vendor_detail_usage()}),
            ),
        ],
        true,
    ))
}

/// A Chat `usage` object whose details objects hold only zeros.
fn zero_detail_usage() -> Value {
    json!({"prompt_tokens": 8, "completion_tokens": 1, "total_tokens": 9,
           "prompt_tokens_details": {"cached_tokens": 0, "audio_tokens": 0},
           "completion_tokens_details": {"reasoning_tokens": 0, "audio_tokens": 0}})
}

fn chat_complete_with_zero_detail_usage() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
        "model": UPSTREAM, "system_fingerprint": null,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": zero_detail_usage()
    }))
}

fn chat_stream_with_zero_detail_usage() -> ResponseTemplate {
    sse_response(sse(
        &[
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM,
                       "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"},
                                    "finish_reason": "stop"}]}),
            ),
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk",
                       "created": 1_700_000_000_i64, "model": UPSTREAM, "choices": [],
                       "usage": zero_detail_usage()}),
            ),
        ],
        true,
    ))
}

/// An Anthropic answer whose usage reports thinking and cache-write counts.
fn anthropic_usage_with_thinking_and_cache_write() -> Value {
    json!({"input_tokens": 3, "output_tokens": 20,
           "cache_creation_input_tokens": 12, "cache_read_input_tokens": 5,
           "output_tokens_details": {"thinking_tokens": 7}})
}

fn anthropic_complete_with_thinking_and_cache_write() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": anthropic_usage_with_thinking_and_cache_write()
    }))
}

fn anthropic_stream_with_thinking_and_cache_write() -> ResponseTemplate {
    let usage = anthropic_usage_with_thinking_and_cache_write();
    let mut opening = usage.clone();
    opening["output_tokens"] = json!(0);
    sse_response(sse(
        &[
            (
                Some("message_start"),
                json!({"type": "message_start", "message": {
                    "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                    "content": [], "stop_reason": null, "stop_sequence": null,
                    "usage": opening}}),
            ),
            (
                Some("content_block_start"),
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
            ),
            (
                Some("content_block_delta"),
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": "ok"}}),
            ),
            (
                Some("content_block_stop"),
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                Some("message_delta"),
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                       "usage": usage}),
            ),
            (Some("message_stop"), json!({"type": "message_stop"})),
        ],
        false,
    ))
}

pub(super) fn deepseek_model() -> ModelEntry {
    ModelEntry::new(PROVIDER, UPSTREAM)
        .with_reasoning_dialect(routectl_router::ReasoningDialect::Deepseek)
}

fn anthropic_stream_with_usage_detail() -> ResponseTemplate {
    sse_response(sse(
        &[
            (
                Some("message_start"),
                json!({"type": "message_start", "message": {
                    "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                    "content": [], "stop_reason": null, "stop_sequence": null,
                    "usage": {"input_tokens": 3, "output_tokens": 0,
                              "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0,
                              "cache_creation": {"ephemeral_5m_input_tokens": 0,
                                                 "ephemeral_1h_input_tokens": 0}}}}),
            ),
            (
                Some("content_block_start"),
                json!({"type": "content_block_start", "index": 0,
                       "content_block": {"type": "text", "text": ""}}),
            ),
            (
                Some("content_block_delta"),
                json!({"type": "content_block_delta", "index": 0,
                       "delta": {"type": "text_delta", "text": "ok"}}),
            ),
            (
                Some("content_block_stop"),
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                Some("message_delta"),
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                       "usage": {"output_tokens": 1,
                                 "output_tokens_details": {"thinking_tokens": 0},
                                 "server_tool_use": {"web_search_requests": 1}}}),
            ),
            (Some("message_stop"), json!({"type": "message_stop"})),
        ],
        false,
    ))
}

/// An Anthropic stream whose opening usage carries members no typed field
/// models, as the vendor sends them on `message_start`.
fn anthropic_frames_with_opening_usage_members() -> Vec<Value> {
    vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0,
                      "service_tier": "standard", "speed": "fast", "inference_geo": "us"}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
}

/// The opening usage members [`anthropic_frames_with_opening_usage_members`]
/// plants, with their values.
const OPENING_USAGE_MEMBERS: [(&str, &str); 3] = [
    ("service_tier", "standard"),
    ("speed", "fast"),
    ("inference_geo", "us"),
];

fn anthropic_stream_with_opening_usage_members() -> ResponseTemplate {
    let frames = anthropic_frames_with_opening_usage_members();
    let named: Vec<(Option<&str>, Value)> = frames
        .iter()
        .map(|frame| (frame["type"].as_str(), frame.clone()))
        .collect();
    sse_response(sse(&named, false))
}

/// An Anthropic stream carrying members the wire types do not model on its
/// message events and a tool_use start, one unknown top-level event and one
/// unknown delta on a known block, as Claude Code's upstream sends them.
fn anthropic_stream_with_unmodeled_members() -> ResponseTemplate {
    sse_response(sse(&anthropic_unmodeled_frames(), false))
}

fn anthropic_unmodeled_frames() -> Vec<(Option<&'static str>, Value)> {
    vec![
        (
            Some("message_start"),
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 0},
                "container": {"id": "cntr_1", "expires_at": "2026-11-11T00:00:00Z"},
                "context_management": {"applied_edits": []}}}),
        ),
        (
            Some("content_block_start"),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "tool_use", "id": "toolu_1", "name": "lookup",
                                     "input": {}, "caller": {"type": "direct"}}}),
        ),
        (
            Some("content_block_delta"),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "input_json_delta", "partial_json": "{\"q\":\"rust\"}"}}),
        ),
        (
            Some("content_block_delta"),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "caller_delta", "caller": {"note": "caf\u{e9}"}}}),
        ),
        (
            Some("content_block_stop"),
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            Some("diagnostics"),
            json!({"type": "diagnostics", "diagnostics": {"cache": "miss"}}),
        ),
        (
            Some("message_delta"),
            json!({"type": "message_delta",
                   "delta": {"stop_reason": "tool_use", "stop_sequence": null,
                             "stop_details": {"type": "tool"},
                             "container": {"id": "cntr_1", "expires_at": "2026-11-11T00:00:00Z"}},
                   "context_management": {"applied_edits": [
                       {"type": "clear_tool_uses_20250919", "cleared_tool_uses": 1}]},
                   "server_note": {"n": 1},
                   "usage": {"input_tokens": 3, "output_tokens": 1,
                             "usage_note": {"tier": "standard"}}}),
        ),
        (Some("message_stop"), json!({"type": "message_stop"})),
    ]
}

/// An Anthropic stream whose thinking block streams in three
/// `thinking_delta` frames of `texts`, each carrying `estimated_tokens` 4, the
/// first also `display`, as the vendor sends them.
fn anthropic_frames_with_thinking_estimates(texts: [&str; 3]) -> Vec<Value> {
    let mut frames = vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "thinking", "thinking": ""}}),
    ];
    frames.extend(texts.iter().enumerate().map(|(n, text)| {
        let mut delta = json!({"type": "thinking_delta", "thinking": text, "estimated_tokens": 4});
        if n == 0 {
            delta["display"] = json!("omitted");
        }
        json!({"type": "content_block_delta", "index": 0, "delta": delta})
    }));
    frames.extend([
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "signature_delta", "signature": "sig"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 1,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]);
    frames
}

/// The summed `estimated_tokens` of [`anthropic_frames_with_thinking_estimates`].
const THINKING_ESTIMATE_SUM: u64 = 12;

/// [`anthropic_frames_with_thinking_estimates`] as an SSE upstream.
fn anthropic_stream_with_thinking_estimates(texts: [&str; 3]) -> ResponseTemplate {
    let frames = anthropic_frames_with_thinking_estimates(texts);
    let named: Vec<(Option<&str>, Value)> = frames
        .iter()
        .map(|frame| (frame["type"].as_str(), frame.clone()))
        .collect();
    sse_response(sse(&named, false))
}

/// The thinking text, with display omitted and shown.
const THINKING_OMITTED: [&str; 3] = ["", "", ""];
const THINKING_SHOWN: [&str; 3] = ["plan ", "the ", "work"];

/// The `event:` names of an SSE body, in order.
fn event_names(body: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(body)
        .lines()
        .filter_map(|line| line.strip_prefix("event: "))
        .map(str::to_owned)
        .collect()
}

/// A real upstream always stamps `created_at`; the complete path mints one
/// for a zero, so a zero fixture would compare a minted value.
const RESPONSES_CREATED_AT: i64 = 1_700_000_000;

fn responses_document() -> Value {
    json!({
        "id": "resp_1", "object": "response", "created_at": RESPONSES_CREATED_AT,
        "status": "completed", "model": UPSTREAM,
        "output": [{"type": "message", "id": "m1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
    })
}

/// The Responses egress reads every answer as a stream.
pub(super) fn responses_stream() -> ResponseTemplate {
    responses_stream_of(responses_document())
}

/// A text answer streamed event by event, ending in `done`.
fn responses_stream_of(done: Value) -> ResponseTemplate {
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    sse_response(sse(
        &[
            (
                Some("response.created"),
                json!({"type": "response.created", "response": created}),
            ),
            (
                Some("response.output_item.added"),
                json!({"type": "response.output_item.added", "output_index": 0,
                       "item": {"type": "message", "id": "m1", "role": "assistant",
                                "status": "in_progress", "content": []}}),
            ),
            (
                Some("response.content_part.added"),
                json!({"type": "response.content_part.added", "output_index": 0,
                       "content_index": 0,
                       "part": {"type": "output_text", "text": "", "annotations": []}}),
            ),
            (
                Some("response.output_text.delta"),
                json!({"type": "response.output_text.delta", "output_index": 0,
                       "content_index": 0, "delta": "ok"}),
            ),
            (
                Some("response.completed"),
                json!({"type": "response.completed", "response": done}),
            ),
        ],
        false,
    ))
}

// ---------------------------------------------------------------------------
// The committed driver corpus
// ---------------------------------------------------------------------------

fn driver_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/driver")
}

/// Headers the fixture recorded, minus the ones that name the capture's
/// own transport or credential.
fn fixture_headers(dir: &Path) -> HeaderMap {
    let mut headers = json_headers();
    let raw = std::fs::read_to_string(dir.join("ingress_request.headers.json"))
        .expect("fixture headers readable");
    let pairs: Vec<(String, String)> = serde_json::from_str(&raw).expect("fixture headers json");
    for (name, value) in pairs {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "content-length" | "authorization" | "x-api-key" | "connection"
        ) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            headers.insert(name, value);
        }
    }
    headers
}

/// Every committed driver fixture as a case, its body re-aimed at the
/// harness alias. Each fixture's lane directory must be one this harness
/// knows how to serve.
fn driver_cases() -> Vec<Case> {
    let root = driver_root();
    let mut cases = Vec::new();
    let mut lanes: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("driver corpus root readable")
        .map(|e| e.expect("dir entry").path())
        .collect();
    lanes.sort();
    for lane in lanes {
        let lane_name = lane
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            lane_name, "anthropic-api",
            "a driver lane the harness does not serve yet: {lane_name}"
        );
        let mut fixtures: Vec<PathBuf> = std::fs::read_dir(&lane)
            .expect("lane dir readable")
            .map(|e| e.expect("dir entry").path())
            .filter(|p| p.join("ingress_request.json").is_file())
            .collect();
        fixtures.sort();
        for dir in fixtures {
            let raw = std::fs::read(dir.join("ingress_request.json")).expect("fixture body");
            let mut body: Value = serde_json::from_slice(&raw).expect("fixture body json");
            body["model"] = json!(ALIAS);
            let streamed = body.get("stream").and_then(Value::as_bool) == Some(true);
            cases.push(Case {
                name: format!(
                    "driver/{lane_name}/{}",
                    dir.file_name().and_then(|n| n.to_str()).unwrap_or_default()
                ),
                ingress: Ingress::Anthropic,
                headers: fixture_headers(&dir),
                body,
                upstream: if streamed {
                    anthropic_stream()
                } else {
                    anthropic_complete()
                },
                egress: Egress::Entry(anthropic_provider),
                model: plain_model,
                tap_drop: None,
            });
        }
    }
    cases
}

// ---------------------------------------------------------------------------
// Representative traffic for the other FIDELITY lanes
// ---------------------------------------------------------------------------

pub(super) fn case(
    name: &str,
    ingress: Ingress,
    body: Value,
    upstream: ResponseTemplate,
    provider: fn(&str) -> ProviderEntry,
) -> Case {
    Case {
        name: name.to_string(),
        ingress,
        headers: json_headers(),
        body,
        upstream,
        egress: Egress::Entry(provider),
        model: plain_model,
        tap_drop: None,
    }
}

fn chat_cases() -> Vec<Case> {
    let hi = json!([{"role": "user", "content": "hi"}]);
    vec![
        case(
            "chat/plain",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/effort-none",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi, "reasoning_effort": "none"}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/reasoning-disabled",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi, "reasoning": {"enabled": false}}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/search-option",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi,
                   "web_search_options": {"search_context_size": "low"}}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/stream",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream(),
            chat_provider,
        ),
        case(
            "chat/sampling",
            Ingress::Chat,
            json!({"model": ALIAS, "temperature": 0.3, "top_p": 0.9, "max_tokens": 32,
                   "stop": ["END"], "messages": hi}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/message-cache-marker",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "user", "content": "hi", "cache_control": {"type": "ephemeral"}}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/system-first",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/system-mid-conversation",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello"},
                {"role": "system", "content": "now be brief"},
                {"role": "user", "content": "again"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/two-system-messages",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"},
                {"role": "system", "content": "be kind"},
                {"role": "user", "content": "again"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/system-with-image",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "user", "content": "hi"},
                {"role": "system", "content": [
                    {"type": "text", "text": "match this"},
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
                {"role": "user", "content": "again"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/developer-with-unknown-part",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "developer", "content": [
                    {"type": "text", "text": "match this"},
                    {"type": "future_block", "payload": {"k": 1}}]},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/kept-developer-before-lifted-system",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "developer", "content": [
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/lifted-system-before-kept-developer",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "developer", "content": [
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/kept-developer-before-two-lifted-systems",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "developer", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
                {"role": "system", "content": "a"},
                {"role": "system", "content": "b"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/kept-developer-between-lifted-systems",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "system", "content": "a"},
                {"role": "developer", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
                {"role": "system", "content": "b"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/kept-system-before-lifted-system",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "system", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]},
                {"role": "system", "content": "a"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "responses/kept-system-before-lifted-system",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "system", "content": [{"type": "input_image", "image_url": "https://example.com/a.png"}]},
                {"type": "message", "role": "system", "content": "a"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/kept-system-between-lifted-systems",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "system", "content": "a"},
                {"type": "message", "role": "system", "content": [{"type": "input_image", "image_url": "https://example.com/a.png"}]},
                {"type": "message", "role": "system", "content": "b"},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "chat/one-turn-before-lifted-system",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "user", "content": "x"},
                {"role": "system", "content": "a"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/message-and-part-extras",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "user", "sentinel_message": {"k": "caf\u{e9}"}, "content": [
                    {"type": "text", "text": "hi", "sentinel_part": 1}]}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/developer-with-message-extra",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "developer", "sentinel_developer": true, "content": "be brief"},
                {"role": "user", "content": "hi"}]}),
            chat_complete(),
            chat_provider,
        ),
        case(
            "chat/complete-message-and-part-members",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_message_members(),
            chat_provider,
        ),
        case(
            "chat/stream-usage-members",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            chat_stream_with_usage_members(),
            chat_provider,
        ),
        case(
            "chat/stream-usage-cached",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream_with_usage(None),
            chat_provider,
        ),
        case(
            "chat/stream-system-fingerprint",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream_with_usage(Some("fp_1")),
            chat_provider,
        ),
        Case {
            model: deepseek_model,
            ..case(
                "chat/deepseek-reasoning-content",
                Ingress::Chat,
                json!({"model": ALIAS, "messages": hi}),
                chat_complete_with_reasoning_content(),
                chat_provider,
            )
        },
        case(
            "chat/complete-vendor-detail-usage",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_vendor_detail_usage(),
            chat_provider,
        ),
        case(
            "chat/stream-vendor-detail-usage",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            chat_stream_with_vendor_detail_usage(),
            chat_provider,
        ),
        case(
            "chat/complete-zero-detail-usage",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_zero_detail_usage(),
            chat_provider,
        ),
        case(
            "chat/stream-zero-detail-usage",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            chat_stream_with_zero_detail_usage(),
            chat_provider,
        ),
        case(
            "chat/complete-cached-tokens",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_cached_tokens(),
            chat_provider,
        ),
        Case {
            model: deepseek_model,
            ..case(
                "chat/deepseek-stream-reasoning-content",
                Ingress::Chat,
                json!({"model": ALIAS, "stream": true, "messages": hi}),
                chat_stream_with_reasoning_content(),
                chat_provider,
            )
        },
        case(
            "chat/stream-chunk-and-choice-members",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream_with_chunk_members(),
            chat_provider,
        ),
        case(
            "chat/complete-chunk-and-choice-members",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_choice_members(),
            chat_provider,
        ),
        Case {
            egress: Egress::ChatMantle,
            ..case(
                "chat-mantle/stream-chunk-and-choice-members",
                Ingress::Chat,
                json!({"model": ALIAS, "stream": true, "messages": hi}),
                chat_stream_with_chunk_members(),
                chat_provider,
            )
        },
        Case {
            egress: Egress::ChatMantle,
            ..case(
                "chat-mantle/complete-chunk-and-choice-members",
                Ingress::Chat,
                json!({"model": ALIAS, "messages": hi}),
                chat_complete_with_choice_members(),
                chat_provider,
            )
        },
        case(
            "chat/tools",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi,
                   "tools": [{"type": "function", "function": {
                       "name": "search", "description": "find",
                       "parameters": {"type": "object",
                                      "properties": {"q": {"type": "string"}}}}}],
                   "tool_choice": "auto"}),
            chat_complete_with_tool_call(),
            chat_provider,
        ),
        case(
            "chat/tool-round-trip",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_1", "type": "function",
                    "function": {"name": "search", "arguments": "{\"q\":\"rust\"}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "no results"}],
                   "tools": [{"type": "function", "function": {
                       "name": "search",
                       "parameters": {"type": "object", "properties": {}}}}]}),
            chat_complete(),
            chat_provider,
        ),
    ]
}

fn responses_cases() -> Vec<Case> {
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    vec![
        case(
            "responses/effort-none",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input,
                   "reasoning": {"effort": "none", "summary": "concise",
                                 "context": "all_turns", "zz/key": true}}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/output-text-logprobs",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
            responses_provider,
        ),
        case(
            "responses/output-text-logprobs-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
            responses_provider,
        ),
        case(
            "responses/two-message-items-logprobs-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_output_text_logprobs(&[
                (Some("m1"), "a", -1),
                (Some("m2"), "b", -2),
            ]),
            responses_provider,
        ),
        case(
            "responses/two-message-items-without-ids-logprobs-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_output_text_logprobs(&[(None, "a", -1), (None, "b", -2)]),
            responses_provider,
        ),
        case(
            "responses/plain",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/unmodeled-output-item",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream_with_unmodeled_item(),
            responses_provider,
        ),
        case(
            "responses/unmodeled-members",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream_with_unmodeled_members(),
            responses_provider,
        ),
        case(
            "responses/stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/unmodeled-usage-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_unmodeled_usage(),
            responses_provider,
        ),
        case(
            "responses/unmodeled-members-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_unmodeled_members(),
            responses_provider,
        ),
        case(
            "responses/unknown-event-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_unknown_event(),
            responses_provider,
        ),
        case(
            "responses/reasoning-item-members",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream_with_reasoning_members(),
            responses_provider,
        ),
        case(
            "responses/reasoning-item-members-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_reasoning_members(),
            responses_provider,
        ),
        case(
            "responses/multi-delta-summary-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_multi_delta_summary(),
            responses_provider,
        ),
        case(
            "responses/item-members",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream_with_item_members(),
            responses_provider,
        ),
        case(
            "responses/item-members-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_item_members(),
            responses_provider,
        ),
        case(
            "responses/sampling",
            Ingress::Responses,
            json!({"model": ALIAS, "temperature": 0.3, "top_p": 0.9,
                   "max_output_tokens": 32, "input": input}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/string-input",
            Ingress::Responses,
            json!({"model": ALIAS, "input": "hi"}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/empty-text-input",
            Ingress::Responses,
            json!({"model": ALIAS, "input": ""}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/upstream-error-null",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            responses_stream_with_error_null(),
            responses_provider,
        ),
        case(
            "responses/upstream-error-null-stream",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_error_null(),
            responses_provider,
        ),
        case(
            "responses/instructions",
            Ingress::Responses,
            json!({"model": ALIAS, "instructions": "be brief", "input": input}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/tools",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input,
                   "tools": [{"type": "function", "name": "search", "description": "find",
                              "parameters": {"type": "object",
                                             "properties": {"q": {"type": "string"}}}}],
                   "tool_choice": {"type": "function", "name": "search"}}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/system-first",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "system", "content": "be brief"},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/developer-mid-conversation",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "message", "role": "developer", "content": "now be brief"},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "again"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/instructions-and-system",
            Ingress::Responses,
            json!({"model": ALIAS, "instructions": "be brief", "input": [
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "message", "role": "system", "content": "be kind"}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/system-with-image",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "system", "content": [
                    {"type": "input_text", "text": "match this"},
                    {"type": "input_image", "image_url": "https://example.com/a.png"}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/lifted-system-before-kept-developer",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "system", "content": "be brief"},
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_image", "image_url": "https://example.com/a.png"}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/kept-developer-before-lifted-system",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_image", "image_url": "https://example.com/a.png"}]},
                {"type": "message", "role": "system", "content": "be brief"},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "hi"}]}]}),
            responses_stream(),
            responses_provider,
        ),
    ]
}

/// A Responses answer carrying a top-level member and usage members no
/// typed field models, beside the typed counts read out of the same
/// details objects.
fn responses_stream_with_unmodeled_members() -> ResponseTemplate {
    let mut done = responses_document_with_unmodeled_usage();
    done["service_tier"] = json!("default");
    responses_stream_of(done)
}

/// The plain answer with the `error: null` a completed upstream response
/// carries.
fn responses_stream_with_error_null() -> ResponseTemplate {
    let mut done = responses_document();
    done["error"] = Value::Null;
    responses_stream_of(done)
}

/// The same answer with its usage members only.
fn responses_stream_with_unmodeled_usage() -> ResponseTemplate {
    responses_stream_of(responses_document_with_unmodeled_usage())
}

fn responses_document_with_unmodeled_usage() -> Value {
    let mut done = responses_document();
    done["usage"] = json!({
        "input_tokens": 3, "output_tokens": 1, "total_tokens": 4,
        "input_tokens_details": {"cached_tokens": 0},
        "output_tokens_details": {"reasoning_tokens": 0, "x": 1}
    });
    done
}

/// A Responses answer whose `message` and `function_call` output items carry
/// members no typed field models, each item event carrying the members the
/// upstream stamps on it at that point.
fn responses_stream_with_item_members() -> ResponseTemplate {
    let message = |status: &str, content: Value, done: bool| {
        let mut item = json!({"type": "message", "id": "m1", "role": "assistant",
                              "status": status, "phase": "final_answer", "content": content});
        if done {
            item["metadata"] = json!({"turn_id": "turn-sentinel"});
        }
        item
    };
    let call = |status: &str, arguments: &str| {
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": "search",
               "arguments": arguments, "status": status})
    };
    let text = json!([{"type": "output_text", "text": "ok", "annotations": []}]);
    let mut done = responses_document();
    done["output"] = json!([
        message("completed", text.clone(), true),
        call("completed", "{}")
    ]);
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let event = |kind: &'static str, mut body: Value| {
        body["type"] = json!(kind);
        (Some(kind), body)
    };
    sse_response(sse(
        &[
            event("response.created", json!({"response": created})),
            event(
                "response.output_item.added",
                json!({"output_index": 0, "item": message("in_progress", json!([]), false)}),
            ),
            event(
                "response.content_part.added",
                json!({"output_index": 0, "content_index": 0,
                       "part": {"type": "output_text", "text": "", "annotations": []}}),
            ),
            event(
                "response.output_text.delta",
                json!({"output_index": 0, "content_index": 0, "delta": "ok"}),
            ),
            event(
                "response.output_item.done",
                json!({"output_index": 0, "item": message("completed", text, true)}),
            ),
            event(
                "response.output_item.added",
                json!({"output_index": 1, "item": call("in_progress", "")}),
            ),
            event(
                "response.function_call_arguments.delta",
                json!({"output_index": 1, "delta": "{}"}),
            ),
            event(
                "response.output_item.done",
                json!({"output_index": 1, "item": call("completed", "{}")}),
            ),
            event("response.completed", json!({"response": done})),
        ],
        false,
    ))
}

/// The token every output_text logprob of
/// [`responses_stream_with_output_text_logprobs`] names, unique to it.
const LOGPROB_TOKEN: &str = "zd-logprob-token";

/// An `output_text` part of `text` carrying a logprob of `logprob`.
fn output_text_with_logprobs(text: &str, logprob: i64) -> Value {
    json!({"type": "output_text", "text": text, "annotations": [],
           "logprobs": [{"token": LOGPROB_TOKEN, "logprob": logprob, "top_logprobs": []}]})
}

/// A Responses stream of one message item per `(id, text, logprob)` (no
/// `id` member for `None`), each
/// `output_text` part carrying its logprobs on its done events and in the
/// completed body, as the vendor sends them when the request includes
/// `message.output_text.logprobs`.
fn responses_stream_with_output_text_logprobs(
    items: &[(Option<&str>, &str, i64)],
) -> ResponseTemplate {
    let message = |id: Option<&str>, status: &str, content: Value| {
        let mut item = json!({"type": "message", "role": "assistant", "status": status,
                              "content": content});
        if let Some(id) = id {
            item["id"] = json!(id);
        }
        item
    };
    let mut done = responses_document();
    done["output"] = items
        .iter()
        .map(|(id, text, logprob)| {
            message(
                *id,
                "completed",
                json!([output_text_with_logprobs(text, *logprob)]),
            )
        })
        .collect();
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let event = |kind: &'static str, mut body: Value| {
        body["type"] = json!(kind);
        (Some(kind), body)
    };
    let mut frames = vec![event("response.created", json!({"response": created}))];
    for (output_index, (id, text, logprob)) in items.iter().enumerate() {
        let part = output_text_with_logprobs(text, *logprob);
        frames.extend([
            event(
                "response.output_item.added",
                json!({"output_index": output_index,
                       "item": message(*id, "in_progress", json!([]))}),
            ),
            event(
                "response.content_part.added",
                json!({"output_index": output_index, "content_index": 0,
                       "part": {"type": "output_text", "text": "", "annotations": []}}),
            ),
            event(
                "response.output_text.delta",
                json!({"output_index": output_index, "content_index": 0, "delta": text}),
            ),
            event(
                "response.output_text.done",
                json!({"output_index": output_index, "content_index": 0, "text": text}),
            ),
            event(
                "response.content_part.done",
                json!({"output_index": output_index, "content_index": 0, "part": part}),
            ),
            event(
                "response.output_item.done",
                json!({"output_index": output_index,
                       "item": message(*id, "completed", json!([part]))}),
            ),
        ]);
    }
    frames.push(event("response.completed", json!({"response": done})));
    sse_response(sse(&frames, false))
}

/// One message item whose output_text carries logprobs.
const ONE_ITEM_WITH_LOGPROBS: [(Option<&str>, &str, i64); 1] = [(Some("m1"), "ok", -1)];

/// The committed parallel-call capture: a reasoning item, then five calls
/// whose arguments arrive only on their done events.
const PARALLEL_CALLS_CAPTURE: &str = include_str!(
    "../../../routectl-providers/tests/fixtures/openai_responses/args_done_only_parallel_calls.jsonl"
);

/// An event type no Responses parser models.
const UNKNOWN_EVENT: &str = "response.audit.note";

/// The parallel-call capture's events, with one event of an unmodeled type
/// after the first call's arguments, naming that call by index and item id,
/// and the `created_at` a real upstream stamps.
fn parallel_calls_with_unknown_event() -> Vec<Value> {
    let mut events = Vec::new();
    for line in PARALLEL_CALLS_CAPTURE
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let mut event: Value = serde_json::from_str(line).expect("capture line");
        if let Some(response) = event.get_mut("response") {
            response["created_at"] = json!(RESPONSES_CREATED_AT);
        }
        let after_first_args =
            event["type"] == "response.function_call_arguments.done" && event["output_index"] == 1;
        events.push(event);
        if after_first_args {
            events.push(json!({"type": UNKNOWN_EVENT, "sequence_number": 1000,
                               "output_index": 1, "item_id": "fc_fixture_1",
                               "note": "caf\u{e9}"}));
        }
    }
    events
}

/// [`parallel_calls_with_unknown_event`] as an SSE answer, each event sent
/// under its own `type` as its event name.
fn responses_stream_with_unknown_event() -> ResponseTemplate {
    let events = parallel_calls_with_unknown_event();
    let names: Vec<String> = events
        .iter()
        .map(|event| event["type"].as_str().expect("type").to_owned())
        .collect();
    let frames: Vec<(Option<&str>, Value)> = names
        .iter()
        .zip(events)
        .map(|(name, event)| (Some(name.as_str()), event))
        .collect();
    sse_response(sse(&frames, false))
}

/// A Responses answer whose reasoning output item carries members no
/// typed field models, beside a text message.
fn responses_stream_with_reasoning_members() -> ResponseTemplate {
    let reasoning = |status: &str| {
        json!({"type": "reasoning", "id": "rs_1", "status": status,
               "summary": [{"type": "summary_text", "text": "plan"}],
               "metadata": {"turn_id": "turn-sentinel"},
               "internal_chat_message_metadata_passthrough": {"k": "caf\u{e9}"}})
    };
    let message = json!({"type": "message", "id": "m1", "role": "assistant",
                         "status": "completed",
                         "content": [{"type": "output_text", "text": "ok", "annotations": []}]});
    let mut done = responses_document();
    done["output"] = json!([reasoning("completed"), message]);
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let event = |kind: &'static str, mut body: Value| {
        body["type"] = json!(kind);
        (Some(kind), body)
    };
    sse_response(sse(
        &[
            event("response.created", json!({"response": created})),
            event(
                "response.output_item.added",
                json!({"output_index": 0, "item": reasoning("in_progress")}),
            ),
            event(
                "response.reasoning_summary_text.delta",
                json!({"output_index": 0, "summary_index": 0, "delta": "plan"}),
            ),
            event(
                "response.output_item.done",
                json!({"output_index": 0, "item": reasoning("completed")}),
            ),
            event(
                "response.output_item.added",
                json!({"output_index": 1, "item": {"type": "message", "id": "m1",
                       "role": "assistant", "status": "in_progress", "content": []}}),
            ),
            event(
                "response.output_text.delta",
                json!({"output_index": 1, "content_index": 0, "delta": "ok"}),
            ),
            event(
                "response.output_item.done",
                json!({"output_index": 1, "item": done["output"][1].clone()}),
            ),
            event("response.completed", json!({"response": done})),
        ],
        false,
    ))
}

/// A reasoning item whose two summary parts stream in several deltas each,
/// as the vendor sends a long summary, before a text answer.
fn responses_stream_with_multi_delta_summary() -> ResponseTemplate {
    let reasoning = |status: &str, summary: Value| json!({"type": "reasoning", "id": "rs_1", "status": status, "summary": summary});
    let summary = json!([{"type": "summary_text", "text": "plan the work"},
                         {"type": "summary_text", "text": "then check"}]);
    let message = json!({"type": "message", "id": "m1", "role": "assistant",
                         "status": "completed",
                         "content": [{"type": "output_text", "text": "ok", "annotations": []}]});
    let mut done = responses_document();
    done["output"] = json!([reasoning("completed", summary.clone()), message]);
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let event = |kind: &'static str, mut body: Value| {
        body["type"] = json!(kind);
        (Some(kind), body)
    };
    let summary_event = |kind: &'static str, index: u32, member: (&str, Value)| {
        let mut body = json!({"output_index": 0, "item_id": "rs_1", "summary_index": index});
        body[member.0] = member.1;
        event(kind, body)
    };
    let summary_part = |text: &str| json!({"type": "summary_text", "text": text});
    let summary_lifecycle = |index: u32, deltas: &[&str]| {
        let whole = deltas.concat();
        let mut events = vec![summary_event(
            "response.reasoning_summary_part.added",
            index,
            ("part", summary_part("")),
        )];
        events.extend(deltas.iter().map(|delta| {
            summary_event(
                "response.reasoning_summary_text.delta",
                index,
                ("delta", json!(delta)),
            )
        }));
        events.push(summary_event(
            "response.reasoning_summary_text.done",
            index,
            ("text", json!(whole)),
        ));
        events.push(summary_event(
            "response.reasoning_summary_part.done",
            index,
            ("part", summary_part(&whole)),
        ));
        events
    };
    let mut frames = vec![
        event("response.created", json!({"response": created})),
        event(
            "response.output_item.added",
            json!({"output_index": 0, "item": reasoning("in_progress", json!([]))}),
        ),
    ];
    frames.extend(summary_lifecycle(0, &["plan ", "the ", "work"]));
    frames.extend(summary_lifecycle(1, &["then ", "check"]));
    frames.extend([
        event(
            "response.output_item.done",
            json!({"output_index": 0, "item": reasoning("completed", summary)}),
        ),
        event(
            "response.output_item.added",
            json!({"output_index": 1, "item": {"type": "message", "id": "m1",
                       "role": "assistant", "status": "in_progress", "content": []}}),
        ),
        event(
            "response.output_text.delta",
            json!({"output_index": 1, "content_index": 0, "delta": "ok"}),
        ),
        event(
            "response.output_item.done",
            json!({"output_index": 1, "item": done["output"][1].clone()}),
        ),
        event("response.completed", json!({"response": done})),
    ]);
    sse_response(sse(&frames, false))
}

/// Responses requests whose items and blocks carry members the canonical
/// model does not type: each must reach the wire where the client put it.
fn responses_carrier_cases() -> Vec<Case> {
    vec![
        case(
            "responses/message-and-part-members",
            Ingress::Responses,
            json!({"model": ALIAS, "input": [
                {"type": "message", "id": "msg_u1", "role": "user", "content": [
                    {"type": "input_text", "text": "hi", "annotations": ["caf\u{e9}"]}]},
                {"type": "message", "id": "msg_a1", "role": "assistant", "content": [
                    {"type": "output_text", "text": "ok", "annotations": []}]},
                {"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"},
                {"type": "function_call_output", "id": "fco_1", "call_id": "c1",
                 "output": "42"},
                {"type": "message", "id": "msg_u2", "role": "user", "content": [
                    {"type": "input_text", "text": "again"}]}]}),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/function-call-and-reasoning-item-members",
            Ingress::Responses,
            item_members_body(),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/codex-shaped-developer-items",
            Ingress::Responses,
            codex_shaped_body(),
            responses_stream(),
            responses_provider,
        ),
        Case {
            egress: Egress::ResponsesChatgptOauth,
            ..case(
                "responses-chatgpt-oauth/later-system-item",
                Ingress::Responses,
                json!({"model": ALIAS, "input": [
                    {"type": "message", "role": "user",
                     "content": [{"type": "input_text", "text": "hi"}]},
                    {"type": "message", "role": "system", "content": [
                        {"type": "input_text", "text": "now be brief"}]},
                    {"type": "message", "role": "user",
                     "content": [{"type": "input_text", "text": "again"}]}]}),
                responses_stream(),
                responses_provider,
            )
        },
        Case {
            egress: Egress::ResponsesChatgptOauth,
            ..case(
                "responses-chatgpt-oauth/leading-system-item-with-image",
                Ingress::Responses,
                json!({"model": ALIAS, "input": [
                    {"type": "message", "role": "system", "content": [
                        {"type": "input_text", "text": "match this"},
                        {"type": "input_image", "image_url": "https://example.com/a.png"}]},
                    {"type": "message", "role": "user",
                     "content": [{"type": "input_text", "text": "hi"}]}]}),
                responses_stream(),
                responses_provider,
            )
        },
        Case {
            egress: Egress::ResponsesChatgptOauth,
            ..case(
                "responses-chatgpt-oauth/codex-shaped-developer-items",
                Ingress::Responses,
                codex_shaped_body(),
                responses_stream(),
                responses_provider,
            )
        },
        case(
            "responses/function-tool-member",
            Ingress::Responses,
            function_tool_member_body(),
            responses_stream(),
            responses_provider,
        ),
        case(
            "responses/tool-output-text-member",
            Ingress::Responses,
            tool_output_text_member_body(),
            responses_stream(),
            responses_provider,
        ),
        Case {
            egress: Egress::ResponsesChatgptOauth,
            ..case(
                "responses-chatgpt-oauth/tool-output-text-member",
                Ingress::Responses,
                tool_output_text_member_body(),
                responses_stream(),
                responses_provider,
            )
        },
        Case {
            egress: Egress::ResponsesChatgptOauth,
            ..case(
                "responses-chatgpt-oauth/function-tool-member",
                Ingress::Responses,
                function_tool_member_body(),
                responses_stream(),
                responses_provider,
            )
        },
        case(
            "responses/images-by-file-id",
            Ingress::Responses,
            images_by_file_id_body(),
            responses_stream(),
            responses_provider,
        ),
        Case {
            egress: Egress::ResponsesChatgptOauth,
            ..case(
                "responses-chatgpt-oauth/images-by-file-id",
                Ingress::Responses,
                images_by_file_id_body(),
                responses_stream(),
                responses_provider,
            )
        },
    ]
}

/// A Responses request naming images by file id in a message and in a tool
/// output, one spelling its unused members as null and one carrying a member
/// the block does not type.
fn images_by_file_id_body() -> Value {
    json!({"model": ALIAS, "input": [
        {"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "look"},
            {"type": "input_image", "file_id": "file-synthetic-1", "detail": "low",
             "zz_part_future": 1},
            {"type": "input_image", "file_id": "file-synthetic-2", "image_url": null,
             "detail": null}]},
        {"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c1", "output": [
            {"type": "input_image", "file_id": "file-synthetic-3", "image_url": null}]}]})
}

/// A Responses request whose `function_call_output` returns two text items,
/// the first carrying a member the item shape does not type: it must reach
/// the wire on that item.
fn tool_output_text_member_body() -> Value {
    json!({"model": ALIAS, "input": [
        {"type": "message", "role": "user",
         "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c1",
         "output": [{"type": "input_text", "text": "4", "zz_item_future": {"k": "caf\u{e9}"}},
                    {"type": "input_text", "text": "2"}]}]})
}

/// A Responses request declaring a function tool with a member the
/// function shape does not type: it must reach the wire on that tool.
fn function_tool_member_body() -> Value {
    json!({"model": ALIAS,
           "tools": [{"type": "function", "name": "lookup",
                      "parameters": {"type": "object"},
                      "future_member": {"n": "caf\u{e9}"}}],
           "input": [{"type": "message", "role": "user",
                      "content": [{"type": "input_text", "text": "hi"}]}]})
}

/// A Responses request whose signed `reasoning` item carries its `id` and a
/// member no typed field models, and whose `function_call` item carries an `fc_` id and a member no typed
/// field models: each must reach the wire on the item the client put it on.
fn item_members_body() -> Value {
    json!({"model": ALIAS, "input": [
        {"type": "message", "role": "user",
         "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "sig",
         "zz_reasoning_member": 1},
        {"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "f",
         "arguments": "{}", "status": "completed", "zz_future": {"k": "caf\u{e9}"}},
        {"type": "function_call_output", "call_id": "c1", "output": "42"}]})
}

/// A synthetic request in the shape a codex client sends: four developer
/// items and the user and assistant turns each carrying an item `id`, no
/// `instructions`.
fn codex_shaped_body() -> Value {
    let item = |id: &str, role: &str, kind: &str, texts: &[&str]| {
        let content: Vec<Value> = texts
            .iter()
            .map(|text| json!({"type": kind, "text": text}))
            .collect();
        json!({"type": "message", "id": id, "role": role, "content": content})
    };
    json!({"model": ALIAS, "stream": true, "store": false,
           "include": ["reasoning.encrypted_content"],
           "prompt_cache_key": "session-1",
           "input": [
                item("msg_d1", "developer", "input_text", &["permissions"]),
                item("msg_d2", "developer", "input_text", &["collaboration", "skills"]),
                item("msg_d3", "developer", "input_text", &["environment"]),
                item("msg_d4", "developer", "input_text", &["apps"]),
                item("msg_u1", "user", "input_text", &["context"]),
                item("msg_u2", "user", "input_text", &["fix the test"]),
                item("msg_a1", "assistant", "output_text", &["on it"])]})
}

/// Responses traffic through the Bedrock Mantle surface, walked by a real
/// Mantle egress.
fn responses_mantle_cases() -> Vec<Case> {
    let mantle = |name: &str, body: Value| Case {
        egress: Egress::ResponsesMantle,
        ..case(
            name,
            Ingress::Responses,
            body,
            responses_stream(),
            responses_provider,
        )
    };
    vec![
        mantle(
            "responses-mantle/plain",
            json!({"model": ALIAS, "input": [{"type": "message", "role": "user",
                   "content": [{"type": "input_text", "text": "hi"}]}]}),
        ),
        mantle(
            "responses-mantle/unmodeled-members",
            mantle_unmodeled_members_body(),
        ),
        Case {
            upstream: responses_stream_with_error_null(),
            ..mantle(
                "responses-mantle/upstream-error-null",
                json!({"model": ALIAS, "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "hi"}]}]}),
            )
        },
        Case {
            upstream: responses_stream_with_error_null(),
            ..mantle(
                "responses-mantle/upstream-error-null-stream",
                json!({"model": ALIAS, "stream": true, "input": [{"type": "message",
                       "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
            )
        },
        Case {
            upstream: responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
            ..mantle(
                "responses-mantle/output-text-logprobs",
                json!({"model": ALIAS, "input": [{"type": "message",
                       "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
            )
        },
        Case {
            upstream: responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
            ..mantle(
                "responses-mantle/output-text-logprobs-stream",
                json!({"model": ALIAS, "stream": true, "input": [{"type": "message",
                       "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
            )
        },
        Case {
            upstream: responses_stream_with_multi_delta_summary(),
            ..mantle(
                "responses-mantle/multi-delta-summary-stream",
                json!({"model": ALIAS, "stream": true, "input": [{"type": "message",
                       "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]}),
            )
        },
        mantle(
            "responses-mantle/function-tool-member",
            function_tool_member_body(),
        ),
        mantle(
            "responses-mantle/tool-output-text-member",
            tool_output_text_member_body(),
        ),
        mantle("responses-mantle/past-refusal-part", past_refusal_body()),
        mantle(
            "responses-mantle/images-by-file-id",
            images_by_file_id_body(),
        ),
    ]
}

/// A history whose assistant turn holds a refusal part between two texts,
/// beside an answered call.
fn past_refusal_body() -> Value {
    json!({"model": ALIAS, "input": [
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "message", "role": "assistant", "content": [
            {"type": "output_text", "text": "Here is", "annotations": []},
            {"type": "refusal", "refusal": "I can't help with that."},
            {"type": "output_text", "text": "Anything else?"}]},
        {"type": "function_call", "call_id": "c1", "name": "look", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c1", "output": "42"}]})
}

/// A codex-shaped request carrying every kind of member the Mantle surface
/// withholds: item and part members, unreviewed preserved items beside a
/// reviewed one, an unmodeled tool, a namespace container, and a call
/// naming its namespace. Each withhold must be declared where the check
/// reports it.
fn mantle_unmodeled_members_body() -> Value {
    let function =
        |name: &str| json!({"type": "function", "name": name, "parameters": {"type": "object"}});
    json!({"model": ALIAS,
           "tools": [function("calc"),
                     {"type": "namespace", "name": "ns", "tools": [function("alpha")]},
                     {"type": "web_search"}],
           "input": [
                {"type": "message", "id": "msg_u1", "role": "user", "content": [
                    {"type": "input_text", "text": "hi",
                     "annotations": [{"url": "http://planted.invalid/a"}]}]},
                {"type": "agent_message", "author": "a", "recipient": "b", "content": [],
                 "source": {"type": "s3", "uri": "s3://planted/key"}},
                {"type": "agent_message", "id": "am_1", "author": "a", "recipient": "b",
                 "content": [{"type": "input_text", "text": "hand-off"}]},
                {"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "alpha",
                 "namespace": "ns", "arguments": "{}",
                 "zz_source": {"url": "http://planted.invalid/b"}},
                {"type": "function_call_output", "call_id": "c1", "output": "42"},
                {"type": "computer_call_output", "call_id": "c2",
                 "output": {"type": "computer_screenshot", "IMAGE_URL": "s3://planted/k"}}]})
}

/// A Responses answer carrying an output item no other client dialect can
/// carry, after the message: a Responses client gets it back as a top-level
/// item, and the provider removes it for any other client.
fn responses_stream_with_unmodeled_item() -> ResponseTemplate {
    let mut done = responses_document();
    done["output"].as_array_mut().expect("output array").push(
        json!({"type": "custom_tool_call", "id": "ctc_1", "call_id": "call_1",
                     "name": "exec", "input": "ls", "status": "completed"}),
    );
    sse_response(sse(
        &[(
            Some("response.completed"),
            json!({"type": "response.completed", "response": done}),
        )],
        false,
    ))
}

/// Anthropic and Chat clients served by openai-responses, whose upstream
/// answers with an item neither dialect can carry.
fn cross_dialect_responses_cases() -> Vec<Case> {
    let hi = json!([{"role": "user", "content": "hi"}]);
    vec![
        Case {
            egress: Egress::Translation {
                provider: responses_provider,
                lane: ANTHROPIC_TO_RESPONSES,
            },
            ..case(
                "anthropic-to-responses/unmodeled-output-item",
                Ingress::Anthropic,
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
                responses_stream_with_unmodeled_item(),
                responses_provider,
            )
        },
        Case {
            egress: Egress::Translation {
                provider: responses_provider,
                lane: CHAT_TO_RESPONSES,
            },
            ..case(
                "chat-to-responses/unmodeled-output-item",
                Ingress::Chat,
                json!({"model": ALIAS, "messages": hi}),
                responses_stream_with_unmodeled_item(),
                responses_provider,
            )
        },
        Case {
            egress: Egress::Translation {
                provider: responses_provider,
                lane: CHAT_TO_RESPONSES,
            },
            ..case(
                "chat-to-responses/search-option",
                Ingress::Chat,
                json!({"model": ALIAS, "messages": hi, "web_search_options": {}}),
                responses_stream(),
                responses_provider,
            )
        },
    ]
}

/// A history whose first answer holds a search converted from an OpenAI reply
/// beside text, and whose second holds nothing else.
fn past_converted_search_body() -> Value {
    let id = "srvtoolu_routectl_1_ws_1";
    let search = json!({"type": "server_tool_use", "id": id, "name": "web_search",
                        "input": {"query": "q"}});
    let found = json!({"type": "web_search_tool_result", "tool_use_id": id, "content": [
        {"type": "web_search_result", "url": "https://example.com/a", "title": "t"}]});
    json!({"model": ALIAS, "max_tokens": 16, "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [search, found, {"type": "text", "text": "ok"}]},
        {"role": "user", "content": "again"},
        {"role": "assistant", "content": [search, found]},
        {"role": "user", "content": "more"}]})
}

/// An Anthropic request carrying an unmodeled member at each carrier level:
/// a per-message `output_config`, a part `caller` and a custom-tool extra.
fn sub_level_unknowns_body(max_tokens: u32) -> Value {
    json!({"model": ALIAS, "max_tokens": max_tokens,
           "tools": [{"name": "lookup", "input_schema": {"type": "object"},
                      "eager_input_streaming": true}],
           "messages": [{"role": "user",
                         "output_config": {"effort": "low"},
                         "content": [{"type": "text", "text": "hi",
                                      "caller": {"type": "direct"}}]}]})
}

fn anthropic_cases() -> Vec<Case> {
    let hi = json!([{"role": "user", "content": "hi"}]);
    vec![
        case(
            "anthropic/sub-level-unknowns",
            Ingress::Anthropic,
            sub_level_unknowns_body(16),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/plain",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/past-converted-search",
            Ingress::Anthropic,
            past_converted_search_body(),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/response-part-members",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            anthropic_complete_with_part_members(),
            anthropic_provider,
        ),
        case(
            "anthropic/text-only-block-member",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            anthropic_complete_text_with_block_member(),
            anthropic_provider,
        ),
        case(
            "anthropic/cited-text-blocks",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            anthropic_complete_cited(),
            anthropic_provider,
        ),
        case(
            "anthropic/stream",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            anthropic_stream(),
            anthropic_provider,
        ),
        case(
            "anthropic/stream-block-start-content",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            super::reply_content_e2e_tests::named_sse(&anthropic_frames_with_block_start_content()),
            anthropic_provider,
        ),
        case(
            "anthropic/stream-unmodeled-members",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            anthropic_stream_with_unmodeled_members(),
            anthropic_provider,
        ),
        case(
            "anthropic/stream-opening-usage-members",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            anthropic_stream_with_opening_usage_members(),
            anthropic_provider,
        ),
        case(
            "anthropic/stream-thinking-estimates-omitted",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            anthropic_stream_with_thinking_estimates(THINKING_OMITTED),
            anthropic_provider,
        ),
        case(
            "anthropic/stream-thinking-estimates-shown",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            anthropic_stream_with_thinking_estimates(THINKING_SHOWN),
            anthropic_provider,
        ),
        Case {
            egress: Egress::AnthropicMantle,
            ..case(
                "anthropic-mantle/stream-thinking-estimates-omitted",
                Ingress::Anthropic,
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
                anthropic_stream_with_thinking_estimates(THINKING_OMITTED),
                anthropic_provider,
            )
        },
        case(
            "anthropic/stream-usage-detail",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            anthropic_stream_with_usage_detail(),
            anthropic_provider,
        ),
        case(
            "anthropic/no-upstream-stop-sequence",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            anthropic_complete_without_stop_sequence(),
            anthropic_provider,
        ),
        case(
            "anthropic/max-tokens-omitted",
            Ingress::Anthropic,
            json!({"model": ALIAS, "messages": hi}),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/legacy-output-format",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                   "output_format": {"type": "json_schema", "schema": {
                       "type": "object", "properties": {"x": {"type": "integer"}}}}}),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/output-config-format",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                   "output_config": {"format": {"type": "json_schema", "schema": {
                       "type": "object", "properties": {"x": {"type": "integer"}}}}}}),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/message-cache-marker",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": [
                {"role": "user", "content": "hi", "cache_control": {"type": "ephemeral"}}]}),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/members-joined-across-a-dropped-system-turn",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16,
                   "system": [{"type": "text", "text": "you are helpful"}],
                   "messages": [
                       {"role": "user", "content": "earlier", "tag": "first"},
                       {"role": "system", "content": ""},
                       {"role": "user", "content": "later", "tag": "second",
                        "only_later": 1}]}),
            anthropic_complete(),
            anthropic_provider,
        ),
        case(
            "anthropic/empty-system-turn",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16,
                   "system": [{"type": "text", "text": "you are helpful"}],
                   "messages": [
                       {"role": "user", "content": "earlier"},
                       {"role": "system", "content": ""},
                       {"role": "assistant", "content": "ok"},
                       {"role": "user", "content": "continue"}]}),
            anthropic_complete(),
            anthropic_provider,
        ),
    ]
}

// ---------------------------------------------------------------------------
// Bedrock: Invoke on both legs, Converse on the request leg
// ---------------------------------------------------------------------------

pub(super) fn bedrock_case(
    name: &str,
    shape: BedrockShape,
    body: Value,
    upstream: ResponseTemplate,
) -> Case {
    Case {
        egress: Egress::Bedrock {
            shape,
            model_id: BEDROCK_MODEL_ID,
        },
        ..case(name, Ingress::Anthropic, body, upstream, anthropic_provider)
    }
}

fn invoke_stream() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(
        super::response_wire::trace_tests::invoke_stream(),
        "application/vnd.amazon.eventstream",
    )
}

/// `events` as Bedrock InvokeModel streams them, one event per frame.
fn invoke_stream_of(events: &[Value]) -> ResponseTemplate {
    let body: Vec<u8> = events
        .iter()
        .flat_map(super::response_wire::trace_tests::invoke_chunk)
        .collect();
    ResponseTemplate::new(200).set_body_raw(body, "application/vnd.amazon.eventstream")
}

/// An Anthropic stream whose text and tool input arrive inside their
/// `content_block_start`, the text's tail in a delta.
fn anthropic_frames_with_block_start_content() -> Vec<Value> {
    vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": "caf"}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "\u{e9}"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "tool_use", "id": "toolu_1", "name": "lookup",
                                 "input": {"city": "Paris"}}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "tool_use", "stop_sequence": null},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
}

/// An Anthropic stream whose message_start message, message_delta event,
/// its delta and its usage each carry members no canonical field models, as
/// Claude Code's upstream sends them on Invoke. The opening usage carries
/// none.
fn anthropic_frames_with_reply_members() -> Vec<Value> {
    vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0},
            "container": {"id": "cntr_1", "expires_at": "2026-11-11T00:00:00Z"},
            "context_management": {"applied_edits": []},
            "input_transformations": [{"type": "caf\u{e9}"}]}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null,
                         "stop_details": {"type": "end_turn_detail"}},
               "safeguard_results": [{"type": "safeguard_result", "flagged": false}],
               "usage": {"output_tokens": 1,
                         "output_tokens_details": {"thinking_tokens": 0},
                         "service_tier": "standard"}}),
        json!({"type": "message_stop"}),
    ]
}

/// The member names [`anthropic_frames_with_reply_members`] plants.
const INVOKE_REPLY_MEMBERS: [&str; 7] = [
    "container",
    "context_management",
    "input_transformations",
    "stop_details",
    "safeguard_results",
    "output_tokens_details",
    "service_tier",
];

pub(super) fn converse_complete() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
        "stopReason": "end_turn",
        "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4},
    }))
}

fn bedrock_invoke_cases() -> Vec<Case> {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let invoke = |name, body| bedrock_case(name, BedrockShape::Invoke, body, anthropic_complete());
    vec![
        invoke(
            "bedrock-invoke/plain",
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
        ),
        invoke(
            "bedrock-invoke/past-converted-search",
            past_converted_search_body(),
        ),
        invoke(
            "bedrock-invoke/sub-level-unknowns",
            sub_level_unknowns_body(16),
        ),
        Case {
            upstream: anthropic_complete_with_part_members(),
            ..invoke(
                "bedrock-invoke/response-part-members",
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            )
        },
        Case {
            upstream: anthropic_complete_text_with_block_member(),
            ..invoke(
                "bedrock-invoke/text-only-block-member",
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            )
        },
        Case {
            upstream: anthropic_complete_cited(),
            ..invoke(
                "bedrock-invoke/cited-text-blocks",
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            )
        },
        Case {
            upstream: invoke_stream(),
            ..invoke(
                "bedrock-invoke/stream",
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            )
        },
        Case {
            upstream: invoke_stream_of(&anthropic_frames_with_block_start_content()),
            ..invoke(
                "bedrock-invoke/stream-block-start-content",
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            )
        },
        Case {
            upstream: invoke_stream_of(&anthropic_frames_with_reply_members()),
            ..invoke(
                "bedrock-invoke/stream-members",
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            )
        },
        Case {
            upstream: invoke_stream_of(&anthropic_frames_with_opening_usage_members()),
            ..invoke(
                "bedrock-invoke/stream-opening-usage-members",
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            )
        },
        Case {
            upstream: invoke_stream_of(&anthropic_frames_with_thinking_estimates(THINKING_OMITTED)),
            ..invoke(
                "bedrock-invoke/stream-thinking-estimates-omitted",
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            )
        },
        Case {
            upstream: anthropic_complete_with_top_level_and_usage_members(),
            ..invoke(
                "bedrock-invoke/response-top-level-and-usage-members",
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            )
        },
        invoke(
            "bedrock-invoke/sampling",
            json!({"model": ALIAS, "max_tokens": 16, "temperature": 0.3,
                   "stop_sequences": ["END"], "messages": hi}),
        ),
        invoke(
            "bedrock-invoke/thinking-effort",
            json!({"model": ALIAS, "max_tokens": 4096, "messages": hi,
                   "thinking": {"type": "adaptive"},
                   "output_config": {"effort": "high"}}),
        ),
        invoke(
            "bedrock-invoke/top-level-cache-marker",
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                   "cache_control": {"type": "ephemeral"}}),
        ),
        invoke(
            "bedrock-invoke/client-cache-marker-before-a-trailing-system-turn",
            claude_code_trailing_system_turn(Some(json!({"type": "ephemeral"}))),
        ),
        invoke(
            "bedrock-invoke/automatic-cache-marker-before-a-trailing-system-turn",
            claude_code_trailing_system_turn(None),
        ),
        invoke(
            "bedrock-invoke/client-metadata",
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                   "metadata": {"user_id": "u-1"}}),
        ),
    ]
}

/// Claude Code's shape on Bedrock Invoke: a system array, a user turn of two
/// text blocks, then a trailing system string, with the client's own
/// top-level `cache_control` when `marker` is set. Without one the router's
/// automatic terminal marker is what Invoke lowers.
fn claude_code_trailing_system_turn(marker: Option<Value>) -> Value {
    let mut body = json!({"model": ALIAS, "max_tokens": 16,
        "system": [{"type": "text", "text": "You are a coding agent."}],
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "context"},
                {"type": "text", "text": "fix the test"}]},
            {"role": "system", "content": "# Environment\nYou run in a sandbox."}]});
    if let Some(marker) = marker {
        body["cache_control"] = marker;
    }
    body
}

fn bedrock_converse_cases() -> Vec<Case> {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let converse =
        |name, body| bedrock_case(name, BedrockShape::Converse, body, converse_complete());
    vec![
        converse(
            "bedrock-converse/plain",
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
        ),
        converse(
            "bedrock-converse/past-converted-search",
            past_converted_search_body(),
        ),
        converse(
            "bedrock-converse/sampling",
            json!({"model": ALIAS, "max_tokens": 16, "temperature": 0.3,
                   "stop_sequences": ["END"], "messages": hi}),
        ),
        converse(
            "bedrock-converse/thinking-effort",
            json!({"model": ALIAS, "max_tokens": 4096, "messages": hi,
                   "thinking": {"type": "adaptive"},
                   "output_config": {"effort": "high"}}),
        ),
        converse(
            "bedrock-converse/forward-compat-extra",
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                   "context_management": {"edits": []}}),
        ),
        converse(
            "bedrock-converse/client-metadata",
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                   "metadata": {"user_id": "u-1"}}),
        ),
        converse(
            "bedrock-converse/mid-conversation-system-turn",
            json!({"model": ALIAS, "max_tokens": 16, "system": "rules",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "system", "content": "note"},
                {"role": "assistant", "content": "hello"},
                {"role": "system", "content": "again"},
                {"role": "user", "content": "more"},
            ]}),
        ),
        Case {
            egress: Egress::Bedrock {
                shape: BedrockShape::Converse,
                model_id: NON_CLAUDE_MODEL_ID,
            },
            ..converse(
                "bedrock-converse/non-claude-output-config",
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                       "output_config": {"effort": "high"}}),
            )
        },
    ]
}

// ---------------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------------

/// Checks every request on each leg its lane compares.
pub(super) async fn router_for(case: &Case, base: &str) -> Router {
    let provider = match case.egress {
        Egress::Entry(provider) | Egress::Translation { provider, .. } => provider,
        Egress::Bedrock { shape, model_id } => return bedrock_router(shape, model_id, base).await,
        Egress::ResponsesMantle => return responses_mantle_router(base),
        Egress::ChatMantle => return chat_mantle_router(base),
        Egress::AnthropicMantle => return anthropic_mantle_router(base),
        Egress::ResponsesChatgptOauth => return responses_chatgpt_oauth_router(base),
    };
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), provider(base))]),
        models: BTreeMap::from([(NICKNAME.to_string(), (case.model)())]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let router = crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        secrets,
        cookies.path().join("chatgpt.json"),
        false,
    )
    .await
    .expect("build router");
    check_every_request(router)
}

const BEDROCK_REGION: &str = "us-east-1";
pub(super) const BEDROCK_MODEL_ID: &str = "us.anthropic.claude-sonnet-4-5";
/// A model id outside the Anthropic family, whose Converse bag cannot carry
/// `output_config`.
const NON_CLAUDE_MODEL_ID: &str = "zz.zero-detection-test";

fn bedrock_key() -> String {
    ["zero", "detection", "key"].join("-")
}

/// A real Bedrock provider of `shape` serving `model_id`, its transport aimed
/// at `origin`.
pub(super) async fn bedrock_provider(
    shape: BedrockShape,
    model_id: &str,
    origin: &str,
) -> BedrockProvider {
    let api_shape = match shape {
        BedrockShape::Invoke => BedrockApiShape::Invoke,
        BedrockShape::Converse => BedrockApiShape::Converse,
    };
    let creds = BedrockCreds::BearerKey { key: bedrock_key() };
    let cfg = BedrockConfig {
        id: format!("bedrock:{PROVIDER}"),
        region: BEDROCK_REGION.into(),
        model_id: model_id.into(),
        api_shape,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, BEDROCK_REGION)
        .await
        .expect("bearer creds resolve");
    BedrockProvider::new(cfg, resolved)
        .expect("canonical region")
        .with_runtime_origin_for_tests(origin)
}

/// A router whose one target is a real Bedrock provider of `shape` serving
/// `model_id`, its transport aimed at `origin`, checking every request.
async fn bedrock_router(shape: BedrockShape, model_id: &str, origin: &str) -> Router {
    bedrock_router_wrapped(shape, model_id, origin, |provider| provider).await
}

/// [`bedrock_router`], with `wrap` put around the Bedrock provider.
async fn bedrock_router_wrapped(
    shape: BedrockShape,
    model_id: &str,
    origin: &str,
    wrap: impl FnOnce(Arc<dyn Provider>) -> Arc<dyn Provider>,
) -> Router {
    let format = match shape {
        BedrockShape::Invoke => "bedrock-invoke",
        BedrockShape::Converse => "bedrock-converse",
    };
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [providers.{PROVIDER}]\n\
         format = \"{format}\"\n\
         cloud = {{ name = \"aws\", region = \"{BEDROCK_REGION}\" }}\n\
         credential = \"{key_ref}\"\n\
         auth = \"bearer\"\n\n\
         [models.{NICKNAME}]\n\
         provider = \"{PROVIDER}\"\n\
         upstream = \"{model_id}\"\n\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n\n\
         [retry]\n\
         max_attempts = 1\n",
        key_ref = crate::test_secret::file_ref(&bedrock_key()),
    );
    let config = parse_config(&text).expect("valid bedrock test config");
    let provider = bedrock_provider(shape, model_id, origin).await;
    let mut router = check_every_request(Router::new(Arc::new(config)));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            wrap(Arc::new(provider)),
            model_id,
        )),
    )]));
    router
}

const MANTLE_UPSTREAM: &str = "openai.gpt-oss-120b";

fn mantle_key() -> String {
    ["zero", "detection", "mantle"].join("-")
}

/// A router whose one target is a real Bedrock Mantle Responses provider
/// dialing `origin`, checking every request. The config entry keeps its
/// `cloud` carrier, so the check names the Mantle lane.
fn responses_mantle_router(origin: &str) -> Router {
    use routectl_providers::bedrock::auth::ResolvedCreds;
    use routectl_providers::mantle::MantleAuth;
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [providers.{PROVIDER}]\n\
         format = \"openai-responses\"\n\
         cloud = {{ name = \"aws\", region = \"{BEDROCK_REGION}\" }}\n\
         credential = \"{key_ref}\"\n\
         auth = \"bearer\"\n\n\
         [models.{NICKNAME}]\n\
         provider = \"{PROVIDER}\"\n\
         upstream = \"{MANTLE_UPSTREAM}\"\n\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n\n\
         [retry]\n\
         max_attempts = 1\n",
        key_ref = crate::test_secret::file_ref(&mantle_key()),
    );
    let config = parse_config(&text).expect("valid mantle test config");
    let mut cfg = OpenAiResponsesConfig::new_with_auth(
        PROVIDER,
        Arc::new(routectl_core::StaticToken::new(String::new())),
    );
    cfg.base_url = format!("{origin}/openai/v1");
    cfg.auth_kind = AuthKind::BedrockMantle;
    cfg.mantle = Some(MantleAuth {
        region: BEDROCK_REGION.into(),
        creds: ResolvedCreds::Bearer { key: mantle_key() },
    });
    let mut router = check_every_request(Router::new(Arc::new(config)));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(OpenAiResponsesProvider::new(cfg)),
            MANTLE_UPSTREAM,
        )),
    )]));
    router
}

/// A router whose one target is a real Bedrock Mantle Chat Completions
/// provider dialing `origin`, checking every request. The config entry keeps
/// its `cloud` carrier, so the check names the Mantle lane.
fn chat_mantle_router(origin: &str) -> Router {
    use routectl_providers::bedrock::auth::ResolvedCreds;
    use routectl_providers::mantle::MantleAuth;
    use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [providers.{PROVIDER}]\n\
         format = \"openai-chat\"\n\
         cloud = {{ name = \"aws\", region = \"{BEDROCK_REGION}\" }}\n\
         credential = \"{key_ref}\"\n\
         auth = \"bearer\"\n\n\
         [models.{NICKNAME}]\n\
         provider = \"{PROVIDER}\"\n\
         upstream = \"{MANTLE_UPSTREAM}\"\n\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n\n\
         [retry]\n\
         max_attempts = 1\n",
        key_ref = crate::test_secret::file_ref(&mantle_key()),
    );
    let config = parse_config(&text).expect("valid chat mantle test config");
    let cfg = OpenAiCompatConfig {
        mantle: Some(MantleAuth {
            region: BEDROCK_REGION.into(),
            creds: ResolvedCreds::Bearer { key: mantle_key() },
        }),
        ..OpenAiCompatConfig::new(PROVIDER, format!("{origin}/openai/v1"), "")
    };
    let mut router = check_every_request(Router::new(Arc::new(config)));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(OpenAiCompatProvider::new(cfg)),
            MANTLE_UPSTREAM,
        )),
    )]));
    router
}

/// A router whose one target is a real Bedrock Mantle Messages provider
/// dialing `origin`, checking every request. The config entry keeps its
/// `cloud` carrier, so the check names the Mantle lane.
fn anthropic_mantle_router(origin: &str) -> Router {
    use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider, MantleAuth};
    use routectl_providers::bedrock::auth::ResolvedCreds;
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [providers.{PROVIDER}]\n\
         format = \"anthropic-messages\"\n\
         cloud = {{ name = \"aws\", region = \"{BEDROCK_REGION}\" }}\n\
         credential = \"{key_ref}\"\n\
         auth = \"bearer\"\n\n\
         [models.{NICKNAME}]\n\
         provider = \"{PROVIDER}\"\n\
         upstream = \"{UPSTREAM}\"\n\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n\n\
         [retry]\n\
         max_attempts = 1\n",
        key_ref = crate::test_secret::file_ref(&mantle_key()),
    );
    let config = parse_config(&text).expect("valid anthropic mantle test config");
    let mut cfg = AnthropicApiConfig::new(PROVIDER, "");
    cfg.base_url = format!("{origin}/anthropic");
    cfg.mantle = Some(MantleAuth {
        region: BEDROCK_REGION.into(),
        creds: ResolvedCreds::Bearer { key: mantle_key() },
    });
    let mut router = check_every_request(Router::new(Arc::new(config)));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(AnthropicApiProvider::new(cfg)),
            UPSTREAM,
        )),
    )]));
    router
}

/// A router whose one target is a real ChatGPT-OAuth Responses provider
/// dialing `base`, checking every request. Built directly rather than
/// through the factory, which would resolve an installation id under the
/// real config folder.
fn responses_chatgpt_oauth_router(base: &str) -> Router {
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    let entry = ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
        .with_openai_responses_auth_kind(AuthKind::ChatgptOauth)
        .with_account_id_ref(crate::test_secret::file_ref("acct-synthetic"))
        .with_openai_responses_base_url(base);
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), entry)]),
        models: BTreeMap::from([(NICKNAME.to_string(), plain_model())]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    let mut cfg = OpenAiResponsesConfig::new_with_auth(
        PROVIDER,
        Arc::new(routectl_core::StaticToken::new("synthetic-bearer")),
    );
    cfg.account_id = Some("acct-synthetic".into());
    cfg.base_url = base.to_string();
    cfg.auth_kind = AuthKind::ChatgptOauth;
    cfg.persist_cookie_jar = false;
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let provider = OpenAiResponsesProvider::new_with_cookie_path_for_tests(
        cfg,
        cookies.path().join("chatgpt.json"),
    );
    let mut router = check_every_request(Router::new(Arc::new(config)));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(provider),
            UPSTREAM,
        )),
    )]));
    router
}

const fn check_every_request(router: Router) -> Router {
    router.with_wire_check_params(WireCheckParams::sampling_for_tests(u32::MAX, 1))
}

/// One finding the walk saw, with the case that produced it.
struct Seen {
    case: String,
    lane: &'static str,
    leg: Leg,
    path: String,
    class: &'static str,
}

fn findings_of(case: &str, snapshot: &WireCheckSnapshot) -> Vec<Seen> {
    snapshot
        .findings
        .iter()
        .filter(|f| f.class.is_some())
        .map(|f| Seen {
            case: case.to_string(),
            lane: f.lane.label(),
            leg: f.leg,
            path: f.path.as_str().to_string(),
            class: f.class.map_or("-", |c| c.label()),
        })
        .collect()
}

/// Checks that compared a document, clean or not; a budget or incomplete
/// outcome compared nothing.
fn compared_checks(snapshot: &WireCheckSnapshot) -> u64 {
    snapshot
        .checks
        .iter()
        .filter(|c| matches!(c.outcome, CheckOutcome::Clean | CheckOutcome::Loss))
        .map(|c| c.reading.count)
        .sum()
}

/// The undeclared findings of `case`, once every leg of it was compared.
pub(super) async fn undeclared(case: Case) -> Vec<String> {
    let walked = Box::pin(walk_all(vec![case])).await;
    assert!(walked.incomplete.is_empty(), "{:?}", walked.incomplete);
    walked.unexplained()
}

/// Send `case` through the ingress against its own mock upstream and return
/// what the check recorded, once the response is over.
async fn walk(case: Case) -> (Case, WireCheckSnapshot) {
    let (swap, _body) = serve(&case).await;
    let snapshot = settled_snapshot(&swap, case.legs().len()).await;
    (case, snapshot)
}

/// Send `case` through the ingress against its own mock upstream; return
/// the router it ran on and the body its client received.
pub(super) async fn serve(case: &Case) -> (Arc<arc_swap::ArcSwap<Router>>, Bytes) {
    let (swap, client, _upstream) = serve_recording(case).await;
    (swap, client)
}

/// [`serve`], also returning each body the upstream received, as sent.
pub(super) async fn serve_recording(
    case: &Case,
) -> (Arc<arc_swap::ArcSwap<Router>>, Bytes, Vec<Vec<u8>>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(case.upstream.clone())
        .mount(&server)
        .await;
    let router = router_for(case, &server.uri()).await;
    let router = match case.tap_drop {
        Some(pointer) => router.with_wire_tap_drop_for_tests(pointer),
        None => router,
    };
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test(Arc::clone(&swap));
    let body = Bytes::from(serde_json::to_vec(&case.body).expect("case body"));
    let headers = case.headers.clone();
    let resp = match case.ingress {
        Ingress::Anthropic => {
            ingress_handle(state, headers, None, Ok(body), AnthropicIngress).await
        }
        Ingress::Chat => ingress_handle(state, headers, None, Ok(body), OpenAiIngress).await,
        Ingress::Responses => {
            ingress_handle(state, headers, None, Ok(body), ResponsesIngress).await
        }
    };
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    assert!(
        status.is_success(),
        "{}: {status} {}",
        case.name,
        String::from_utf8_lossy(&bytes)
    );
    let sent = server.received_requests().await.expect("recorded requests");
    (swap, bytes, sent.into_iter().map(|r| r.body).collect())
}

/// The wire-check state once `legs` checks have recorded: a stream's
/// response leg records when its render task finishes, after the client
/// body ends.
async fn settled_snapshot(swap: &Arc<arc_swap::ArcSwap<Router>>, legs: usize) -> WireCheckSnapshot {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = swap.load().wire_check_snapshot();
        let checks: u64 = snapshot.checks.iter().map(|c| c.reading.count).sum();
        if checks >= legs as u64 || std::time::Instant::now() >= deadline {
            return snapshot;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

fn is_known(seen: &Seen) -> bool {
    KNOWN_UNDECLARED.iter().any(|k| k.matches(seen))
}

/// What one walk over `cases` saw: requests compared per (lane, leg), the
/// requests that did not compare every leg their lane compares, and every
/// finding.
struct Walked {
    counts: BTreeMap<(&'static str, &'static str), u64>,
    incomplete: Vec<String>,
    seen: Vec<Seen>,
}

impl Walked {
    fn total(&self) -> u64 {
        self.counts.values().sum()
    }

    fn unexplained(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter(|s| !is_known(s))
            .map(|s| {
                format!(
                    "{} {} {} {} ({})",
                    s.lane,
                    s.leg.label(),
                    s.path,
                    s.class,
                    s.case
                )
            })
            .collect()
    }
}

async fn walk_all(cases: Vec<Case>) -> Walked {
    let mut walked = Walked {
        counts: BTreeMap::new(),
        incomplete: Vec::new(),
        seen: Vec::new(),
    };
    for case in cases {
        let lane = case.lane();
        let (case, snapshot) = walk(case).await;
        if compared_checks(&snapshot) < case.legs().len() as u64 {
            let checks: Vec<(&str, u64)> = snapshot
                .checks
                .iter()
                .map(|c| (c.outcome.label(), c.reading.count))
                .collect();
            walked.incomplete.push(format!("{}: {checks:?}", case.name));
        }
        for leg in case.legs() {
            *walked.counts.entry((lane, leg.label())).or_insert(0) += 1;
        }
        walked.seen.extend(findings_of(&case.name, &snapshot));
    }
    walked
}

#[tokio::test]
async fn every_walked_request_is_clean_or_a_listed_known_loss_on_both_legs() {
    let cases: Vec<Case> = driver_cases()
        .into_iter()
        .chain(anthropic_cases())
        .chain(chat_cases())
        .chain(responses_cases())
        .chain(responses_carrier_cases())
        .chain(responses_mantle_cases())
        .chain(cross_dialect_responses_cases())
        .chain(bedrock_invoke_cases())
        .chain(bedrock_converse_cases())
        .collect();

    let walked = Box::pin(walk_all(cases)).await;

    for ((lane, leg), count) in &walked.counts {
        println!("zero-detection walked lane={lane} leg={leg} requests={count}");
    }
    assert!(walked.total() > 0, "the harness walked nothing");
    assert!(
        walked.incomplete.is_empty(),
        "every walked request must compare each leg its lane compares: {:#?}",
        walked.incomplete
    );
    let unexplained = walked.unexplained();
    for line in &unexplained {
        println!("zero-detection finding {line}");
    }
    let seen = &walked.seen;
    let matches = |k: &KnownUndeclared| seen.iter().any(|s| k.matches(s));
    for k in KNOWN_UNDECLARED.iter().filter(|k| matches(k)) {
        println!(
            "zero-detection known {} {} {}: {}",
            k.lane,
            k.leg.label(),
            k.path,
            k.reason
        );
    }
    let stale: Vec<&str> = KNOWN_UNDECLARED
        .iter()
        .filter(|k| !matches(k))
        .map(|k| k.path)
        .collect();
    assert!(
        stale.is_empty(),
        "listed known losses the walk no longer sees; remove them: {stale:?}"
    );
    assert!(
        unexplained.is_empty(),
        "undeclared findings: {unexplained:#?}"
    );
}

/// Positive control: the walk surfaces an unlisted, undeclared difference.
/// An upstream stream delta member the Chat stream render has no slot for
/// must come back as a response-leg finding, or a clean walk above proves
/// nothing.
#[tokio::test]
async fn the_walk_surfaces_an_undeclared_difference() {
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk",
               "created": 1_700_000_000_i64, "model": UPSTREAM,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let upstream = sse_response(sse(
        &[
            (
                None,
                chunk(
                    json!({"role": "assistant", "content": "ok", "unmodelled_member": 1}),
                    Value::Null,
                ),
            ),
            (None, chunk(json!({}), json!("stop"))),
        ],
        true,
    ));
    let probe = case(
        "control/unmodelled-upstream-member",
        Ingress::Chat,
        json!({"model": ALIAS, "stream": true,
               "messages": [{"role": "user", "content": "hi"}]}),
        upstream,
        chat_provider,
    );

    let walked = Box::pin(walk_all(vec![probe])).await;

    assert_eq!(walked.total(), 2, "one request, both legs");
    assert_eq!(
        walked.unexplained(),
        [format!(
            "{CHAT} response /choices/0/message/unmodelled_member missing \
             (control/unmodelled-upstream-member)"
        )]
    );
}

/// Positive control on the Responses lane: a carried member the deposited
/// egress body lost comes back as a request-leg finding at its own path, or
/// a clean walk of the carrier cases proves nothing.
#[tokio::test]
async fn the_walk_surfaces_a_lost_carried_member_on_the_responses_lane() {
    let probe = Case {
        tap_drop: Some("/input/0/content/0/annotations"),
        ..responses_carrier_cases().remove(0)
    };

    let walked = Box::pin(walk_all(vec![probe])).await;

    assert_eq!(walked.total(), 2, "one request, both legs");
    assert_eq!(
        walked.unexplained(),
        [format!(
            "{} request /input/0/content/0/annotations missing \
             (responses/message-and-part-members)",
            Ingress::Responses.lane()
        )]
    );
}

/// Positive control for the function_call and reasoning item members: a
/// member the deposited egress body lost on either item comes back as a
/// request-leg finding at that item's own path.
#[tokio::test]
async fn the_walk_surfaces_a_lost_function_call_or_reasoning_item_member() {
    for (pointer, kind) in [
        ("/input/2/id", "function_call"),
        ("/input/1/zz_reasoning_member", "reasoning"),
    ] {
        let probe = Case {
            tap_drop: Some(pointer),
            ..case(
                "responses/function-call-and-reasoning-item-members",
                Ingress::Responses,
                item_members_body(),
                responses_stream(),
                responses_provider,
            )
        };

        let walked = Box::pin(walk_all(vec![probe])).await;

        assert_eq!(walked.total(), 2, "{kind}: one request, both legs");
        assert_eq!(
            walked.unexplained(),
            [format!(
                "{} request {pointer} missing \
                 (responses/function-call-and-reasoning-item-members)",
                Ingress::Responses.lane()
            )],
            "{kind}"
        );
    }
}

/// Positive control for a tool output text item member: the member the
/// deposited egress body lost comes back as a request-leg finding at its own
/// path.
#[tokio::test]
async fn the_walk_surfaces_a_lost_tool_output_text_member() {
    let probe = Case {
        tap_drop: Some("/input/2/output/0/zz_item_future"),
        ..case(
            "responses/tool-output-text-member",
            Ingress::Responses,
            tool_output_text_member_body(),
            responses_stream(),
            responses_provider,
        )
    };

    let walked = Box::pin(walk_all(vec![probe])).await;

    assert_eq!(walked.total(), 2, "one request, both legs");
    assert_eq!(
        walked.unexplained(),
        [format!(
            "{} request /input/2/output/0/zz_item_future missing \
             (responses/tool-output-text-member)",
            Ingress::Responses.lane()
        )]
    );
}

/// Positive control for a function tool member: the member the deposited
/// egress body lost comes back as a request-leg finding at its own path, or
/// a clean walk of the tool-member cases proves nothing.
#[tokio::test]
async fn the_walk_surfaces_a_lost_function_tool_member() {
    let probe = Case {
        tap_drop: Some("/tools/0/future_member"),
        ..case(
            "responses/function-tool-member",
            Ingress::Responses,
            function_tool_member_body(),
            responses_stream(),
            responses_provider,
        )
    };

    let walked = Box::pin(walk_all(vec![probe])).await;

    assert_eq!(walked.total(), 2, "one request, both legs");
    assert_eq!(
        walked.unexplained(),
        [format!(
            "{} request /tools/0/future_member missing (responses/function-tool-member)",
            Ingress::Responses.lane()
        )]
    );
}

/// Positive control on each Bedrock lane: a member the deposited egress body
/// lost, which no declaration explains, comes back as a request-leg finding
/// on that lane, or a clean Bedrock walk above proves nothing.
#[tokio::test]
async fn the_walk_surfaces_an_undeclared_difference_on_each_bedrock_lane() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let probes = vec![
        Case {
            tap_drop: Some("/max_tokens"),
            ..bedrock_case(
                "control/invoke-lost-member",
                BedrockShape::Invoke,
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
                anthropic_complete(),
            )
        },
        Case {
            tap_drop: Some("/additionalModelRequestFields/context_management"),
            ..bedrock_case(
                "control/converse-lost-extra",
                BedrockShape::Converse,
                json!({"model": ALIAS, "max_tokens": 16, "messages": hi,
                       "context_management": {"edits": []}}),
                converse_complete(),
            )
        },
    ];

    let walked = Box::pin(walk_all(probes)).await;

    assert_eq!(
        walked.total(),
        3,
        "invoke on both legs, converse on its request leg"
    );
    assert_eq!(
        walked.unexplained(),
        [
            format!("{BEDROCK_INVOKE} request /max_tokens missing (control/invoke-lost-member)"),
            format!(
                "{BEDROCK_CONVERSE} request /context_management translation_unconsumed \
                 (control/converse-lost-extra)"
            ),
        ]
    );
}

/// A client of another dialect served by openai-responses never receives
/// the members only a Responses client can carry. Positive control: the
/// same upstream answer gives a Responses client both members.
#[tokio::test]
async fn only_a_responses_client_receives_responses_top_level_and_usage_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, members expected)
    let rows = [
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            false,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            false,
        ),
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            false,
        ),
        (
            "chat stream client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            true,
        ),
    ];
    for (row, ingress, body, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            responses_stream_with_unmodeled_members(),
            responses_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("\"usage\""), "{row}: usage rendered: {text}");
        assert_eq!(
            text.contains("service_tier"),
            expected,
            "{row}: top-level member: {text}"
        );
        assert_eq!(
            text.contains("\"x\""),
            expected,
            "{row}: usage member: {text}"
        );
    }
}

/// A client of another dialect served by openai-responses never receives
/// the output item members only a Responses client can carry. Positive
/// control: the same upstream answer gives a Responses client every member,
/// complete and streamed.
#[tokio::test]
async fn only_a_responses_client_receives_responses_output_item_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, members expected)
    let rows = [
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            false,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            false,
        ),
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            false,
        ),
        (
            "chat stream client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            true,
        ),
        (
            "responses stream client",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            true,
        ),
    ];
    for (row, ingress, body, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            responses_stream_with_item_members(),
            responses_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("call_1"), "{row}: call rendered: {text}");
        for member in ["final_answer", "turn-sentinel", "fc_1"] {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// A client of another dialect served by an Anthropic upstream never
/// receives the members a response content block carries. Positive
/// control: the same upstream answer gives an Anthropic client both.
#[tokio::test]
async fn only_an_anthropic_client_receives_response_content_block_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, members expected)
    let rows = [
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            false,
        ),
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            true,
        ),
    ];
    for (row, ingress, body, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            anthropic_complete_with_part_members(),
            anthropic_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(
            text.contains("toolu_1"),
            "{row}: tool call rendered: {text}"
        );
        assert_eq!(text.contains("caller"), expected, "{row}: caller: {text}");
        assert_eq!(
            text.contains("estimated_tokens"),
            expected,
            "{row}: estimated_tokens: {text}"
        );
    }
}

/// A text-only Anthropic answer whose block carries a member: an Anthropic
/// client gets the member on its block, and a client of another dialect
/// gets its usual single text and no member.
#[tokio::test]
async fn only_an_anthropic_client_receives_a_text_only_answer_block_member() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, pointer to the client's text content, text)
    let rows = [
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            "/content",
            json!([{"type": "text", "text": "o", "zz_block_future": {"k": "caf\u{e9}"}},
                   {"type": "text", "text": "k"}]),
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            "/choices/0/message/content",
            json!("ok"),
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            "/output/0/content",
            json!([{"type": "output_text", "text": "ok", "annotations": []}]),
        ),
    ];
    for (row, ingress, body, pointer, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            anthropic_complete_text_with_block_member(),
            anthropic_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let rendered: Value = serde_json::from_slice(&client).expect("json body");
        assert_eq!(
            rendered.pointer(pointer),
            Some(&expected),
            "{row}: {rendered}"
        );
        assert_eq!(
            rendered.to_string().contains("zz_block_future"),
            ingress == Ingress::Anthropic,
            "{row}: {rendered}"
        );
    }
}

#[tokio::test]
async fn only_a_chat_client_receives_chat_message_part_and_usage_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    // (row, ingress, request body, upstream, members expected)
    let rows = [
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            chat_complete_with_message_members(),
            false,
        ),
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            chat_stream_with_usage_members(),
            false,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_message_members(),
            true,
        ),
        (
            "chat stream client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            chat_stream_with_usage_members(),
            true,
        ),
    ];
    for (row, ingress, body, upstream, expected) in rows {
        // Arrange
        let streamed = body.get("stream").is_some();
        let probe = case(row, ingress, body, upstream, chat_provider);

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        let members: &[&str] = if streamed {
            &["sentinel_usage"]
        } else {
            &["sentinel_message", "sentinel_part"]
        };
        for member in members {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// A client of another dialect served by openai-compat never receives the
/// top-level and usage members of a complete Chat answer. Positive control:
/// the same upstream answer gives a Chat client both.
#[tokio::test]
async fn only_a_chat_client_receives_complete_chat_top_level_and_usage_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, members expected)
    let rows = [
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            false,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            true,
        ),
    ];
    for (row, ingress, body, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            chat_complete_with_top_level_and_usage_members(),
            chat_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("\"usage\""), "{row}: usage rendered: {text}");
        for member in ["sentinel_top", "sentinel_usage"] {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// A client of another dialect served by anthropic-api never receives the
/// top-level and usage members of a complete Anthropic answer. Positive
/// control: the same upstream answer gives an Anthropic client both.
#[tokio::test]
async fn only_an_anthropic_client_receives_complete_anthropic_top_level_and_usage_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, members expected)
    let rows = [
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            false,
        ),
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            true,
        ),
    ];
    for (row, ingress, body, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            anthropic_complete_with_top_level_and_usage_members(),
            anthropic_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("\"usage\""), "{row}: usage rendered: {text}");
        for member in ["sentinel_top", "sentinel_usage"] {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// The unmodeled stream row reaches an Anthropic client in upstream event
/// order, with each member on the event that carried it.
#[tokio::test]
async fn an_anthropic_stream_keeps_upstream_event_order_and_members() {
    // Arrange
    let hi = json!([{"role": "user", "content": "hi"}]);
    let probe = case(
        "anthropic/stream-unmodeled-members-order",
        Ingress::Anthropic,
        json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
        anthropic_stream_with_unmodeled_members(),
        anthropic_provider,
    );

    // Act
    let (_swap, client) = serve(&probe).await;

    // Assert
    let upstream: Vec<String> = anthropic_unmodeled_frames()
        .iter()
        .filter_map(|(name, _)| name.map(str::to_owned))
        .collect();
    assert_eq!(event_names(&client), upstream);
    let text = String::from_utf8_lossy(&client);
    for member in [
        "cntr_1",
        "applied_edits",
        "caller_delta",
        "stop_details",
        "caf\u{e9}",
    ] {
        assert!(text.contains(member), "{member}: {text}");
    }
}

/// A client of another dialect served by an Anthropic upstream never sees
/// the stream's unmodeled members or events. Positive control: the
/// Anthropic client gets them.
#[tokio::test]
async fn only_an_anthropic_client_receives_unmodeled_stream_members_and_events() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, members expected)
    let rows = [
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            false,
        ),
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            true,
        ),
    ];
    for (row, ingress, body, expected) in rows {
        // Arrange
        let probe = case(
            row,
            ingress,
            body,
            anthropic_stream_with_unmodeled_members(),
            anthropic_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(
            text.contains("toolu_1"),
            "{row}: tool call rendered: {text}"
        );
        for member in [
            "cntr_1",
            "stop_details",
            "caller_delta",
            "diagnostics",
            "usage_note",
        ] {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// A client of another dialect served by Bedrock Invoke never sees the
/// reply members only an Anthropic client can carry, and gets the same
/// text and usage. Positive control: an Anthropic client gets every planted
/// member, streamed and complete.
#[tokio::test]
async fn only_an_anthropic_client_receives_invoke_reply_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    // (row, ingress, request body, upstream, members planted, members expected)
    let rows = [
        (
            "chat stream client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            invoke_stream_of(&anthropic_frames_with_reply_members()),
            &INVOKE_REPLY_MEMBERS[..],
            false,
        ),
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            invoke_stream_of(&anthropic_frames_with_reply_members()),
            &INVOKE_REPLY_MEMBERS[..],
            true,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            anthropic_complete_with_top_level_and_usage_members(),
            &["sentinel_top", "sentinel_usage"][..],
            false,
        ),
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            anthropic_complete_with_top_level_and_usage_members(),
            &["sentinel_top", "sentinel_usage"][..],
            true,
        ),
    ];
    for (row, ingress, body, upstream, members, expected) in rows {
        // Arrange
        let probe = bedrock_case(row, BedrockShape::Invoke, body, upstream);
        let probe = Case { ingress, ..probe };

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("\"ok\""), "{row}: text rendered: {text}");
        let (input, output) = match ingress {
            Ingress::Chat => ("\"prompt_tokens\":3", "\"completion_tokens\":1"),
            _ => ("\"input_tokens\":3", "\"output_tokens\":1"),
        };
        assert!(text.contains(input), "{row}: input usage: {text}");
        assert!(text.contains(output), "{row}: output usage: {text}");
        for member in members {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// An Anthropic stream client gets the opening usage members on its
/// `message_start.message.usage`, on the direct API and on Bedrock Invoke.
/// Control: a Chat client served by the same upstream gets none of them.
#[tokio::test]
async fn only_an_anthropic_stream_client_receives_the_opening_usage_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let anthropic_body = json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi});
    // (row, probe, members expected)
    let rows = [
        (
            "anthropic-api anthropic client",
            case(
                "anthropic-api anthropic client",
                Ingress::Anthropic,
                anthropic_body.clone(),
                anthropic_stream_with_opening_usage_members(),
                anthropic_provider,
            ),
            true,
        ),
        (
            "bedrock-invoke anthropic client",
            bedrock_case(
                "bedrock-invoke anthropic client",
                BedrockShape::Invoke,
                anthropic_body,
                invoke_stream_of(&anthropic_frames_with_opening_usage_members()),
            ),
            true,
        ),
        (
            "anthropic-api chat client",
            case(
                "anthropic-api chat client",
                Ingress::Chat,
                json!({"model": ALIAS, "stream": true,
                       "stream_options": {"include_usage": true}, "messages": hi}),
                anthropic_stream_with_opening_usage_members(),
                anthropic_provider,
            ),
            false,
        ),
    ];
    for (row, probe, expected) in rows {
        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("\"ok\""), "{row}: text rendered: {text}");
        if expected {
            let start = event_payloads(&client)
                .into_iter()
                .find(|p| p["type"] == "message_start")
                .expect("message_start");
            let usage = &start["message"]["usage"];
            for (member, value) in OPENING_USAGE_MEMBERS {
                assert_eq!(usage[member], value, "{row}: {member}: {usage}");
            }
            assert_eq!(usage["input_tokens"], 3, "{row}: {usage}");
        } else {
            for (member, _) in OPENING_USAGE_MEMBERS {
                assert!(!text.contains(member), "{row}: {member}: {text}");
            }
        }
    }
}

/// The `usage` object a client got: the complete body's, or the last one
/// a stream carried.
fn client_usage(body: &[u8], streamed: bool) -> Value {
    if streamed {
        return event_payloads(body)
            .into_iter()
            .filter_map(|payload| payload.get("usage").filter(|u| !u.is_null()).cloned())
            .next_back()
            .unwrap_or(Value::Null);
    }
    serde_json::from_slice::<Value>(body).expect("complete body")["usage"].clone()
}

/// A Chat client gets every vendor usage detail member the upstream sent,
/// exactly as sent, on the complete and the streamed answer, beside the
/// typed counts lifted from them.
#[tokio::test]
async fn a_chat_client_gets_the_vendor_usage_detail_members_as_sent() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let rows = [
        (
            "complete",
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_vendor_detail_usage(),
            false,
        ),
        (
            "stream",
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            chat_stream_with_vendor_detail_usage(),
            true,
        ),
    ];
    for (row, body, upstream, streamed) in rows {
        // Arrange
        let probe = case(row, Ingress::Chat, body, upstream, chat_provider);

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let usage = client_usage(&client, streamed);
        let sent = vendor_detail_usage();
        for member in VENDOR_DETAIL_MEMBERS {
            assert_eq!(usage[member], sent[member], "{row}: {member}: {usage}");
        }
        assert_eq!(usage["cache_read_input_tokens"], 60, "{row}: {usage}");
        assert_eq!(usage["cache_creation_input_tokens"], 12, "{row}: {usage}");
    }
}

/// A client of another dialect served by openai-compat never sees the
/// vendor usage detail members, streamed or complete, and gets the typed
/// counts lifted from them. Positive control: a Chat client gets them.
#[tokio::test]
async fn only_a_chat_client_receives_the_vendor_usage_detail_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, upstream, streamed, members expected)
    let rows = [
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            chat_complete_with_vendor_detail_usage(),
            false,
            false,
        ),
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            chat_stream_with_vendor_detail_usage(),
            true,
            false,
        ),
        (
            "responses client",
            Ingress::Responses,
            json!({"model": ALIAS, "input": input}),
            chat_complete_with_vendor_detail_usage(),
            false,
            false,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_vendor_detail_usage(),
            false,
            true,
        ),
    ];
    for (row, ingress, body, upstream, streamed, expected) in rows {
        // Arrange
        let probe = case(row, ingress, body, upstream, chat_provider);

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        for member in [
            "prompt_cache_hit_tokens",
            "prompt_cache_miss_tokens",
            "audio_tokens",
            "video_tokens",
            "accepted_prediction_tokens",
        ] {
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
        if ingress == Ingress::Anthropic {
            let usage = if streamed {
                event_payloads(&client)
                    .into_iter()
                    .find(|p| p["type"] == "message_delta")
                    .map(|p| p["usage"].clone())
                    .expect("closing usage")
            } else {
                serde_json::from_slice::<Value>(&client).expect("body")["usage"].clone()
            };
            assert_eq!(usage["cache_read_input_tokens"], 60, "{row}: {usage}");
            assert_eq!(usage["output_tokens"], 20, "{row}: {usage}");
        }
    }
}

/// A Chat client served by an Anthropic upstream gets the thinking and
/// cache-write counts in the Chat details objects, streamed and complete.
#[tokio::test]
async fn a_chat_client_on_an_anthropic_lane_gets_the_nested_reasoning_and_cache_write_counts() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    // (row, request body, upstream, streamed)
    let rows = [
        (
            "complete",
            json!({"model": ALIAS, "messages": hi}),
            anthropic_complete_with_thinking_and_cache_write(),
            false,
        ),
        (
            "stream",
            json!({"model": ALIAS, "stream": true,
                   "stream_options": {"include_usage": true}, "messages": hi}),
            anthropic_stream_with_thinking_and_cache_write(),
            true,
        ),
    ];
    for (row, body, upstream, streamed) in rows {
        // Arrange
        let probe = case(row, Ingress::Chat, body, upstream, anthropic_provider);

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let usage = client_usage(&client, streamed);
        assert_eq!(
            usage["completion_tokens_details"]["reasoning_tokens"], 7,
            "{row}: {usage}"
        );
        assert_eq!(
            usage["prompt_tokens_details"]["cache_write_tokens"], 12,
            "{row}: {usage}"
        );
        assert_eq!(
            usage["prompt_tokens_details"]["cached_tokens"], 5,
            "{row}: {usage}"
        );
    }
}

/// A Responses stream client gets one summary part per vendor part, its
/// deltas all at that part's `summary_index`, and the item's closing body
/// lists the parts whole.
#[tokio::test]
async fn a_responses_stream_client_gets_one_summary_part_per_vendor_part() {
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    for mantle in [false, true] {
        // Arrange
        let mut probe = case(
            "multi-delta summary",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            responses_stream_with_multi_delta_summary(),
            responses_provider,
        );
        if mantle {
            probe.egress = Egress::ResponsesMantle;
        }

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let payloads = event_payloads(&client);
        let part = |kind: &str, index: u64, text: &str| (kind.to_owned(), index, text.to_owned());
        let lifecycle = |index: u64, deltas: &[&str]| {
            let whole = deltas.concat();
            let mut expected = vec![part("part.added", index, "")];
            expected.extend(deltas.iter().map(|d| part("text.delta", index, d)));
            expected.push(part("text.done", index, &whole));
            expected.push(part("part.done", index, &whole));
            expected
        };
        let mut expected = lifecycle(0, &["plan ", "the ", "work"]);
        expected.extend(lifecycle(1, &["then ", "check"]));
        assert_eq!(summary_part_events(&payloads), expected, "mantle={mantle}");
        let done = payloads
            .iter()
            .find(|p| p["type"] == "response.output_item.done" && p["item"]["type"] == "reasoning")
            .expect("reasoning item done");
        assert_eq!(
            done["item"]["summary"],
            json!([{"type": "summary_text", "text": "plan the work"},
                   {"type": "summary_text", "text": "then check"}]),
            "mantle={mantle}"
        );
    }
}

/// The reasoning summary events of a Responses stream, in order, each as
/// its type less the `response.reasoning_summary_` prefix, its
/// `summary_index` and its text: the delta, the done text, or the part's.
fn summary_part_events(payloads: &[Value]) -> Vec<(String, u64, String)> {
    payloads
        .iter()
        .filter_map(|p| {
            let kind = p["type"]
                .as_str()?
                .strip_prefix("response.reasoning_summary_")?;
            let text = p["delta"]
                .as_str()
                .or_else(|| p["text"].as_str())
                .or_else(|| p["part"]["text"].as_str())?;
            Some((
                kind.to_owned(),
                p["summary_index"].as_u64()?,
                text.to_owned(),
            ))
        })
        .collect()
}

/// A Responses stream client served by an Anthropic upstream that thinks
/// gets the signed thinking block as one whole reasoning item before the
/// answer: added, one summary part (added, delta, text done, part done),
/// done, and the completed body holds the same item.
#[tokio::test]
async fn a_responses_stream_client_on_an_anthropic_lane_gets_the_thinking_as_a_reasoning_item() {
    // Arrange
    let probe = case(
        "responses client",
        Ingress::Responses,
        json!({"model": ALIAS, "stream": true, "input": "hi"}),
        anthropic_stream_with_thinking_estimates(THINKING_SHOWN),
        anthropic_provider,
    );

    // Act
    let (_swap, client) = serve(&probe).await;

    // Assert
    let payloads = event_payloads(&client);
    let sequence: Vec<(String, Option<u64>)> = payloads
        .iter()
        .map(|p| {
            (
                p["type"].as_str().unwrap_or_default().to_owned(),
                p["output_index"].as_u64(),
            )
        })
        .filter(|(kind, _)| kind.starts_with("response.output_") || kind.contains("reasoning"))
        .collect();
    let at = |kind: &str, index: u64| (kind.to_owned(), Some(index));
    assert_eq!(
        sequence,
        vec![
            at("response.output_item.added", 0),
            at("response.reasoning_summary_part.added", 0),
            at("response.reasoning_summary_text.delta", 0),
            at("response.reasoning_summary_text.done", 0),
            at("response.reasoning_summary_part.done", 0),
            at("response.output_item.done", 0),
            at("response.output_item.added", 1),
            at("response.output_text.delta", 1),
            at("response.output_text.done", 1),
            at("response.output_item.done", 1),
        ]
    );
    assert_eq!(
        summary_part_events(&payloads),
        vec![
            ("part.added".to_owned(), 0, String::new()),
            ("text.delta".to_owned(), 0, "plan the work".to_owned()),
            ("text.done".to_owned(), 0, "plan the work".to_owned()),
            ("part.done".to_owned(), 0, "plan the work".to_owned()),
        ]
    );
    let done = payloads
        .iter()
        .find(|p| p["type"] == "response.output_item.done")
        .expect("reasoning item done");
    let completed = payloads
        .iter()
        .find(|p| p["type"] == "response.completed")
        .expect("completed");
    assert_eq!(completed["response"]["output"][0], done["item"]);
    assert_eq!(
        done["item"]["encrypted_content"],
        routectl_core::reasoning_envelope::wrap("anthropic-claude-v1", None, "sig")
    );
    let text: String = payloads
        .iter()
        .filter(|p| p["type"] == "response.output_text.delta")
        .filter_map(|p| p["delta"].as_str())
        .collect();
    assert_eq!(text, "ok", "the answer itself still streams");
}

/// A complete Responses answer with two summary parts renders both, whole.
#[tokio::test]
async fn a_complete_responses_answer_renders_each_summary_part() {
    // Arrange
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    let probe = case(
        "complete",
        Ingress::Responses,
        json!({"model": ALIAS, "input": input}),
        responses_stream_with_multi_delta_summary(),
        responses_provider,
    );

    // Act
    let (_swap, client) = serve(&probe).await;

    // Assert
    let body: Value = serde_json::from_slice(&client).expect("body");
    let reasoning = body["output"]
        .as_array()
        .expect("output")
        .iter()
        .find(|o| o["type"] == "reasoning")
        .cloned()
        .expect("reasoning item");
    assert_eq!(
        reasoning["summary"],
        json!([{"type": "summary_text", "text": "plan the work"},
               {"type": "summary_text", "text": "then check"}])
    );
}

/// The thinking blocks an Anthropic client gets for a Responses answer:
/// the text of each, in order.
fn thinking_blocks(client: &[u8], streamed: bool) -> Vec<String> {
    if !streamed {
        let body: Value = serde_json::from_slice(client).expect("body");
        return body["content"]
            .as_array()
            .expect("content")
            .iter()
            .filter(|b| b["type"] == "thinking")
            .map(|b| b["thinking"].as_str().unwrap_or_default().to_owned())
            .collect();
    }
    let mut blocks: Vec<(u64, String)> = Vec::new();
    for p in event_payloads(client) {
        let index = p["index"].as_u64();
        match p["type"].as_str() {
            Some("content_block_start") if p["content_block"]["type"] == "thinking" => {
                blocks.push((index.unwrap_or(0), String::new()));
            }
            Some("content_block_delta") if p["delta"]["type"] == "thinking_delta" => {
                if let Some(block) = blocks.iter_mut().find(|(i, _)| Some(*i) == index) {
                    block
                        .1
                        .push_str(p["delta"]["thinking"].as_str().unwrap_or_default());
                }
            }
            _ => {}
        }
    }
    blocks.into_iter().map(|(_, text)| text).collect()
}

/// An Anthropic client served by a Responses upstream gets one thinking
/// block per summary part, streamed as it does complete.
#[tokio::test]
async fn an_anthropic_client_on_a_responses_lane_gets_one_thinking_block_per_summary_part() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    for streamed in [false, true] {
        // Arrange
        let mut body = json!({"model": ALIAS, "max_tokens": 16, "messages": hi});
        if streamed {
            body["stream"] = json!(true);
        }
        let probe = case(
            "anthropic client",
            Ingress::Anthropic,
            body,
            responses_stream_with_multi_delta_summary(),
            responses_provider,
        );

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        assert_eq!(
            thinking_blocks(&client, streamed),
            ["plan the work", "then check"],
            "streamed={streamed}"
        );
    }
}

/// The `data:` payloads of an SSE body, in order.
pub(super) fn event_payloads(body: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(body)
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str(data).ok())
        .collect()
}

/// A Responses stream client gets the upstream's unknown event in place,
/// re-stamped to the item the render synthesized for the call it names,
/// and every event's `sequence_number` stays dense and monotonic.
#[tokio::test]
async fn a_responses_stream_carries_an_unknown_event_with_dense_sequence_numbers() {
    // Arrange
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    let probe = case(
        "responses/unknown-event-order",
        Ingress::Responses,
        json!({"model": ALIAS, "stream": true, "input": input}),
        responses_stream_with_unknown_event(),
        responses_provider,
    );

    // Act
    let (_swap, client) = serve(&probe).await;

    // Assert
    let payloads = event_payloads(&client);
    let sequence: Vec<u64> = payloads
        .iter()
        .map(|p| p["sequence_number"].as_u64().expect("sequence_number"))
        .collect();
    let dense: Vec<u64> = (0..sequence.len() as u64).collect();
    assert_eq!(sequence, dense, "{payloads:#?}");
    let notes: Vec<&Value> = payloads
        .iter()
        .filter(|p| p["type"] == UNKNOWN_EVENT)
        .collect();
    assert_eq!(notes.len(), 1, "{payloads:#?}");
    let first_call = payloads
        .iter()
        .find(|p| {
            p["type"] == "response.output_item.added" && p["item"]["call_id"] == "call_fixture_1"
        })
        .expect("first call added");
    assert_eq!(notes[0]["output_index"], first_call["output_index"]);
    assert_eq!(notes[0]["item_id"], "fc_fixture_1");
    assert_eq!(notes[0]["note"], "caf\u{e9}");
    let position = |pred: &dyn Fn(&Value) -> bool| payloads.iter().position(pred).expect("event");
    let note_at = position(&|p| p["type"] == UNKNOWN_EVENT);
    let first_call_added = position(&|p| {
        p["type"] == "response.output_item.added" && p["item"]["call_id"] == "call_fixture_1"
    });
    let second_call_added = position(&|p| {
        p["type"] == "response.output_item.added" && p["item"]["call_id"] == "call_fixture_2"
    });
    assert!(
        first_call_added < note_at && note_at < second_call_added,
        "{payloads:#?}"
    );
}

/// A mock upstream answer.
type Upstream = fn() -> ResponseTemplate;

/// A client of another dialect served by openai-responses never receives
/// an unknown stream event, a streamed top-level member or a reasoning
/// item member. Positive control: a Responses stream client gets all three.
#[tokio::test]
async fn only_a_responses_client_receives_unknown_events_and_streamed_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    // (row, ingress, request body, carried expected)
    let rows = [
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            false,
        ),
        (
            "chat stream client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            false,
        ),
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            false,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            false,
        ),
        (
            "responses stream client",
            Ingress::Responses,
            json!({"model": ALIAS, "stream": true, "input": input}),
            true,
        ),
    ];
    // (upstream, member that must reach a Responses client only)
    let answers: [(Upstream, &str); 3] = [
        (responses_stream_with_unknown_event, UNKNOWN_EVENT),
        (responses_stream_with_unmodeled_members, "service_tier"),
        (responses_stream_with_reasoning_members, "turn-sentinel"),
    ];
    for (upstream, member) in answers {
        for (row, ingress, body, expected) in rows.clone() {
            // Arrange
            let probe = case(row, ingress, body, upstream(), responses_provider);

            // Act
            let (_swap, client) = serve(&probe).await;

            // Assert
            let text = String::from_utf8_lossy(&client);
            assert_eq!(text.contains(member), expected, "{row}: {member}: {text}");
        }
    }
}

/// The values of the Chat chunk members on the chunks and choices a client
/// got, streamed or complete: (member name, every value seen, in order).
fn chat_members_seen(body: &[u8], streamed: bool) -> Vec<(&'static str, Vec<Value>)> {
    let nodes: Vec<Value> = if streamed {
        event_payloads(body)
    } else {
        vec![serde_json::from_slice(body).expect("complete body")]
    };
    let top = CHAT_CHUNK_MEMBERS.iter().map(|(name, _)| {
        let values = nodes.iter().filter_map(|n| n.get(*name).cloned()).collect();
        (*name, values)
    });
    let choice = std::iter::once({
        let values = nodes
            .iter()
            .filter_map(|n| {
                n.get("choices")?
                    .get(0)?
                    .get(NATIVE_FINISH_REASON.0)
                    .cloned()
            })
            .collect();
        (NATIVE_FINISH_REASON.0, values)
    });
    top.chain(choice).collect()
}

/// A Chat client gets the host's chunk members and the choice's
/// `native_finish_reason` as the host sent them, on the direct and the
/// Mantle surface, streamed and complete.
#[tokio::test]
async fn a_chat_client_gets_the_chunk_and_choice_members_as_sent() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    // (row, egress, request body, upstream, streamed)
    let rows = [
        (
            "direct stream",
            Egress::Entry(chat_provider),
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream_with_chunk_members(),
            true,
        ),
        (
            "mantle stream",
            Egress::ChatMantle,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream_with_chunk_members(),
            true,
        ),
        (
            "direct complete",
            Egress::Entry(chat_provider),
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_choice_members(),
            false,
        ),
        (
            "mantle complete",
            Egress::ChatMantle,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_choice_members(),
            false,
        ),
    ];
    for (row, egress, body, upstream, streamed) in rows {
        // Arrange
        let probe = Case {
            egress,
            ..case(row, Ingress::Chat, body, upstream, chat_provider)
        };

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let chunks = if streamed { 2 } else { 1 };
        let expected: Vec<(&str, Vec<Value>)> = CHAT_CHUNK_MEMBERS
            .iter()
            .map(|(name, value)| (*name, vec![json!(value); chunks]))
            .chain([(NATIVE_FINISH_REASON.0, vec![json!(NATIVE_FINISH_REASON.1)])])
            .collect();
        assert_eq!(
            chat_members_seen(&client, streamed),
            expected,
            "{row}: {}",
            String::from_utf8_lossy(&client)
        );
    }
}

/// A client of another dialect served by openai-compat never receives the
/// Chat chunk or choice members, streamed or complete, and still gets the
/// answer. Positive control: a Chat client gets every one.
#[tokio::test]
async fn only_a_chat_client_receives_the_chunk_and_choice_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    // (row, ingress, request body, upstream, members expected)
    let rows = [
        (
            "anthropic stream client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
            chat_stream_with_chunk_members(),
            false,
        ),
        (
            "anthropic client",
            Ingress::Anthropic,
            json!({"model": ALIAS, "max_tokens": 16, "messages": hi}),
            chat_complete_with_choice_members(),
            false,
        ),
        (
            "chat stream client",
            Ingress::Chat,
            json!({"model": ALIAS, "stream": true, "messages": hi}),
            chat_stream_with_chunk_members(),
            true,
        ),
        (
            "chat client",
            Ingress::Chat,
            json!({"model": ALIAS, "messages": hi}),
            chat_complete_with_choice_members(),
            true,
        ),
    ];
    for (row, ingress, body, upstream, expected) in rows {
        // Arrange
        let probe = case(row, ingress, body, upstream, chat_provider);

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(text.contains("ok"), "{row}: the answer rendered: {text}");
        for (_, value) in CHAT_CHUNK_MEMBERS.iter().chain([&NATIVE_FINISH_REASON]) {
            assert_eq!(text.contains(value), expected, "{row}: {value}: {text}");
        }
    }
}

/// A long run of empty reasoning chunks, each carrying the host's
/// `provider`, ahead of the answer: the stream commits and the Chat client
/// gets the answer with the member on its chunks.
#[tokio::test]
async fn a_chat_stream_of_empty_reasoning_chunks_carrying_members_commits_and_renders() {
    // Arrange
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk",
               "created": 1_700_000_000_i64, "model": UPSTREAM, "provider": "zd-provider",
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let mut frames = vec![(None, chunk(json!({"role": "assistant"}), Value::Null))];
    frames.extend(
        std::iter::repeat_with(|| (None, chunk(json!({"reasoning": ""}), Value::Null))).take(20),
    );
    frames.push((None, chunk(json!({"content": "ok"}), Value::Null)));
    frames.push((None, chunk(json!({}), json!("stop"))));
    let probe = case(
        "chat/empty-reasoning-run-with-members",
        Ingress::Chat,
        json!({"model": ALIAS, "stream": true,
               "messages": [{"role": "user", "content": "hi"}]}),
        sse_response(sse(&frames, true)),
        chat_provider,
    );

    // Act
    let (_swap, client) = serve(&probe).await;

    // Assert
    let payloads = event_payloads(&client);
    let text: String = payloads
        .iter()
        .filter_map(|p| p["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(text, "ok", "{}", String::from_utf8_lossy(&client));
    assert!(
        payloads.len() >= 3 && payloads.iter().all(|p| p["provider"] == "zd-provider"),
        "every chunk carries the member: {payloads:?}"
    );
}

/// The thinking blocks an Anthropic stream client got: each block's
/// `thinking_delta` payloads, in order.
fn thinking_block_deltas(client: &[u8]) -> Vec<Vec<Value>> {
    let mut blocks: Vec<(u64, Vec<Value>)> = Vec::new();
    for p in event_payloads(client) {
        let index = p["index"].as_u64().unwrap_or(0);
        match p["type"].as_str() {
            Some("content_block_start") if p["content_block"]["type"] == "thinking" => {
                blocks.push((index, Vec::new()));
            }
            Some("content_block_delta") if p["delta"]["type"] == "thinking_delta" => {
                if let Some(block) = blocks.iter_mut().find(|(i, _)| *i == index) {
                    block.1.push(p["delta"].clone());
                }
            }
            _ => {}
        }
    }
    blocks.into_iter().map(|(_, deltas)| deltas).collect()
}

/// Several thinking frames reach an Anthropic stream client as one thinking
/// block whose one `thinking_delta` carries the frames' summed
/// `estimated_tokens`, on the direct API, on Bedrock Mantle and on Bedrock
/// Invoke, with the thinking shown or omitted.
#[tokio::test]
async fn an_anthropic_stream_client_gets_one_thinking_delta_with_the_estimate_summed() {
    let body = json!({"model": ALIAS, "max_tokens": 16, "stream": true,
                      "messages": [{"role": "user", "content": "hi"}]});
    for (texts, thinking) in [(THINKING_OMITTED, ""), (THINKING_SHOWN, "plan the work")] {
        let direct = case(
            "anthropic-api",
            Ingress::Anthropic,
            body.clone(),
            anthropic_stream_with_thinking_estimates(texts),
            anthropic_provider,
        );
        let rows = [
            Case {
                name: "anthropic-mantle".into(),
                egress: Egress::AnthropicMantle,
                upstream: anthropic_stream_with_thinking_estimates(texts),
                ..case(
                    "",
                    Ingress::Anthropic,
                    body.clone(),
                    anthropic_complete(),
                    anthropic_provider,
                )
            },
            bedrock_case(
                "bedrock-invoke",
                BedrockShape::Invoke,
                body.clone(),
                invoke_stream_of(&anthropic_frames_with_thinking_estimates(texts)),
            ),
            direct,
        ];
        for probe in rows {
            // Act
            let (_swap, client) = serve(&probe).await;

            // Assert
            assert_eq!(
                thinking_block_deltas(&client),
                [[json!({"type": "thinking_delta", "thinking": thinking,
                         "estimated_tokens": THINKING_ESTIMATE_SUM, "display": "omitted"})]],
                "{} {thinking:?}: {}",
                probe.name,
                String::from_utf8_lossy(&client)
            );
        }
    }
}

/// A Chat client on the same lane gets the thinking as reasoning and no
/// `estimated_tokens`; an Anthropic client on the same upstream does.
#[tokio::test]
async fn only_an_anthropic_client_receives_the_thinking_delta_members() {
    let hi = json!([{"role": "user", "content": "hi"}]);
    let rows = [
        (
            case(
                "anthropic client",
                Ingress::Anthropic,
                json!({"model": ALIAS, "max_tokens": 16, "stream": true, "messages": hi}),
                anthropic_stream_with_thinking_estimates(THINKING_SHOWN),
                anthropic_provider,
            ),
            true,
        ),
        (
            case(
                "chat client",
                Ingress::Chat,
                json!({"model": ALIAS, "stream": true, "messages": hi}),
                anthropic_stream_with_thinking_estimates(THINKING_SHOWN),
                anthropic_provider,
            ),
            false,
        ),
    ];
    for (probe, expected) in rows {
        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(
            text.contains("\"ok\""),
            "{}: text rendered: {text}",
            probe.name
        );
        assert!(
            text.contains("plan "),
            "{}: thinking rendered: {text}",
            probe.name
        );
        assert_eq!(
            text.contains("estimated_tokens"),
            expected,
            "{}: {text}",
            probe.name
        );
    }
}

/// Each `output_text` part a Responses client got, with its item id: the
/// completed body's for a complete answer, and for a stream the
/// `output_item.done` items' and the `response.completed` body's, which must
/// agree.
fn client_output_text_parts(client: &[u8], streamed: bool) -> Vec<(Value, Value)> {
    let parts_of = |output: &Value| -> Vec<(Value, Value)> {
        output
            .as_array()
            .expect("output array")
            .iter()
            .filter(|item| item["type"] == "message")
            .map(|item| (item["id"].clone(), item["content"][0].clone()))
            .collect()
    };
    if !streamed {
        let body: Value = serde_json::from_slice(client).expect("complete body");
        return parts_of(&body["output"]);
    }
    let payloads = event_payloads(client);
    let done: Vec<Value> = payloads
        .iter()
        .filter(|p| p["type"] == "response.output_item.done" && p["item"]["type"] == "message")
        .map(|p| p["item"].clone())
        .collect();
    let completed = payloads
        .iter()
        .find(|p| p["type"] == "response.completed")
        .expect("response.completed");
    let from_done = parts_of(&Value::Array(done));
    assert_eq!(
        from_done,
        parts_of(&completed["response"]["output"]),
        "item done and completed body agree"
    );
    let part_done: Vec<Value> = payloads
        .iter()
        .filter(|p| p["type"] == "response.content_part.done")
        .map(|p| p["part"].clone())
        .collect();
    let item_parts: Vec<Value> = from_done.iter().map(|(_, part)| part.clone()).collect();
    assert_eq!(part_done, item_parts, "content_part.done matches the item");
    from_done
}

/// A Responses client gets each output_text part's logprobs as the vendor
/// sent them, complete and streamed, on the direct API and on Bedrock
/// Mantle.
#[tokio::test]
async fn a_responses_client_gets_the_output_text_logprobs() {
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    for (mantle, streamed) in [(false, false), (false, true), (true, false), (true, true)] {
        // Arrange
        let mut body = json!({"model": ALIAS, "input": input});
        if streamed {
            body["stream"] = json!(true);
        }
        let mut probe = case(
            "output-text logprobs",
            Ingress::Responses,
            body,
            responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
            responses_provider,
        );
        if mantle {
            probe.egress = Egress::ResponsesMantle;
        }

        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        assert_eq!(
            client_output_text_parts(&client, streamed),
            [(json!("m1"), output_text_with_logprobs("ok", -1))],
            "mantle={mantle} streamed={streamed}"
        );
    }
}

/// Two message items each keep their own text and logprobs, whole and
/// streamed, whatever their ids: none, the same one, an empty one, or two
/// distinct ones.
#[tokio::test]
async fn each_message_item_keeps_its_own_output_text_logprobs() {
    let input = json!([{"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "hi"}]}]);
    let (m1, m2, none) = (json!("m1"), json!("m2"), Value::Null);
    // (row, the two item ids, the ids the client gets them under)
    let rows = [
        ("distinct ids", [Some("m1"), Some("m2")], [&m1, &m2]),
        ("first without an id", [None, Some("m2")], [&none, &m2]),
        ("no ids", [None, None], [&none, &none]),
        ("duplicate id", [Some("m1"), Some("m1")], [&m1, &m1]),
        ("empty ids", [Some(""), Some("")], [&none, &none]),
    ];
    for (row, ids, client_ids) in rows {
        let items = [(ids[0], "a", -1), (ids[1], "b", -2)];
        for streamed in [true, false] {
            // Arrange
            let mut body = json!({"model": ALIAS, "input": input});
            if streamed {
                body["stream"] = json!(true);
            }
            let probe = case(
                "two message items",
                Ingress::Responses,
                body,
                responses_stream_with_output_text_logprobs(&items),
                responses_provider,
            );

            // Act
            let (_swap, client) = serve(&probe).await;

            // Assert
            let expected = [
                (client_ids[0].clone(), output_text_with_logprobs("a", -1)),
                (client_ids[1].clone(), output_text_with_logprobs("b", -2)),
            ];
            assert_eq!(
                client_output_text_parts(&client, streamed),
                expected,
                "{row} streamed={streamed}"
            );
        }
    }
}

/// A Chat client on a Responses lane gets the answer and no output_text
/// part member; a Responses client on the same upstream does.
#[tokio::test]
async fn only_a_responses_client_receives_the_output_text_part_members() {
    let rows = [
        (
            case(
                "chat client, complete",
                Ingress::Chat,
                json!({"model": ALIAS, "messages": [{"role": "user", "content": "hi"}]}),
                responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
                responses_provider,
            ),
            false,
        ),
        (
            case(
                "chat client, stream",
                Ingress::Chat,
                json!({"model": ALIAS, "stream": true,
                       "messages": [{"role": "user", "content": "hi"}]}),
                responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
                responses_provider,
            ),
            false,
        ),
        (
            case(
                "responses client",
                Ingress::Responses,
                json!({"model": ALIAS, "input": [{"type": "message", "role": "user",
                       "content": [{"type": "input_text", "text": "hi"}]}]}),
                responses_stream_with_output_text_logprobs(&ONE_ITEM_WITH_LOGPROBS),
                responses_provider,
            ),
            true,
        ),
    ];
    for (probe, expected) in rows {
        // Act
        let (_swap, client) = serve(&probe).await;

        // Assert
        let text = String::from_utf8_lossy(&client);
        assert!(
            text.contains("ok"),
            "{}: answer rendered: {text}",
            probe.name
        );
        assert_eq!(
            text.contains(LOGPROB_TOKEN),
            expected,
            "{}: {text}",
            probe.name
        );
    }
}

/// The router's automatic terminal marker on Claude Code's trailing-system
/// shape over Bedrock Invoke: Invoke lowers it onto the user turn's last
/// block, never the system turn, and the router's add and the lowering are
/// both declared, so the request check finds nothing. The walked row of the
/// same shape compares both legs without the recording layer.
#[tokio::test]
async fn the_automatic_marker_lands_before_a_trailing_system_turn_on_invoke() {
    use super::system_turn_placement_e2e_tests::{EditRecording, recorded};
    use routectl_core::wire_check::{EditKind, EditSite};
    // Arrange
    let client = claude_code_trailing_system_turn(None);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(anthropic_complete())
        .mount(&server)
        .await;
    let mut edits = None;
    let router = bedrock_router_wrapped(
        BedrockShape::Invoke,
        BEDROCK_MODEL_ID,
        &server.uri(),
        |provider| {
            let (wrapped, recorded) = EditRecording::wrap(provider);
            edits = Some(recorded);
            wrapped
        },
    )
    .await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test(Arc::clone(&swap));
    let body = Bytes::from(serde_json::to_vec(&client).expect("client body"));

    // Act
    let resp = ingress_handle(state, json_headers(), None, Ok(body), AnthropicIngress).await;
    let status = resp.status();
    let snapshot = settled_snapshot(&swap, 1).await;

    // Assert
    assert!(status.is_success(), "{status}");
    let received = server.received_requests().await.expect("recording on");
    assert_eq!(received.len(), 1);
    let wire: Value = serde_json::from_slice(&received[0].body).expect("upstream body is JSON");
    assert_eq!(
        wire["messages"],
        json!([
            {"role": "user", "content": [
                {"type": "text", "text": "context"},
                {"type": "text", "text": "fix the test",
                 "cache_control": {"type": "ephemeral", "ttl": "5m"}}]},
            client["messages"][1].clone(),
        ]),
        "{wire}"
    );
    let marker_edits: Vec<(EditSite, String, EditKind)> =
        recorded(&edits.expect("the provider was wrapped"))
            .into_iter()
            .filter(|(site, _, _)| {
                matches!(
                    site,
                    EditSite::CachePlacement | EditSite::CacheMarkerLowering
                )
            })
            .collect();
    assert_eq!(
        marker_edits,
        [
            (
                EditSite::CachePlacement,
                "/cache_control".to_string(),
                EditKind::Add
            ),
            (
                EditSite::CacheMarkerLowering,
                "/cache_control".to_string(),
                EditKind::Remove
            ),
            (
                EditSite::CacheMarkerLowering,
                "/messages/0/content/1/cache_control".to_string(),
                EditKind::Add,
            ),
        ]
    );
    assert!(compared_checks(&snapshot) >= 1, "{:?}", snapshot.checks);
    let seen: Vec<Seen> = findings_of("automatic marker", &snapshot)
        .into_iter()
        .filter(|s| s.leg == Leg::Request)
        .collect();
    assert!(
        seen.is_empty(),
        "{:?}",
        seen.iter().map(|s| (&s.path, s.class)).collect::<Vec<_>>()
    );
}

#[cfg(unix)]
#[test]
fn the_router_helpers_keep_off_an_overriding_cookie_file() {
    use routectl_testkit::cookie_probe::{CookieFileProbe, in_child_with_cookie_override};
    in_child_with_cookie_override(
        module_path!(),
        "the_router_helpers_keep_off_an_overriding_cookie_file",
        |over, _| {
            crate::test_child::single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let case = Case {
                    name: "cookie probe".into(),
                    ingress: Ingress::Responses,
                    headers: HeaderMap::new(),
                    body: json!({"model": ALIAS, "input": "hi"}),
                    upstream: ResponseTemplate::new(200),
                    egress: Egress::Entry(responses_provider),
                    model: plain_model,
                    tap_drop: None,
                };

                // Act
                let built = router_for(&case, "https://example.invalid").await;
                let direct = responses_chatgpt_oauth_router("https://example.invalid");
                let settle = crate::test_child::COOKIE_PROBE_SETTLE;
                let read_at_build = probe.was_read_within(settle);
                drop((built, direct));
                crate::test_child::drain_blocking_pool().await;

                // Assert
                assert!(!read_at_build, "the override must not be read");
                assert!(
                    !probe.was_replaced_within(settle),
                    "the override must not be replaced"
                );
            });
        },
    );
}
