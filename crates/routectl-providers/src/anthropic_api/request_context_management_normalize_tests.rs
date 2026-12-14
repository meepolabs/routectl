use super::*;
use crate::anthropic_api::context_management::{
    CLEAR_THINKING_EDIT_TYPE, ThinkingCache, snapshot_to_cache,
};
use routectl_core::{ChatRequest, Message, MessageContent, ReasoningConfig, Role};
use serde_json::json;
use std::num::NonZeroUsize;
use std::sync::{Arc, RwLock};

fn simple_req() -> ChatRequest {
    ChatRequest {
        model: "claude-sonnet-4".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

fn req_with_cm_extras() -> ChatRequest {
    ChatRequest {
        provider_extras: Some(json!({
            "context_management": {
                "edits": [{"type": CLEAR_THINKING_EDIT_TYPE, "keep": "all"}]
            }
        })),
        ..simple_req()
    }
}

fn req_with_tool_use_history_and_cm() -> ChatRequest {
    // Build a request whose messages contain an assistant turn with
    // tool_calls so translate_messages produces an AnthropicMessage
    // with a ToolUse block -- required for apply_clear_thinking_edit
    // to find qualifying messages.
    ChatRequest {
        model: "claude-sonnet-4".into(),
        max_tokens: Some(4096),
        reasoning: Some(ReasoningConfig {
            enabled: Some(true),
            max_tokens: Some(2048),
            effort: None,
            exclude: None,
        }),
        messages: vec![
            Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("use the calc tool".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text("calling calc".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: Some(vec![json!({
                    "id": "toolu_t1",
                    "type": "function",
                    "function": {"name": "calc", "arguments": "{}"}
                })]),
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("42".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("toolu_t1".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        provider_extras: Some(json!({
            "context_management": {
                "edits": [{"type": CLEAR_THINKING_EDIT_TYPE, "keep": "all"}]
            }
        })),
        ..Default::default()
    }
}

fn small_cache(cap: usize) -> RwLock<ThinkingCache> {
    RwLock::new(lru::LruCache::new(NonZeroUsize::new(cap).expect("cap > 0")))
}

/// Adaptive variant of `req_with_tool_use_history_and_cm`: same
/// tool_use history + context_management edits, but with an
/// `effort` set so the adaptive path produces an
/// `output_config.effort` when no cache miss strips its thinking. Used
/// to prove a cache miss leaves no composed `output_config.effort`
/// behind, not merely that it is absent-by-default.
fn req_with_tool_use_history_and_cm_adaptive() -> ChatRequest {
    let mut req = req_with_tool_use_history_and_cm();
    req.reasoning = Some(ReasoningConfig {
        enabled: Some(true),
        max_tokens: None,
        effort: Some("high".into()),
        exclude: None,
    });
    req
}

/// When context_management=true, the `context_management` body key
/// (which came from provider_extras) must be stripped before returning.
/// Non-Anthropic upstreams reject unknown top-level body keys.
#[test]
fn normalize_strips_context_management_body_key_when_flag_true() {
    let req = req_with_cm_extras();
    let body =
        normalize("test", &req, true, None, false, true, false).expect("normalize must succeed");
    assert!(
        body.get("context_management").is_none(),
        "context_management body key must be stripped when flag=true; got: {body}"
    );
}

/// When context_management=false, the `context_management` body key
/// must be forwarded verbatim to the upstream (e.g. real Anthropic).
#[test]
fn normalize_keeps_context_management_body_key_when_flag_false() {
    let req = req_with_cm_extras();
    let body =
        normalize("test", &req, false, None, false, true, false).expect("normalize must succeed");
    assert!(
        body.get("context_management").is_some(),
        "context_management body key must survive when flag=false; got: {body}"
    );
}

/// The anthropic-api egress strips the Claude Code billing/attribution
/// system block unconditionally in normalize -- it runs for ALL
/// anthropic-api requests, including those routed to a third-party
/// host (e.g. a `/anthropic`-compatible upstream), so the client
/// fingerprint never reaches a non-Anthropic party. The retained
/// system blocks are forwarded in order.
#[test]
fn normalize_strips_billing_system_block() {
    use routectl_core::{SystemBlock, SystemContent};
    let mut req = simple_req();
    req.system = Some(SystemContent::Blocks(vec![
        SystemBlock {
            kind: "text".into(),
            text: "x-anthropic-billing-header: v=1; fp=secret".into(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        },
        SystemBlock {
            kind: "text".into(),
            text: "you are helpful".into(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        },
    ]));
    let body =
        normalize("test", &req, false, None, false, true, false).expect("normalize must succeed");
    let sys = body["system"].as_array().expect("system survives as array");
    assert_eq!(
        sys.len(),
        1,
        "billing block must be stripped, leaving only the prompt block; got: {body}"
    );
    assert_eq!(sys[0]["text"], "you are helpful");
}

/// A pure-billing `Text` system collapses to absent: the whole string
/// is the fingerprint-bearing block, so the `system` key is dropped.
#[test]
fn normalize_drops_pure_billing_text_system() {
    use routectl_core::SystemContent;
    let mut req = simple_req();
    req.system = Some(SystemContent::Text(
        "x-anthropic-billing-header: v=1; fp=secret".into(),
    ));
    let body =
        normalize("test", &req, false, None, false, true, false).expect("normalize must succeed");
    assert!(
        body.get("system").is_none() || body["system"].is_null(),
        "pure-billing Text system must collapse to absent; got: {body}"
    );
}

/// Legacy-path defense-in-depth: when `req.system` is None, the billing
/// block carried in a `Role::System` message must still be stripped
/// before it is lifted into the Anthropic `system`. The HTTP ingress
/// always lands system in `req.system` (covered above); this pins the
/// direct-caller / legacy gap so the Claude Code fingerprint never
/// reaches a third-party anthropic-api host via the lift fallback.
#[test]
fn normalize_strips_billing_from_legacy_system_message() {
    use routectl_core::Role;
    let mut req = simple_req();
    // req.system stays None: force the lift_legacy_system_stripped fallback.
    req.system = None;
    req.messages = vec![
        Message {
            refusal: None,
            role: Role::System,
            content: MessageContent::Text("x-anthropic-billing-header: v=1; fp=secret".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        },
        Message {
            refusal: None,
            role: Role::System,
            content: MessageContent::Text("you are helpful".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        },
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        },
    ]
    .into();
    let body =
        normalize("test", &req, false, None, false, true, false).expect("normalize must succeed");
    let sys = body
        .get("system")
        .and_then(|s| s.as_str())
        .expect("legacy lift produces a flat-text system");
    assert!(
        !sys.contains("x-anthropic-billing-header:"),
        "billing block must be stripped from the lifted legacy system; got: {sys:?}"
    );
    assert!(
        sys.contains("you are helpful"),
        "the non-billing system prompt must survive the strip; got: {sys:?}"
    );
}

/// A `Role::System` message whose ONLY content is the billing block
/// must collapse to an absent `system` on the legacy lift path -- the
/// fingerprint is the whole prompt, so nothing lands upstream.
#[test]
fn normalize_drops_pure_billing_legacy_system_message() {
    use routectl_core::Role;
    let mut req = simple_req();
    req.system = None;
    req.messages = vec![
        Message {
            refusal: None,
            role: Role::System,
            content: MessageContent::Text("x-anthropic-billing-header: v=1; fp=secret".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        },
        Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        },
    ]
    .into();
    let body =
        normalize("test", &req, false, None, false, true, false).expect("normalize must succeed");
    assert!(
        body.get("system").is_none() || body["system"].is_null(),
        "a pure-billing legacy system must collapse to absent; got: {body}"
    );
}

/// Soft-fail: when context_management=true and the thinking cache has
/// no entry for the qualifying tool_use id (cold-start or TTL eviction),
/// the `thinking` key must be stripped from the outgoing body so the
/// upstream (which does not honour the beta) does not 400.
#[test]
fn normalize_soft_fail_strips_thinking_on_cache_miss() {
    let req = req_with_tool_use_history_and_cm();
    let cache = Arc::new(small_cache(8)); // nothing seeded
    let body = normalize("test", &req, true, Some(&cache), false, true, false)
        .expect("normalize must succeed even on cache miss");
    assert!(
        body.get("thinking").is_none(),
        "thinking must be stripped on cache miss; got: {body}"
    );
}

/// Ordering invariant (cache-miss soft-fail path): thinking is composed
/// -- forcing `temperature=1.0` and dropping `top_p` -- and then the
/// cache-miss soft-fail strips `thinking` from the body. Sampling params
/// must be recomputed from the SOURCE request once thinking is gone:
/// emitted `temperature == req.temperature`, and `top_p` follows the
/// else-branch (absent while temperature is present). Pins the ordering
/// so a future strip pass added without revisiting sampling regresses
/// this test rather than silently shipping the forced 1.0.
#[test]
fn normalize_recomputes_sampling_after_cache_miss_thinking_strip() {
    let mut req = req_with_tool_use_history_and_cm();
    req.temperature = Some(0.2);
    req.top_p = Some(0.9); // caller sent both; temperature wins per else-branch
    let cache = Arc::new(small_cache(8)); // nothing seeded -> cache miss
    let body = normalize("test", &req, true, Some(&cache), false, true, false)
        .expect("normalize must succeed even on cache miss");
    assert!(
        body.get("thinking").is_none(),
        "thinking must be stripped on cache miss; got: {body}"
    );
    assert_eq!(
        body.get("temperature").and_then(Value::as_f64),
        Some(0.2),
        "temperature must revert to the caller's value once thinking is stripped; got: {body}"
    );
    assert!(
        body.get("top_p").is_none(),
        "top_p must follow the else-branch (absent while temperature present); got: {body}"
    );
}

/// tool_use id: the `thinking` key must remain in the outgoing body.
#[test]
fn normalize_no_soft_fail_when_cache_hits() {
    let req = req_with_tool_use_history_and_cm();
    let cache = seeded_cache();
    let body = normalize("test", &req, true, Some(&cache), false, true, false)
        .expect("normalize must succeed with cache hit");
    assert!(
        body.get("thinking").is_some(),
        "thinking must NOT be stripped when cache has an entry; got: {body}"
    );
}

/// The client's own `output_config.effort` ships as sent when a cache miss
/// strips the thinking beside it.
#[test]
fn normalize_keeps_the_client_effort_on_cache_miss() {
    let mut req = req_with_tool_use_history_and_cm_adaptive();
    let mut extras = req.provider_extras.take().expect("cm extras");
    extras["output_config"] = json!({"effort": "xhigh"});
    req.provider_extras = Some(extras);
    let cache = Arc::new(small_cache(8)); // nothing seeded -> cache miss
    let body = normalize("test", &req, true, Some(&cache), false, true, false)
        .expect("normalize must succeed even on cache miss");
    assert!(body.get("thinking").is_none(), "{body}");
    assert_eq!(body["output_config"]["effort"], "xhigh", "{body}");
}

/// A cache holding a thinking snapshot for the tool_use id in
/// `req_with_tool_use_history_and_cm`.
fn seeded_cache() -> Arc<RwLock<ThinkingCache>> {
    let cache = Arc::new(small_cache(8));
    snapshot_to_cache(
        &cache,
        "test",
        "toolu_t1",
        vec![routectl_core::ReasoningDetail {
            kind: routectl_core::ReasoningDetailKind::Text,
            id: Some("rd-1".into()),
            format: Some(super::super::ANTHROPIC_FORMAT.to_string()),
            index: Some(0),
            payload: json!({"text": "my reasoning", "signature": "sig"}),
        }],
        super::super::context_management::DEFAULT_MAX_THINKING_ENTRY_BYTES,
        super::super::context_management::THINKING_CACHE_TTL,
        "test",
    );
    cache
}

// ---------------------------------------------------------------------------
// What the emulation declares to the wire check, and what it counts.
// ---------------------------------------------------------------------------

/// `req` on an admitted tap, assembled with the emulation on: the body and
/// every declared edit.
fn tapped_assembly(
    mut req: ChatRequest,
    cache: Option<&RwLock<ThinkingCache>>,
) -> (Value, Vec<routectl_core::wire_check::DeclaredEdit>) {
    use routectl_core::wire_check::{Leg, WireTap};

    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let body =
        normalize("test", &req, true, cache, false, true, false).expect("normalize must succeed");
    (body, tap.take_request().edits(Leg::Request).to_vec())
}

/// The Fidelity findings of a client body holding `client_member` at its
/// top-level `key` against the assembled body.
fn member_findings(
    key: &str,
    client_member: &Value,
    body: &Value,
    edits: &[routectl_core::wire_check::DeclaredEdit],
) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, diff};

    let client = json!({ key: client_member });
    let sent = body
        .get(key)
        .map_or_else(|| json!({}), |value| json!({ key: value }));
    diff(&client, &sent, LaneClass::Fidelity, edits)
        .findings
        .iter()
        .map(|finding| finding.path.as_str().to_string())
        .collect()
}

fn emulation_edits(edits: &[routectl_core::wire_check::DeclaredEdit]) -> Vec<(EditKindOf, String)> {
    edits
        .iter()
        .filter(|edit| {
            edit.site() == routectl_core::wire_check::EditSite::ContextManagementEmulation
        })
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

type EditKindOf = routectl_core::wire_check::EditKind;

#[test]
fn a_context_management_of_implemented_edits_is_declared_removed() {
    let rows: [(&str, Value, Vec<&str>); 3] = [
        (
            "clear_thinking only",
            json!({"edits": [{"type": CLEAR_THINKING_EDIT_TYPE, "keep": "all"}]}),
            vec![],
        ),
        (
            "an unimplemented edit beside clear_thinking",
            json!({"edits": [
                {"type": CLEAR_THINKING_EDIT_TYPE, "keep": "all"},
                {"type": "clear_tool_uses_20250919"},
            ]}),
            vec!["/context_management"],
        ),
        (
            "an unimplemented edit alone",
            json!({"edits": [{"type": "clear_tool_uses_20250919"}]}),
            vec!["/context_management"],
        ),
    ];
    for (name, client, expected_findings) in rows {
        let mut req = simple_req();
        req.provider_extras = Some(json!({"context_management": client}));

        let (body, edits) = tapped_assembly(req, None);

        assert!(body.get("context_management").is_none(), "{name}: {body}");
        let declared = emulation_edits(&edits)
            .contains(&(EditKindOf::Remove, "/context_management".to_string()));
        assert_eq!(declared, expected_findings.is_empty(), "{name}: {edits:?}");
        assert_eq!(
            member_findings("context_management", &client, &body, &edits),
            expected_findings,
            "{name}"
        );
    }
}

#[test]
fn a_context_management_forwarded_with_the_emulation_off_declares_nothing() {
    use routectl_core::wire_check::{Leg, WireTap};

    let mut req = req_with_cm_extras();
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());

    let body = normalize("test", &req, false, None, false, true, false).expect("normalize");

    assert!(body.get("context_management").is_some(), "{body}");
    assert!(emulation_edits(tap.take_request().edits(Leg::Request)).is_empty());
}

fn thinking_withheld_count() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| {
            e.lane == super::super::LANE && e.drop_class == "context_management_thinking_withheld"
        })
        .map_or(0, |e| e.drop_count)
}

/// The thinking a cache miss withholds is a change the client notices: the
/// turn runs without thinking. It counts once per request and is declared
/// at `/thinking`; a cache hit ships thinking, counts nothing and declares
/// nothing.
#[test]
fn a_context_management_cache_miss_counts_once_and_declares_the_thinking_removed() {
    let client_thinking = json!({"type": "enabled", "budget_tokens": 2048});

    let before = thinking_withheld_count();
    let missed = Arc::new(small_cache(8));
    let (miss_body, miss_edits) =
        tapped_assembly(req_with_tool_use_history_and_cm(), Some(&missed));
    let after_miss = thinking_withheld_count();
    let (hit_body, hit_edits) =
        tapped_assembly(req_with_tool_use_history_and_cm(), Some(&seeded_cache()));
    let after_hit = thinking_withheld_count();

    assert!(miss_body.get("thinking").is_none(), "{miss_body}");
    assert_eq!(after_miss - before, 1);
    assert!(
        emulation_edits(&miss_edits).contains(&(EditKindOf::Remove, "/thinking".to_string())),
        "{miss_edits:?}"
    );
    assert!(
        member_findings("thinking", &client_thinking, &miss_body, &miss_edits).is_empty(),
        "the declared removal clears the client's thinking"
    );
    assert!(hit_body.get("thinking").is_some(), "{hit_body}");
    assert_eq!(after_hit - after_miss, 0, "a cache hit counts nothing");
    assert!(
        !emulation_edits(&hit_edits)
            .iter()
            .any(|(_, path)| path == "/thinking"),
        "{hit_edits:?}"
    );
}

/// Positive control: the same removal with the declaration taken out is
/// reported, so the clearing above is the declaration's doing.
#[test]
fn a_withheld_thinking_without_its_declaration_is_reported() {
    let client_thinking = json!({"type": "enabled", "budget_tokens": 2048});
    let missed = Arc::new(small_cache(8));
    let (body, mut edits) = tapped_assembly(req_with_tool_use_history_and_cm(), Some(&missed));

    edits.retain(|edit| edit.path() != "/thinking");

    assert_eq!(
        member_findings("thinking", &client_thinking, &body, &edits),
        vec!["/thinking"]
    );
}

/// A background probe still withholds thinking on a miss but leaves the
/// counter alone.
#[test]
fn a_background_probe_cache_miss_counts_nothing() {
    let mut req = req_with_tool_use_history_and_cm();
    req.routectl_internal.background_probe = true;
    let missed = Arc::new(small_cache(8));

    let before = thinking_withheld_count();
    let (body, _) = tapped_assembly(req, Some(&missed));

    assert!(body.get("thinking").is_none(), "{body}");
    assert_eq!(thinking_withheld_count() - before, 0);
}
