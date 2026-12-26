//! Lift canonical `req.tools` (`Vec<ToolDef>`) into the OpenAI
//! `{type:"function", function:{name, description, parameters, strict?}}`
//! wire shape.
//!
//! Same-dialect replay: a tool a Chat client declared is sent back as the
//! JSON value the client wrote (unmodeled members at both levels, an
//! omitted `parameters`, null members) when the request's carried members
//! may reach this wire, and so is a Chat freeform tool. Every other
//! `ToolDef::Other` is a tool kind with no Chat wire shape, so it is dropped
//! and counted, a freeform one as `freeform_tool_unrepresentable`.

use serde_json::Value;

use routectl_core::tool_def::{
    FreeformLoss, chat_search_option, choice_forbids_calls, choice_names_left_out_freeform,
    demands_a_call_without_tools, holds_freeform_tool, is_chat_freeform_tool,
};
use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{ChatRequest, CustomTool, Result, ToolDef};

use super::drop_unrepresentable;

/// Whether the Chat Completions body for `req` carries `td`: every function
/// tool, and a Chat freeform tool when `req` speaks this wire's dialect. No
/// other tool kind has a Chat wire shape.
pub fn carries_tool(req: &ChatRequest, td: &ToolDef) -> bool {
    match td {
        ToolDef::Custom(_) => true,
        ToolDef::Other(v) => {
            super::super::carriers::emits_carriers(req) && is_chat_freeform_tool(v)
        }
    }
}

/// Whether the body leaves out `req.tool_choice` because it names a freeform
/// tool: one the body does not carry, or, in the `custom` form this egress
/// never sends, any.
pub(super) fn withholds_freeform_choice(req: &ChatRequest) -> bool {
    let kind = req.tool_choice.as_ref().and_then(|c| c.get("type"));
    let is_custom_form = kind.is_some_and(|kind| kind == "custom");
    choice_names_left_out_freeform(req, |td| !is_custom_form && carries_tool(req, td))
}

/// Whether the body leaves out `req.tool_choice` because it names a freeform
/// tool, or demands a call and the body carries no tool.
pub fn withholds_choice(req: &ChatRequest) -> bool {
    withholds_freeform_choice(req) || demands_a_call_without_tools(req, |td| carries_tool(req, td))
}

/// Whether the client declared a freeform tool the body does not carry.
pub(super) fn leaves_out_freeform_tool(req: &ChatRequest) -> bool {
    FreeformLoss::of(req, true, |td| carries_tool(req, td)).tools
}

/// Count and log what this wire leaves out of the request's freeform tools,
/// once per request.
/// TRANSLATION-DROP: lane=openai-compat class=freeform_tool_unrepresentable test=a_chat_freeform_tool_is_sent_only_for_a_request_in_this_dialect
fn count_freeform_loss(id: &str, req: &ChatRequest) {
    let loss = FreeformLoss {
        tool_choice: withholds_freeform_choice(req),
        ..FreeformLoss::of(req, !choice_forbids_calls(req.tool_choice.as_ref()), |td| {
            carries_tool(req, td)
        })
    }
    .reported(req);
    crate::withheld_capability::warn_freeform_loss(id, loss);
    if loss.any() {
        crate::translation_drop_metrics::record_translation_drop(
            super::super::LANE,
            "freeform_tool_unrepresentable",
        );
    }
}

pub fn lift(id: &str, obj: &mut serde_json::Map<String, Value>, req: &ChatRequest) -> Result<()> {
    count_freeform_loss(id, req);
    let tools = match req.tools.as_ref() {
        Some(t) if !t.is_empty() => t,
        _ => {
            obj.remove("tools");
            return Ok(());
        }
    };

    let emit_carriers = super::super::carriers::emits_carriers(req);
    let mut lifted: Vec<Value> = Vec::with_capacity(tools.len());
    let mut dropped_non_custom = false;
    for (index, tool) in tools.iter().enumerate() {
        match tool {
            ToolDef::Custom(c) => {
                if c.cache_control.is_some() {
                    declare_tool_cache_marker_removed(req, index);
                }
                let replayed = emit_carriers.then(|| c.chat_function_value()).flatten();
                lifted.push(replayed.unwrap_or_else(|| custom_to_openai(c)));
            }
            ToolDef::Other(v) if carries_tool(req, tool) => {
                if has_cache_marker(v) {
                    declare_tool_cache_marker_removed(req, index);
                }
                lifted.push(without_cache_marker(v));
            }
            // This wire has the option itself, sent as the client wrote it.
            ToolDef::Other(_) if chat_search_option(req, tool).is_some() => {}
            ToolDef::Other(v) if holds_freeform_tool(v) => declare_tool_removed(req, index),
            ToolDef::Other(v) => {
                // Cross-dialect translation lane: an Anthropic builtin
                // (`web_search_*`, `bash_*`, `code_execution_*`) or an
                // otherwise-unmodeled tool shape reaching the
                // OpenAI-compat egress. Drop rather than forward -- the
                // OpenAI `tools` array admits only its own function and
                // freeform shapes, and a builtin is
                // a SERVER-SIDE capability of the Anthropic API rather
                // than a schema an OpenAI-compat host could execute, so
                // no translation exists. Forwarding it verbatim 400s a
                // strict host on the unknown `type`. Baked seed verdict:
                // it stands until this lane's own wire evidence
                // contradicts it, and is not eligible for deletion
                // until then.
                // TRANSLATION-DROP: lane=openai-compat class=non_custom_tool_unrepresentable test=anthropic_builtin_tool_drops_and_warns
                let builtin = v
                    .as_object()
                    .and_then(|o| o.get("type"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("unknown");
                let tool_name = v
                    .as_object()
                    .and_then(|o| o.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("");
                dropped_non_custom = true;
                drop_unrepresentable(
                    id,
                    &format!("tool `{tool_name}`"),
                    &format!("Anthropic builtin / non-custom tool `{builtin}`"),
                );
                declare_tool_removed(req, index);
                // Do not push -- tool is dropped.
            }
        }
    }

    if lifted.is_empty() {
        obj.remove("tools");
    } else {
        obj.insert("tools".to_string(), Value::Array(lifted));
    }

    // One counted drop event per REQUEST, at this lift's single exit: a
    // request declaring three builtins is one loss an operator acts on,
    // not three.
    if dropped_non_custom {
        crate::translation_drop_metrics::record_translation_drop(
            super::super::LANE,
            "non_custom_tool_unrepresentable",
        );
    }

    Ok(())
}

/// Whether this egress removes a cache marker from `tool`: a typed marker on
/// a function, or a non-null one on a freeform tool it sends.
pub fn removes_cache_marker(req: &ChatRequest, tool: &ToolDef) -> bool {
    match tool {
        ToolDef::Custom(c) => c.cache_control.is_some(),
        ToolDef::Other(v) => carries_tool(req, tool) && has_cache_marker(v),
    }
}

fn has_cache_marker(tool: &Value) -> bool {
    tool.get("cache_control").is_some_and(|m| !m.is_null())
}

fn without_cache_marker(tool: &Value) -> Value {
    let mut sent = tool.clone();
    if has_cache_marker(tool)
        && let Some(members) = sent.as_object_mut()
    {
        members.remove("cache_control");
    }
    sent
}

/// Declare the client's tool at `index` removed from `tools`.
fn declare_tool_removed(req: &ChatRequest, index: usize) {
    if let Some(tap) = crate::wire_declare::tap(req) {
        crate::wire_declare::declare(
            tap,
            EditSite::DialectFieldStrip,
            format!("/tools/{index}"),
            EditKind::Remove,
        );
    }
}

/// Declare the cache marker on the client's tool at `index` removed: no
/// Chat wire carries one.
fn declare_tool_cache_marker_removed(req: &ChatRequest, index: usize) {
    if let Some(tap) = crate::wire_declare::tap(req) {
        crate::wire_declare::declare(
            tap,
            EditSite::CacheMarkerStrip,
            format!("/tools/{index}/cache_control"),
            EditKind::Remove,
        );
    }
}

fn custom_to_openai(c: &CustomTool) -> Value {
    let mut func = serde_json::Map::new();
    func.insert("name".to_string(), Value::String(c.name.clone()));
    if let Some(desc) = &c.description {
        func.insert("description".to_string(), Value::String(desc.clone()));
    }
    func.insert("parameters".to_string(), c.input_schema.clone());
    if let Some(strict) = c.strict {
        func.insert("strict".to_string(), Value::Bool(strict));
    }
    serde_json::json!({
        "type": "function",
        "function": Value::Object(func)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::{Message, MessageContent, RequestProvenance, Role};
    use serde_json::json;

    fn make_req(tools: Option<Vec<ToolDef>>) -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            tools,
            ..Default::default()
        }
    }

    fn run(tools: Option<Vec<ToolDef>>) -> (serde_json::Map<String, Value>, Result<()>) {
        let req = make_req(tools);
        let mut obj = serde_json::Map::new();
        let result = lift("test", &mut obj, &req);
        (obj, result)
    }

    #[test]
    fn custom_tool_lifts_to_function_shape() {
        // Arrange
        let tool = ToolDef::Custom(CustomTool {
            name: "calculator".into(),
            description: Some("do math".into()),
            input_schema: json!({"type": "object", "properties": {"expr": {"type": "string"}}, "required": ["expr"]}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        });

        // Act
        let (obj, res) = run(Some(vec![tool]));
        res.unwrap();

        // Assert
        let tools = obj["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "calculator");
        assert_eq!(tools[0]["function"]["description"], "do math");
        assert_eq!(
            tools[0]["function"]["parameters"]["properties"]["expr"]["type"],
            "string"
        );
        assert!(
            tools[0].get("input_schema").is_none(),
            "Anthropic input_schema must not leak"
        );
    }

    #[test]
    fn custom_tool_with_strict_emits_strict_field() {
        // Arrange
        let tool = ToolDef::Custom(CustomTool {
            name: "fn".into(),
            description: None,
            input_schema: json!({"type": "object", "properties": {}}),
            cache_control: None,
            defer_loading: None,
            strict: Some(true),
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        });

        // Act
        let (obj, res) = run(Some(vec![tool]));
        res.unwrap();

        // Assert
        assert_eq!(obj["tools"][0]["function"]["strict"], true);
    }

    #[test]
    fn other_with_anthropic_builtin_warns_and_drops() {
        // Arrange -- Anthropic builtin tool, not representable on OpenAI wire.
        let tool = ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"}));

        // Act
        let (obj, res) = run(Some(vec![tool]));
        res.unwrap();

        // Assert -- tool is dropped, key removed
        assert!(obj.get("tools").is_none(), "builtin tool must be dropped");
    }

    /// The `(openai-compat, class)` counter's current value, read back
    /// through the public snapshot.
    fn drop_count(class: &str) -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == "openai-compat" && e.drop_class == class)
            .map_or(0, |e| e.drop_count)
    }

    /// Run the lenient lift and return the EMITTED WIRE BODY as the string
    /// an upstream would receive, plus every captured event.
    fn emitted_wire(tools: Vec<ToolDef>) -> (String, Vec<routectl_testkit::CapturedEvent>) {
        let req = make_req(Some(tools));
        let mut obj = serde_json::Map::new();
        let events = routectl_testkit::capture_events(|| {
            lift("test", &mut obj, &req).expect("lenient lift must succeed");
        });
        let wire = serde_json::to_string(&Value::Object(obj)).expect("wire body serializes");
        (wire, events)
    }

    /// NEGATIVE CONTROL: an Anthropic builtin tool drops, warns with its
    /// structured fields, and none of its shape reaches the emitted wire
    /// body -- while a representable custom sibling declared in the same
    /// request rides through in that same body.
    #[test]
    fn anthropic_builtin_tool_drops_and_warns() {
        // Arrange -- one builtin plus one representable custom tool.
        let builtin = ToolDef::Other(json!({
            "type": "marker_builtin_kind", "name": "marker_builtin_name"
        }));
        let custom = ToolDef::Custom(CustomTool {
            name: "marker_surviving_custom".into(),
            description: None,
            input_schema: json!({"type": "object", "properties": {}}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        });

        // Act
        let before = drop_count("non_custom_tool_unrepresentable");
        let (wire, events) = emitted_wire(vec![builtin, custom]);
        let after = drop_count("non_custom_tool_unrepresentable");

        // Assert 1 -- the drop warned, naming the tool and the shape.
        let warn = events
            .iter()
            .find(|e| e.level == tracing::Level::WARN)
            .unwrap_or_else(|| panic!("the drop must warn, got: {events:?}"));
        assert_eq!(warn.field("provider"), Some("test"));
        assert_eq!(warn.field("context"), Some("tool `marker_builtin_name`"));
        assert_eq!(
            warn.field("what"),
            Some("Anthropic builtin / non-custom tool `marker_builtin_kind`")
        );

        // Assert 2 -- no trace of the builtin reached the emitted body, in
        // any key. A builtin re-serialized inside some other tool's payload
        // would still 400 the upstream.
        assert!(
            !wire.contains("marker_builtin_kind") && !wire.contains("marker_builtin_name"),
            "the builtin must not reach the wire in any form, got: {wire}"
        );

        // Assert 3 -- the representable sibling survived in that same body.
        assert!(
            wire.contains("marker_surviving_custom"),
            "the representable custom tool must survive, got: {wire}"
        );

        assert_eq!(
            after - before,
            1,
            "the drop must be counted exactly once for the request"
        );
    }

    /// A function-shaped `ToolDef::Other` built without the `ToolDef`
    /// deserializer is an unmodeled kind on this wire like any other: it is
    /// dropped, warned, counted once and declared removed, while a custom
    /// sibling still ships.
    #[test]
    fn a_function_shaped_other_tool_is_dropped_counted_and_declared() {
        // Arrange
        let chat_shaped = ToolDef::Other(json!({
            "type": "function",
            "function": {"name": "marker_chat_shaped_other", "parameters": {"type": "object"}}
        }));
        let custom = ToolDef::Custom(CustomTool {
            name: "marker_surviving_custom".into(),
            description: None,
            input_schema: json!({"type": "object", "properties": {}}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        });
        let tap = routectl_core::wire_check::WireTap::admitted();
        let mut req = make_req(Some(vec![chat_shaped, custom]));
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let before = drop_count("non_custom_tool_unrepresentable");
        let mut obj = serde_json::Map::new();
        let events = routectl_testkit::capture_events(|| {
            lift("test", &mut obj, &req).expect("lenient lift must succeed");
        });
        let after = drop_count("non_custom_tool_unrepresentable");

        // Assert
        let wire = Value::Object(obj).to_string();
        assert!(
            !wire.contains("marker_chat_shaped_other"),
            "the function-shaped Other must not reach the wire: {wire}"
        );
        assert!(wire.contains("marker_surviving_custom"), "{wire}");
        assert!(
            events.iter().any(|e| e.level == tracing::Level::WARN
                && e.field("what") == Some("Anthropic builtin / non-custom tool `function`")),
            "the drop must warn: {events:?}"
        );
        assert_eq!(after - before, 1, "counted once for the request");
        let declared: Vec<String> = tap
            .take_request()
            .edits(routectl_core::wire_check::Leg::Request)
            .iter()
            .filter(|e| e.site() == EditSite::DialectFieldStrip && e.kind() == EditKind::Remove)
            .map(|e| e.path().to_string())
            .collect();
        assert_eq!(declared, ["/tools/0"]);
    }

    /// Two dropped builtins in ONE request are ONE counted drop event.
    #[test]
    fn two_dropped_builtins_count_as_one_request_drop() {
        // Arrange
        let tools = vec![
            ToolDef::Other(json!({"type": "web_search_20250305", "name": "a"})),
            ToolDef::Other(json!({"type": "bash_20250124", "name": "b"})),
        ];

        // Act
        let before = drop_count("non_custom_tool_unrepresentable");
        let (_obj, res) = run(Some(tools));
        res.unwrap();
        let after = drop_count("non_custom_tool_unrepresentable");

        // Assert
        assert_eq!(
            after - before,
            1,
            "two dropped tools in one request must count once"
        );
    }

    fn chat_tool(v: Value) -> ToolDef {
        serde_json::from_value(v).expect("a tool")
    }

    fn lift_with(req: &ChatRequest) -> serde_json::Map<String, Value> {
        let mut obj = serde_json::Map::new();
        lift("test", &mut obj, req).expect("lift succeeds");
        obj
    }

    fn with_provenance(tools: Vec<ToolDef>, provenance: RequestProvenance) -> ChatRequest {
        let mut req = make_req(Some(tools));
        req.routectl_internal.provenance = provenance;
        req
    }

    /// Chat tool values that exercise every replayed member class.
    fn replayed_chat_tools() -> Vec<(&'static str, Value)> {
        vec![
            (
                "unknown members at both levels",
                json!({"type": "function", "x_outer": {"n": "caf\u{e9}"},
                       "function": {"name": "a", "parameters": {"type": "object"},
                                    "x_inner": [1, null]}}),
            ),
            (
                "parameters omitted",
                json!({"type": "function", "function": {"name": "b", "description": "d"}}),
            ),
            (
                "null members kept",
                json!({"type": "function", "cache_control": null,
                       "function": {"name": "c", "description": null, "strict": null,
                                    "parameters": null}}),
            ),
            (
                "typed members only",
                json!({"type": "function",
                       "function": {"name": "d", "parameters": {}, "strict": true}}),
            ),
        ]
    }

    #[test]
    fn a_chat_tool_replays_the_clients_value_when_carriers_reach_the_wire() {
        for provenance in [RequestProvenance::OpenaiIngress, RequestProvenance::Library] {
            for (row, value) in replayed_chat_tools() {
                // Arrange
                let req = with_provenance(vec![chat_tool(value.clone())], provenance);

                // Act
                let obj = lift_with(&req);

                // Assert
                assert_eq!(obj["tools"][0], value, "{row} ({provenance:?})");
            }
        }
    }

    #[test]
    fn a_replayed_chat_tool_keeps_typed_members_over_a_carried_name_clash() {
        // Arrange
        let ToolDef::Custom(mut c) = chat_tool(json!({"type": "function",
            "function": {"name": "typed", "parameters": {"type": "object"}}}))
        else {
            panic!("a Chat tool parses to Custom");
        };
        c.extras.insert("parameters".into(), json!("carried"));
        c.chat_function
            .as_mut()
            .expect("form")
            .outer
            .insert("function".into(), json!("carried"));
        let req = with_provenance(vec![ToolDef::Custom(c)], RequestProvenance::OpenaiIngress);

        // Act
        let obj = lift_with(&req);

        // Assert
        assert_eq!(
            obj["tools"][0],
            json!({"type": "function",
                   "function": {"name": "typed", "parameters": {"type": "object"}}})
        );
    }

    #[test]
    fn a_chat_tool_from_another_dialect_sends_only_its_typed_members() {
        // Arrange -- the same lifted tool, but a request of another dialect.
        let value = json!({"type": "function", "x_outer": 1,
                           "function": {"name": "a", "x_inner": 2}});
        let req = with_provenance(vec![chat_tool(value)], RequestProvenance::AnthropicIngress);

        // Act
        let obj = lift_with(&req);

        // Assert
        assert_eq!(
            obj["tools"][0],
            json!({"type": "function", "function": {"name": "a",
                   "parameters": {"type": "object", "properties": {}}}})
        );
    }

    #[test]
    fn a_chat_tool_cache_marker_is_absent_and_declared_at_its_client_index() {
        // Arrange
        let tap = routectl_core::wire_check::WireTap::admitted();
        let mut req = with_provenance(
            vec![
                chat_tool(json!({"type": "function", "function": {"name": "a"}})),
                chat_tool(json!({"type": "function", "function": {"name": "b"},
                                 "cache_control": {"type": "ephemeral"}})),
            ],
            RequestProvenance::OpenaiIngress,
        );
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let obj = lift_with(&req);

        // Assert
        let wire = serde_json::to_string(&obj).expect("renders");
        assert!(!wire.contains("cache_control"), "{wire}");
        let edits: Vec<(EditSite, String, EditKind)> = tap
            .take_request()
            .edits(routectl_core::wire_check::Leg::Request)
            .iter()
            .map(|e| (e.site(), e.path().to_string(), e.kind()))
            .collect();
        assert_eq!(
            edits,
            [(
                EditSite::CacheMarkerStrip,
                "/tools/1/cache_control".to_string(),
                EditKind::Remove
            )]
        );
    }

    fn freeform(name: &str) -> Value {
        json!({"type": "custom", "custom": {"name": name, "format": {"type": "text"}}})
    }

    #[test]
    fn a_chat_freeform_tool_is_sent_only_for_a_request_in_this_dialect() {
        for (provenance, is_sent) in [
            (RequestProvenance::OpenaiIngress, true),
            (RequestProvenance::Library, true),
            (RequestProvenance::AnthropicIngress, false),
            (RequestProvenance::ResponsesIngress, false),
        ] {
            // Arrange
            let req = with_provenance(vec![ToolDef::Other(freeform("free"))], provenance);

            // Act
            let before = drop_count("freeform_tool_unrepresentable");
            let obj = lift_with(&req);
            let dropped = drop_count("freeform_tool_unrepresentable") - before;

            // Assert
            let expected = is_sent.then(|| json!([freeform("free")]));
            assert_eq!(obj.get("tools"), expected.as_ref(), "{provenance:?}");
            assert_eq!(dropped, u64::from(!is_sent), "{provenance:?}");
        }
    }

    #[test]
    fn a_flat_freeform_tool_is_dropped_for_every_dialect() {
        for provenance in [
            RequestProvenance::OpenaiIngress,
            RequestProvenance::Library,
            RequestProvenance::AnthropicIngress,
            RequestProvenance::ResponsesIngress,
        ] {
            for flat in [
                json!({"type": "custom", "name": "flat", "format": {"type": "text"}}),
                json!({"type": "custom", "name": "flat", "custom": {"name": "inner"}}),
            ] {
                // Arrange
                let req = with_provenance(
                    vec![ToolDef::Other(flat), ToolDef::Other(freeform("free"))],
                    provenance,
                );

                // Act
                let wire = Value::Object(lift_with(&req)).to_string();

                // Assert
                assert!(!wire.contains("flat"), "{provenance:?}: {wire}");
            }
        }
    }

    #[test]
    fn a_freeform_tool_cache_marker_is_removed_and_declared_and_a_null_one_is_kept() {
        // Arrange
        let mut marked = freeform("marked");
        marked["cache_control"] = json!({"type": "ephemeral"});
        let mut null_marker = freeform("null");
        null_marker["cache_control"] = Value::Null;
        let tap = routectl_core::wire_check::WireTap::admitted();
        let mut req = with_provenance(
            vec![chat_tool(null_marker.clone()), chat_tool(marked)],
            RequestProvenance::OpenaiIngress,
        );
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let obj = lift_with(&req);

        // Assert
        assert_eq!(obj["tools"], json!([null_marker, freeform("marked")]));
        let edits: Vec<(EditSite, String)> = tap
            .take_request()
            .edits(routectl_core::wire_check::Leg::Request)
            .iter()
            .map(|e| (e.site(), e.path().to_string()))
            .collect();
        assert_eq!(
            edits,
            [(
                EditSite::CacheMarkerStrip,
                "/tools/1/cache_control".to_string()
            )]
        );
    }

    #[test]
    fn empty_tools_removes_key() {
        // Arrange -- explicitly empty tools vec
        let (obj, res) = run(Some(vec![]));
        res.unwrap();

        // Assert
        assert!(obj.get("tools").is_none(), "empty tools must remove key");
    }

    #[test]
    fn no_tools_removes_key() {
        // Arrange
        let (obj, res) = run(None);
        res.unwrap();

        // Assert
        assert!(obj.get("tools").is_none());
    }

    #[test]
    fn custom_tool_cache_control_is_not_emitted() {
        // Arrange -- a Custom tool with cache_control set; it must not leak
        // into the OpenAI function shape because cache_control is Anthropic-only.
        let tool = ToolDef::Custom(CustomTool {
            name: "search".into(),
            description: Some("search the web".into()),
            input_schema: json!({"type": "object", "properties": {}}),
            cache_control: Some(routectl_core::CacheControl::ephemeral_5m()),
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        });

        // Act
        let (obj, res) = run(Some(vec![tool]));
        res.unwrap();

        // Assert -- function object has no cache_control field
        let func = &obj["tools"][0]["function"];
        assert!(
            func.get("cache_control").is_none(),
            "cache_control must not appear in the OpenAI function shape"
        );
    }
}
