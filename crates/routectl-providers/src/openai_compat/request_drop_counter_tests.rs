// Translation-drop telemetry for the canonical fields and extras entries the
// openai-compat request path keeps off the wire. Each counted site has one
// SINGLE-SOURCE case: its request carries only that site's input, so deleting
// that site's record reds exactly the case its marker names. Every case also
// asserts the claimed drop is absent from the serialized body.
//
// `include!`d into the `tests` module of `request.rs`; imports live there.

fn compat_drop_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == super::super::LANE && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

fn compat_policy_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_policy_action_snapshot()
        .into_iter()
        .find(|e| e.lane == super::super::LANE && e.policy_class == class)
        .map_or(0, |e| e.action_count)
}

/// The rendered lenient wire body plus the delta `read` saw across it.
fn wire_and_delta(
    req: &ChatRequest,
    payload_extras: Option<&serde_json::Value>,
    read: impl Fn() -> u64,
) -> (String, u64) {
    let before = read();
    let body = normalize(
        "test",
        req,
        ReasoningDialect::Passthrough,
        HistoryReasoning::Auto,
        payload_extras,
    )
    .expect("lenient normalize must succeed");
    let after = read();
    (
        serde_json::to_string(&body).expect("body renders"),
        after - before,
    )
}

/// The rendered lenient wire body, asserting the lane ran and counted
/// nothing under `class`.
fn wire_uncounted(
    req: &ChatRequest,
    payload_extras: Option<&serde_json::Value>,
    class: &'static str,
) -> String {
    crate::translation_drop_metrics::assert_lane_ran_uncounted(super::super::LANE, class, || {
        wire_and_delta(req, payload_extras, || 0).0
    })
}

fn user_parts_message(parts: Vec<ContentPart>) -> Message {
    Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Parts(parts),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

// ---------------------------------------------------------------------------
// cache_control_unsupported: four sites, one class, one case per site.
// ---------------------------------------------------------------------------

#[test]
fn a_top_level_cache_control_is_absent_from_the_openai_compat_wire_and_counted() {
    // Arrange
    let mut req = simple_req("m");
    req.cache_control = Some(routectl_core::CacheControl::ephemeral_5m());

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("cache_control_unsupported")
    });

    // Assert
    assert!(!rendered.contains("cache_control"), "{rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn a_system_block_cache_control_is_absent_from_the_openai_compat_wire_and_counted() {
    // Arrange
    let mut req = simple_req("m");
    req.system = Some(marked_system());

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("cache_control_unsupported")
    });

    // Assert
    assert!(!rendered.contains("cache_control"), "{rendered}");
    assert!(
        rendered.contains("be helpful"),
        "the system text survives: {rendered}"
    );
    assert_eq!(delta, 1);
}

#[test]
fn a_tool_cache_control_is_absent_from_the_openai_compat_wire_and_counted() {
    // Arrange
    let mut req = simple_req("m");
    req.tools = Some(vec![marked_tool()]);

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("cache_control_unsupported")
    });

    // Assert
    assert!(!rendered.contains("cache_control"), "{rendered}");
    assert!(rendered.contains("calc"), "the tool survives: {rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn a_chat_tool_cache_control_is_absent_from_the_openai_compat_wire_and_counted_once() {
    // Arrange -- two marked Chat tools in one same-dialect request.
    let mut req = simple_req("m");
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
    req.tools = Some(
        serde_json::from_value(serde_json::json!([
            {"type": "function", "function": {"name": "a"}, "cache_control": {"type": "ephemeral"}},
            {"type": "function", "function": {"name": "b"}, "cache_control": {"type": "ephemeral"}}
        ]))
        .expect("Chat tools parse"),
    );

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("cache_control_unsupported")
    });

    // Assert
    assert!(!rendered.contains("cache_control"), "{rendered}");
    assert!(rendered.contains("\"b\""), "the tools survive: {rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn a_freeform_tool_cache_control_is_absent_from_the_openai_compat_wire_and_counted() {
    for (marker, expected) in [
        (serde_json::json!({"type": "ephemeral"}), 1),
        (serde_json::Value::Null, 0),
    ] {
        // Arrange
        let mut req = simple_req("m");
        req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
        req.tools = Some(
            serde_json::from_value(serde_json::json!([
                {"type": "custom", "custom": {"name": "free"}, "cache_control": marker}
            ]))
            .expect("a Chat freeform tool parses"),
        );

        // Act
        let (rendered, delta) = wire_and_delta(&req, None, || {
            compat_drop_count("cache_control_unsupported")
        });

        // Assert
        assert!(!rendered.contains("ephemeral"), "{rendered}");
        assert!(
            rendered.contains("\"free\""),
            "the tool survives: {rendered}"
        );
        assert_eq!(delta, expected, "{marker}");
    }
}

#[test]
fn a_removed_tool_cache_marker_logs_a_freeform_tool_by_index_only() {
    // Arrange
    let mut req = simple_req("m");
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
    let marker = serde_json::json!({"type": "ephemeral"});
    req.tools = Some(
        serde_json::from_value(serde_json::json!([
            {"type": "function", "function": {"name": "lookup"}, "cache_control": marker},
            {"type": "custom", "custom": {"name": "private_name"}, "cache_control": marker}
        ]))
        .expect("the tools parse"),
    );

    // Act
    let events = routectl_testkit::capture_events(|| {
        wire_and_delta(&req, None, || 0);
    });

    // Assert
    let logged: Vec<_> = events
        .iter()
        .filter(|e| e.message.contains("tool cache_control dropped"))
        .map(|e| (e.field("tool"), e.field("tool_index")))
        .collect();
    assert_eq!(logged, [(Some("lookup"), None), (None, Some("1"))]);
    assert!(
        !format!("{events:?}").contains("private_name"),
        "{events:?}"
    );
}

#[test]
fn a_message_part_cache_control_is_absent_from_the_openai_compat_wire_and_counted() {
    // Arrange
    let mut req = simple_req("m");
    push_msg(
        &mut req,
        user_parts_message(vec![marked_text_part("cache me")]),
    );

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("cache_control_unsupported")
    });

    // Assert
    assert!(!rendered.contains("cache_control"), "{rendered}");
    assert!(
        rendered.contains("cache me"),
        "the part text survives: {rendered}"
    );
    assert_eq!(delta, 1);
}

#[test]
fn breakpoints_on_every_surface_of_one_request_count_one_drop() {
    // Arrange -- all four surfaces at once: one request, one drop event.
    let mut req = simple_req("m");
    req.cache_control = Some(routectl_core::CacheControl::ephemeral_5m());
    req.system = Some(marked_system());
    req.tools = Some(vec![marked_tool()]);
    push_msg(
        &mut req,
        user_parts_message(vec![marked_text_part("a"), marked_text_part("b")]),
    );

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("cache_control_unsupported")
    });

    // Assert
    assert!(!rendered.contains("cache_control"), "{rendered}");
    assert_eq!(delta, 1, "the count is per request, not per breakpoint");
}

fn tool_block(fields: serde_json::Value) -> ContentPart {
    ContentPart::Other {
        type_tag: fields["type"].as_str().unwrap().into(),
        cache_control: None,
        extras: fields.as_object().unwrap().clone(),
    }
}

fn lenient_messages(req: &ChatRequest, name: &str) -> Vec<serde_json::Value> {
    let body = normalize(
        "test",
        req,
        ReasoningDialect::Passthrough,
        HistoryReasoning::Auto,
        None,
    )
    .unwrap_or_else(|e| panic!("{name}: the transcript must forward, got {e}"));
    body["messages"].as_array().unwrap().clone()
}

/// A `tool_use` block's `id` and `name` ride verbatim into the built body,
/// absent or not a string included: nothing on this egress reads them
/// after the lift, so only the upstream can object.
#[test]
fn tool_use_blocks_with_absent_or_non_string_id_or_name_reach_the_openai_compat_body() {
    let rows = [
        (
            "absent id",
            json!({"type": "tool_use", "name": "f", "input": {}}),
            json!({"type": "function", "function": {"name": "f", "arguments": "{}"}}),
        ),
        (
            "non-string id",
            json!({"type": "tool_use", "id": 7, "name": "f", "input": {}}),
            json!({"id": 7, "type": "function", "function": {"name": "f", "arguments": "{}"}}),
        ),
        (
            "absent name",
            json!({"type": "tool_use", "id": "t1", "input": {}}),
            json!({"id": "t1", "type": "function", "function": {"arguments": "{}"}}),
        ),
        (
            "non-string name",
            json!({"type": "tool_use", "id": "t1", "name": ["n"], "input": {}}),
            json!({"id": "t1", "type": "function", "function": {"name": ["n"], "arguments": "{}"}}),
        ),
    ];
    for (name, block, expected) in rows {
        // Arrange
        let mut req = simple_req("m");
        push_msg(
            &mut req,
            Message {
                role: Role::Assistant,
                ..user_parts_message(vec![tool_block(block)])
            },
        );

        // Act
        let messages = lenient_messages(&req, name);

        // Assert
        assert_eq!(messages[1]["tool_calls"], json!([expected]), "{name}");
    }
}

/// A `tool_result` block's `tool_use_id` rides verbatim as the tool
/// message's `tool_call_id`, absent or not a string included.
#[test]
fn tool_result_blocks_with_absent_or_non_string_id_reach_the_openai_compat_body() {
    let rows = [
        (
            "absent id",
            json!({"type": "tool_result", "content": "a"}),
            json!({"role": "tool", "content": "a"}),
        ),
        (
            "non-string id",
            json!({"type": "tool_result", "tool_use_id": 7, "content": "a"}),
            json!({"role": "tool", "tool_call_id": 7, "content": "a"}),
        ),
    ];
    for (name, block, expected) in rows {
        // Arrange
        let mut req = simple_req("m");
        push_msg(&mut req, user_parts_message(vec![tool_block(block)]));

        // Act
        let messages = lenient_messages(&req, name);

        // Assert
        assert_eq!(messages[1], expected, "{name}");
    }
}

// ---------------------------------------------------------------------------
// The remaining classes, one site each.
// ---------------------------------------------------------------------------

#[test]
fn anthropic_beta_flags_are_absent_from_the_openai_compat_wire_and_counted() {
    // Arrange -- two flags, one request, one drop event.
    let mut req = simple_req("m");
    req.anthropic_beta = vec!["zz-beta-one-2099".into(), "zz-beta-two-2099".into()];

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_drop_count("anthropic_beta_unsupported")
    });

    // Assert
    assert!(!rendered.contains("anthropic_beta"), "{rendered}");
    assert!(!rendered.contains("zz-beta"), "{rendered}");
    assert_eq!(delta, 1);
}

fn with_provenance(mut req: ChatRequest, provenance: RequestProvenance) -> ChatRequest {
    req.routectl_internal.provenance = provenance;
    req
}

#[test]
fn an_anthropic_ingress_metadata_object_is_absent_from_the_openai_compat_wire_and_counted_once() {
    // Arrange -- the identity block alone, as the Anthropic ingress sweeps it.
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"metadata": {"user_id": "zz-user-tell"}}));
    let req = with_provenance(req, RequestProvenance::AnthropicIngress);
    let foreign_before = compat_drop_count("foreign_dialect_extra");

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_policy_count("client_fingerprint_stripped")
    });

    // Assert -- one class, once: the fingerprint withhold, never also foreign.
    assert!(!rendered.contains("zz-user-tell"), "{rendered}");
    assert_eq!(delta, 1);
    assert_eq!(compat_drop_count("foreign_dialect_extra"), foreign_before);
}

#[test]
fn a_chat_ingress_metadata_object_forwards_to_the_openai_compat_wire() {
    // Arrange -- `metadata` is a Chat Completions field when a Chat client
    // sends it.
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"metadata": {"tag": "zz-chat-meta"}}));
    let req = with_provenance(req, RequestProvenance::OpenaiIngress);

    // Act
    let rendered = wire_uncounted(&req, None, "client_fingerprint_stripped");

    // Assert
    assert!(rendered.contains("zz-chat-meta"), "{rendered}");
}

#[test]
fn foreign_dialect_extras_are_absent_from_the_openai_compat_wire_and_counted_once() {
    // Arrange -- two Anthropic-only fields from one Anthropic-ingress request:
    // one drop event. The same bag from a Chat client is the positive control.
    let extras = json!({
        "context_management": {"edits": ["zz-cm-tell"]},
        "container": "zz-container-tell",
    });
    let mut foreign = simple_req("m");
    foreign.provider_extras = Some(extras.clone());
    let foreign = with_provenance(foreign, RequestProvenance::AnthropicIngress);
    let mut same_dialect = simple_req("m");
    same_dialect.provider_extras = Some(extras);
    let same_dialect = with_provenance(same_dialect, RequestProvenance::OpenaiIngress);
    let count = || compat_drop_count("foreign_dialect_extra");

    // Act
    let (foreign_wire, foreign_delta) = wire_and_delta(&foreign, None, count);
    let control_wire = wire_uncounted(&same_dialect, None, "foreign_dialect_extra");

    // Assert
    assert!(
        !foreign_wire.contains("context_management"),
        "{foreign_wire}"
    );
    assert!(
        !foreign_wire.contains("zz-container-tell"),
        "{foreign_wire}"
    );
    assert_eq!(foreign_delta, 1);
    assert!(control_wire.contains("zz-cm-tell"), "{control_wire}");
    assert!(control_wire.contains("zz-container-tell"), "{control_wire}");
}

/// A user turn carrying a message member and a part member, and a custom
/// tool carrying a member, from `provenance` with `extras` at the top level.
fn carrying_request(provenance: RequestProvenance, extras: serde_json::Value) -> ChatRequest {
    let member = |key: &str, value: serde_json::Value| {
        let mut map = serde_json::Map::new();
        map.insert(key.to_owned(), value);
        map
    };
    let mut req = simple_req("m");
    let mut turn = user_parts_message(vec![ContentPart::Known(KnownContentPart::Text {
        text: "hi".into(),
        citations: None,
        cache_control: None,
        extras: member("zz_part_member", json!("caf\u{e9}")),
    })]);
    turn.extras = member("zz_message_member", json!("zz-message-tell"));
    req.messages = vec![turn].into();
    req.tools = Some(vec![routectl_core::ToolDef::Custom(
        routectl_core::CustomTool {
            name: "calc".into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: member("zz_tool_member", json!(1)),
            chat_function: None,
        },
    )]);
    req.provider_extras = Some(extras);
    with_provenance(req, provenance)
}

/// The request-leg Removes a lenient normalize declared at `ManagedExtrasStrip`.
fn declared_strips(req: &ChatRequest) -> Vec<String> {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
    let mut req = req.clone();
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());
    wire_and_delta(&req, None, || 0);
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.site() == EditSite::ManagedExtrasStrip && e.kind() == EditKind::Remove)
        .map(|e| e.path().to_string())
        .collect()
}

#[test]
fn a_foreign_client_carried_member_is_absent_from_the_openai_compat_wire_declared_and_counted_once()
{
    let rows = [
        (RequestProvenance::AnthropicIngress, "/messages/*"),
        (RequestProvenance::ResponsesIngress, "/input/*"),
    ];
    for (provenance, messages) in rows {
        // Arrange -- carried members only, no top-level extras at all.
        let req = carrying_request(provenance, json!({}));
        let seen = || crate::translation_drop_metrics::translation_lane_seen(super::super::LANE);
        let seen_before = seen();

        // Act
        let (rendered, delta) =
            wire_and_delta(&req, None, || compat_drop_count("foreign_dialect_extra"));
        let seen_delta = seen() - seen_before;
        let strips = declared_strips(&req);

        // Assert
        for member in ["zz_message_member", "zz_part_member", "zz_tool_member"] {
            assert!(
                !rendered.contains(member),
                "{provenance:?} {member}: {rendered}"
            );
        }
        for path in [
            format!("{messages}/zz_message_member"),
            format!("{messages}/content/*/zz_part_member"),
            "/tools/*/zz_tool_member".to_owned(),
        ] {
            assert!(strips.contains(&path), "{provenance:?} {path}: {strips:?}");
        }
        assert_eq!(delta, 1, "{provenance:?}");
        assert_eq!(seen_delta, 1, "{provenance:?}");
    }
}

#[test]
fn a_foreign_top_level_key_beside_a_carried_member_counts_the_openai_compat_request_once() {
    // Arrange
    let req = carrying_request(
        RequestProvenance::AnthropicIngress,
        json!({"container": "zz-container-tell"}),
    );

    // Act
    let (rendered, delta) =
        wire_and_delta(&req, None, || compat_drop_count("foreign_dialect_extra"));

    // Assert
    assert!(!rendered.contains("zz-container-tell"), "{rendered}");
    assert!(!rendered.contains("zz-message-tell"), "{rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn a_chat_client_carried_member_rides_the_openai_compat_wire_uncounted() {
    // Arrange -- the positive control: the same carriers from the dialect
    // this wire speaks. Its tool is in the Anthropic form, which loses its
    // member here whoever sent it, so the control goes without one.
    let mut req = carrying_request(RequestProvenance::OpenaiIngress, json!({}));
    req.tools = None;

    // Act
    let rendered = wire_uncounted(&req, None, "foreign_dialect_extra");

    // Assert
    assert!(rendered.contains("zz-message-tell"), "{rendered}");
    assert!(rendered.contains("zz_part_member"), "{rendered}");
    assert!(declared_strips(&req).is_empty());
}

fn credential_withhold_count() -> u64 {
    compat_policy_count("credential_bearing_field_withheld")
}

#[test]
fn a_chat_ingress_mcp_servers_is_absent_from_the_openai_compat_wire_and_counted_once() {
    // Arrange -- two servers, each with a connector credential: one action.
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"mcp_servers": [
        {"name": "a", "authorization_token": "zz-mcp-token-a"},
        {"name": "b", "authorization_token": "zz-mcp-token-b"},
    ]}));
    let req = with_provenance(req, RequestProvenance::OpenaiIngress);

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, credential_withhold_count);

    // Assert
    assert!(!rendered.contains("mcp_servers"), "{rendered}");
    assert!(!rendered.contains("zz-mcp-token"), "{rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn mcp_servers_never_reaches_the_openai_compat_wire_from_any_source() {
    // Arrange -- a library caller's and an operator's value are withheld too,
    // as Bedrock withholds the field whichever writer put it there.
    let token = json!([{"name": "s", "authorization_token": "zz-mcp-token"}]);
    let mut library = simple_req("m");
    library.provider_extras = Some(json!({"mcp_servers": token.clone()}));
    let mut via_router = simple_req("m");
    via_router.provider_extras = Some(json!({"mcp_servers": token.clone()}));
    via_router.routectl_internal.operator_payload_extras =
        Some(std::sync::Arc::new(json!({"mcp_servers": token.clone()})));
    let via_router = with_provenance(via_router, RequestProvenance::ResponsesIngress);
    let config_operator = json!({"mcp_servers": token});
    let rows: [(&str, &ChatRequest, Option<&serde_json::Value>); 3] = [
        ("library caller", &library, None),
        ("operator payload_extras via the router", &via_router, None),
        (
            "operator payload_extras config slot",
            &simple_req("m"),
            Some(&config_operator),
        ),
    ];

    for (row, req, payload_extras) in rows {
        // Act
        let (rendered, delta) = wire_and_delta(req, payload_extras, credential_withhold_count);

        // Assert
        assert!(!rendered.contains("zz-mcp-token"), "{row}: {rendered}");
        assert_eq!(delta, 1, "{row}");
    }
}

#[test]
fn the_other_anthropic_shape_keys_from_a_chat_client_still_forward() {
    // Arrange -- the keys the removed openai-compat blocklist named besides
    // `mcp_servers` and `output_config` (which the response_format lift reads
    // for every provenance): a Chat client spells them for its own upstream.
    let fields = [
        "metadata",
        "context_management",
        "context_hint",
        "container",
        "inference_geo",
        "speed",
        "diagnostics",
    ];
    for field in fields {
        let mut req = simple_req("m");
        req.provider_extras = Some(json!({field: "zz-chat-value", "mcp_servers": []}));
        let req = with_provenance(req, RequestProvenance::OpenaiIngress);

        // Act
        let (rendered, _) = wire_and_delta(&req, None, || 0);

        // Assert
        let body: serde_json::Value = serde_json::from_str(&rendered).expect("json");
        assert_eq!(body[field], "zz-chat-value", "{field}: {rendered}");
        assert!(body.get("mcp_servers").is_none(), "{field}: {rendered}");
    }
}

#[test]
fn a_chat_ingress_service_tier_still_forwards_to_the_openai_compat_wire() {
    // Arrange
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"service_tier": "flex"}));
    let req = with_provenance(req, RequestProvenance::OpenaiIngress);

    // Act
    let rendered = wire_uncounted(&req, None, "foreign_dialect_extra");

    // Assert
    assert!(rendered.contains("\"service_tier\":\"flex\""), "{rendered}");
}

#[test]
fn a_library_caller_forwards_its_extras_to_the_openai_compat_wire_unchanged() {
    // Arrange -- Anthropic-shape keys a library caller chose to send.
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({
        "context_management": {"edits": ["zz-lib-edit"]},
        "top_k": 40,
    }));

    // Act
    let rendered = wire_uncounted(&req, None, "foreign_dialect_extra");

    // Assert
    assert!(rendered.contains("zz-lib-edit"), "{rendered}");
    assert!(rendered.contains("\"top_k\":40"), "{rendered}");
}

#[test]
fn a_foreign_client_key_is_dropped_while_an_operator_payload_extra_forwards_on_openai_compat() {
    // Arrange -- the router merged the operator's `top_k` over a Responses
    // client's extras, `store` among them.
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"top_k": 40, "store": true, "seed_note": "op"}));
    req.routectl_internal.operator_payload_extras =
        Some(std::sync::Arc::new(json!({"top_k": 40, "seed_note": "op"})));
    let req = with_provenance(req, RequestProvenance::ResponsesIngress);

    // Act
    let (rendered, delta) =
        wire_and_delta(&req, None, || compat_drop_count("foreign_dialect_extra"));

    // Assert -- the operator's value ships, the client's never does.
    let body: serde_json::Value = serde_json::from_str(&rendered).expect("json");
    assert_eq!(body["top_k"], 40, "{rendered}");
    assert_eq!(body["seed_note"], "op", "{rendered}");
    assert!(body.get("store").is_none(), "{rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn a_provider_extra_naming_a_canonical_key_is_refused_and_counted() {
    // Arrange
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"messages": [{"role": "user", "content": "zz-injected"}]}));

    // Act
    let (rendered, delta) = wire_and_delta(&req, None, || {
        compat_policy_count("provider_extra_managed_key_conflict")
    });

    // Assert
    assert!(!rendered.contains("zz-injected"), "{rendered}");
    assert!(
        rendered.contains("hello"),
        "the assembled messages survive: {rendered}"
    );
    assert_eq!(delta, 1);
}

#[test]
fn an_operator_extra_naming_a_managed_key_is_refused_and_counted() {
    // Arrange -- two refused keys from the operator: one action.
    let req = simple_req("m");
    let operator = json!({"model": "zz-other-model", "stream": true});

    // Act
    let (rendered, delta) = wire_and_delta(&req, Some(&operator), || {
        compat_policy_count("operator_extra_managed_key_conflict")
    });

    // Assert
    assert!(!rendered.contains("zz-other-model"), "{rendered}");
    assert_eq!(delta, 1);
}

#[test]
fn a_swept_output_config_is_withheld_without_a_second_count() {
    // Arrange -- a json_object format the lift maps, so nothing is lost; the
    // leftover object is withheld and counts on neither extras class, though
    // the Anthropic ingress sent it.
    let mut req = simple_req("m");
    req.provider_extras = Some(json!({"output_config": {"format": {"type": "json_object"}}}));
    let req = with_provenance(req, RequestProvenance::AnthropicIngress);
    let drops = || compat_drop_count("foreign_dialect_extra");
    let actions = || compat_policy_count("provider_extra_managed_key_conflict");
    let (drops_before, actions_before) = (drops(), actions());

    // Act
    let (rendered, _) = wire_and_delta(&req, None, || 0);

    // Assert
    assert!(!rendered.contains("output_config"), "{rendered}");
    assert!(
        rendered.contains("json_object"),
        "the lifted format ships: {rendered}"
    );
    assert_eq!(drops(), drops_before);
    assert_eq!(actions(), actions_before);
}

// ---------------------------------------------------------------------------
// thinking_type_unrepresentable
// ---------------------------------------------------------------------------

#[test]
fn an_unmodeled_thinking_type_counts_one_openai_compat_drop() {
    for (row, carrier, expected) in crate::translation_drop_metrics::thinking_carrier_rows() {
        // Arrange
        let mut req = simple_req("m");
        req.reasoning = Some(ReasoningConfig::default());
        req.routectl_internal.anthropic_thinking = carrier;

        // Act
        let (rendered, delta) = wire_and_delta(&req, None, || {
            compat_drop_count("thinking_type_unrepresentable")
        });

        // Assert
        let unmodeled = crate::translation_drop_metrics::UNMODELED_THINKING_TYPE;
        assert!(!rendered.contains(unmodeled), "{row}: {rendered}");
        assert!(
            rendered.contains("hello"),
            "{row}: the turn ships: {rendered}"
        );
        assert_eq!(delta, expected, "{row}");
    }
}

// ---------------------------------------------------------------------------
// history_reasoning_value_conflict
// ---------------------------------------------------------------------------

#[test]
fn unequal_reasoning_keys_count_one_openai_compat_value_conflict_per_request() {
    // Arrange
    let mut req = simple_req("m");
    req.routectl_internal.chat_reasoning_keys = vec![Some(routectl_core::ChatReasoningKey::Both)];
    req.routectl_internal.chat_reasoning_value_conflict = true;
    req.routectl_internal.observation = Some(routectl_core::RequestObservation::new());
    let read = || compat_drop_count("history_reasoning_value_conflict");

    // Act: a fallback re-dispatch normalizes the same client request again.
    let (_, first) = wire_and_delta(&req, None, read);
    let (_, second) = wire_and_delta(&req, None, read);

    // Assert
    assert_eq!(first, 1);
    assert_eq!(second, 0, "a second attempt of the same request");
}

#[test]
fn reasoning_keys_without_a_value_conflict_count_nothing() {
    // Arrange
    let mut req = simple_req("m");
    req.routectl_internal.chat_reasoning_keys = vec![Some(routectl_core::ChatReasoningKey::Both)];

    // Act + Assert
    wire_uncounted(&req, None, "history_reasoning_value_conflict");
}

// ---------------------------------------------------------------------------
// citation_unrepresentable: the citations of a text part in the history.
// ---------------------------------------------------------------------------

/// An assistant turn between two user turns, its parts decoded as an ingress
/// decodes them.
fn cited_history(parts: serde_json::Value) -> ChatRequest {
    let mut req = simple_req("m");
    let mut turn = user_parts_message(serde_json::from_value(parts).expect("parts decode"));
    turn.role = Role::Assistant;
    push_msg(&mut req, turn);
    push_msg(&mut req, user_parts_message(vec![marked_text_part("more")]));
    req
}

#[test]
fn citations_on_history_text_go_out_on_their_own_wire_and_drop_counted_elsewhere() {
    use RequestProvenance::{AnthropicIngress, Library, OpenaiIngress, ResponsesIngress};
    let citation = serde_json::json!({"type": "char_location", "cited_text": "private quote",
        "document_index": 0, "document_title": "private title", "file_id": null,
        "start_char_index": 0, "end_char_index": 4});
    let several = serde_json::json!([
        {"type": "text", "text": "It is "},
        {"type": "text", "text": "caf\u{e9}", "citations": [citation, citation]},
        {"type": "text", "text": ".", "citations": [citation]}]);
    let bare = serde_json::json!([
        {"type": "text", "text": "It is "}, {"type": "text", "text": "caf\u{e9}"},
        {"type": "text", "text": "."}]);
    let empty = serde_json::json!([{"type": "text", "text": "x", "citations": []}]);
    let x = serde_json::json!([{"type": "text", "text": "x"}]);
    let rows = [
        (
            "Messages",
            AnthropicIngress,
            &several,
            &bare,
            &["1", "2"][..],
            1,
        ),
        (
            "Responses",
            ResponsesIngress,
            &several,
            &bare,
            &["1", "2"],
            1,
        ),
        ("an empty list", AnthropicIngress, &empty, &x, &["0"], 0),
        ("no citation", AnthropicIngress, &bare, &bare, &[], 0),
        ("Chat", OpenaiIngress, &several, &several, &[], 0),
        ("library", Library, &several, &several, &[], 0),
    ];
    for (name, provenance, history, expected, removed, count) in rows {
        // Arrange
        let mut req = cited_history(history.clone());
        req.routectl_internal.provenance = provenance;
        let tap = routectl_core::wire_check::WireTap::default();
        req.routectl_internal.wire_tap = Some(tap.clone());
        let at = req.messages.len() - 2;

        // Act
        let mut sent = (String::new(), 0);
        let events = routectl_testkit::capture_events(|| {
            sent = wire_and_delta(&req, None, || compat_drop_count("citation_unrepresentable"));
        });

        // Assert
        let body: serde_json::Value = serde_json::from_str(&sent.0).expect("JSON");
        assert_eq!(&body["messages"][at]["content"], expected, "{name}");
        assert_eq!(sent.1, count, "{name}");
        let contents = tap.take_request();
        let declared: Vec<&str> = contents
            .edits(routectl_core::wire_check::Leg::Request)
            .iter()
            .map(|edit| edit.path())
            .filter(|path| path.ends_with("/citations"))
            .collect();
        let paths: Vec<String> = removed
            .iter()
            .map(|part| format!("/messages/{at}/content/{part}/citations"))
            .collect();
        assert_eq!(declared, paths, "{name}");
        let lines = events.iter().filter(|e| e.message.contains("citations"));
        assert_eq!(lines.count() as u64, count, "{name}");
        assert!(!format!("{events:?}").contains("private"), "{name}");
    }
}
