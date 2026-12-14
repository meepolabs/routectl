use super::*;
use routectl_core::{ChatRequest, Message, MessageContent, ReasoningConfig, Role};

fn user_msg(text: &str) -> Message {
    Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A caller's `output_config.effort = "max"` carried in provider_extras
/// flows through verbatim.
#[test]
fn provider_extras_effort_passes_through() {
    use serde_json::json;

    // Arrange
    let req = ChatRequest {
        model: "claude-opus-4-7".into(),
        messages: vec![user_msg("hi")].into(),
        max_tokens: Some(1024),
        reasoning: Some(ReasoningConfig {
            effort: Some("max".into()),
            max_tokens: None,
            exclude: None,
            enabled: Some(true),
        }),
        provider_extras: Some(json!({
            "output_config": {"effort": "max"}
        })),
        ..Default::default()
    };

    // Act
    let body =
        normalize("test", &req, false, None, false, true, false).expect("normalize must succeed");

    // Assert
    let oc = body
        .get("output_config")
        .expect("output_config present on adaptive path");
    assert_eq!(
        oc["effort"], "max",
        "provider_extras output_config.effort must pass through unchanged; got: {oc}"
    );
}

#[test]
fn output_config_is_not_routectl_managed() {
    // Pinning this invariant: output_config must remain a non-managed
    // key so provider_extras-carried sub-fields like
    // `output_config.format` flow through verbatim.
    assert!(!crate::managed_keys::is_managed_key(
        crate::managed_keys::Dialect::AnthropicApi,
        "output_config"
    ));
}

mod forwarded_effort {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
    use routectl_core::{AnthropicThinking, ChatRequest, ReasoningConfig};
    use serde_json::{Value, json};

    use super::super::thinking_carrier_tests::{body, ingress_request};

    /// `(row, request, thinking type, effort on the body)`.
    type EffortRow = (
        &'static str,
        ChatRequest,
        Option<&'static str>,
        Option<&'static str>,
    );

    fn sent(thinking: Value, effort: Option<&str>) -> ChatRequest {
        ingress_request(Some(thinking), effort, 64_000)
    }

    fn translated(effort: &str) -> ChatRequest {
        let mut req = ingress_request(None, None, 64_000);
        req.routectl_internal.anthropic_thinking = AnthropicThinking::NotCaptured;
        req.reasoning = Some(ReasoningConfig {
            effort: Some(effort.into()),
            ..Default::default()
        });
        req
    }

    /// The client's adaptive object and a canonical effort, with a sent
    /// `output_config` holding only `format`: the canonical effort is the one
    /// routectl inserts beside the adaptive shape.
    fn adaptive_with_canonical_effort_and_format_only() -> ChatRequest {
        let mut req = sent(json!({"type": "adaptive"}), None);
        req.reasoning
            .get_or_insert_with(ReasoningConfig::default)
            .effort = Some("xhigh".into());
        req.provider_extras = Some(json!({
            "output_config": {"format": {"type": "json_schema", "schema": {"type": "object"}}}
        }));
        req
    }

    #[test]
    fn the_effort_on_the_wire_per_thinking_shape() {
        let rows: Vec<EffortRow> = vec![
            (
                "xhigh beside disabled ships as sent",
                sent(json!({"type": "disabled"}), Some("xhigh")),
                Some("disabled"),
                Some("xhigh"),
            ),
            (
                "xhigh beside enabled ships as sent",
                sent(
                    json!({"type": "enabled", "budget_tokens": 4096}),
                    Some("xhigh"),
                ),
                Some("enabled"),
                Some("xhigh"),
            ),
            (
                "none beside adaptive ships as sent",
                sent(json!({"type": "adaptive"}), Some("none")),
                Some("adaptive"),
                Some("none"),
            ),
            (
                "canonical none without a carrier is disabled",
                translated("none"),
                Some("disabled"),
                None,
            ),
            (
                "xhigh beside adaptive ships as sent",
                sent(json!({"type": "adaptive"}), Some("xhigh")),
                Some("adaptive"),
                Some("xhigh"),
            ),
            (
                "client adaptive, no effort: nothing injected",
                sent(json!({"type": "adaptive"}), None),
                Some("adaptive"),
                None,
            ),
            (
                "canonical effort inserted beside adaptive with format only",
                adaptive_with_canonical_effort_and_format_only(),
                Some("adaptive"),
                Some("xhigh"),
            ),
            (
                "translated legacy shape carries no effort",
                {
                    let mut req = translated("low");
                    if let Some(reasoning) = req.reasoning.as_mut() {
                        reasoning.max_tokens = Some(5000);
                    }
                    req
                },
                Some("enabled"),
                None,
            ),
            (
                "translated effort is adaptive beside its effort",
                translated("low"),
                Some("adaptive"),
                Some("low"),
            ),
        ];
        for (row, req, thinking_type, effort) in rows {
            // Act
            let wire = body(&req);

            // Assert
            assert_eq!(
                wire.pointer("/thinking/type").and_then(Value::as_str),
                thinking_type,
                "{row}: {wire}"
            );
            assert_eq!(
                wire.pointer("/output_config/effort")
                    .and_then(Value::as_str),
                effort,
                "{row}: {wire}"
            );
        }
    }

    fn plain_turn_capture() -> Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../routectl-cli/tests/fixtures/driver/anthropic-api")
            .join("plain-turn-01__claude-code__anthropic-api")
            .join("ingress_request.json");
        serde_json::from_str(&std::fs::read_to_string(path).expect("fixture reads"))
            .expect("fixture parses")
    }

    fn plain_turn_request() -> ChatRequest {
        let ingress = plain_turn_capture();
        let effort = ingress
            .pointer("/output_config/effort")
            .and_then(Value::as_str);
        assert_eq!(effort, Some("medium"), "precondition: the capture's effort");
        let max_tokens = ingress["max_tokens"].as_u64().expect("max_tokens") as u32;
        ingress_request(ingress.get("thinking").cloned(), effort, max_tokens)
    }

    /// The committed plain turn ships its thinking and effort as sent, and
    /// assembly declares no `output_config` edit for it.
    #[test]
    fn the_plain_turn_ships_its_effort_with_no_output_config_edit() {
        // Arrange
        let ingress = plain_turn_capture();
        let mut req = plain_turn_request();
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let wire = body(&req);

        // Assert
        let effort_edits: Vec<String> = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .filter(|edit| edit.site() == EditSite::EffortInjection)
            .map(|edit| edit.path().to_string())
            .collect();
        assert!(effort_edits.is_empty(), "{effort_edits:?}: {wire}");
        assert_eq!(wire.get("thinking"), ingress.get("thinking"), "{wire}");
        assert_eq!(wire["output_config"], ingress["output_config"], "{wire}");
    }

    #[cfg(feature = "bedrock")]
    fn invoke_cfg() -> crate::bedrock::BedrockConfig {
        use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
        BedrockConfig {
            id: "bedrock:test".into(),
            region: "us-west-2".into(),
            model_id: "anthropic.claude-test".into(),
            api_shape: BedrockApiShape::Invoke,
            creds: BedrockCreds::BearerKey { key: "test".into() },
            user_agent: None,
            header_extras: Vec::new(),
        }
    }

    #[cfg(feature = "bedrock")]
    #[test]
    fn the_plain_turn_ships_its_effort_on_bedrock_invoke() {
        // Arrange
        let cfg = invoke_cfg();
        let req = plain_turn_request();

        // Act
        let wire = crate::bedrock::invoke::normalize_request(&cfg, &req).expect("invoke body");

        // Assert
        assert!(wire.get("thinking").is_none(), "{wire}");
        assert_eq!(wire["output_config"], json!({"effort": "medium"}), "{wire}");
    }

    /// A client's disabled thinking sent beside a positive effort reaches the
    /// Bedrock Invoke body with both values as sent.
    #[cfg(feature = "bedrock")]
    #[test]
    fn bedrock_invoke_ships_disabled_thinking_beside_its_effort() {
        // Arrange
        let cfg = invoke_cfg();
        let req = sent(json!({"type": "disabled"}), Some("high"));

        // Act
        let wire = crate::bedrock::invoke::normalize_request(&cfg, &req).expect("invoke body");

        // Assert
        assert_eq!(wire["thinking"], json!({"type": "disabled"}), "{wire}");
        assert_eq!(wire["output_config"], json!({"effort": "high"}), "{wire}");
    }

    /// A client's adaptive object with no `output_config`, and canonical
    /// `effort`: the effort routectl composes beside adaptive is its own.
    fn adaptive_with_composed_effort(effort: &str) -> ChatRequest {
        let mut req = sent(json!({"type": "adaptive"}), None);
        req.reasoning
            .get_or_insert_with(ReasoningConfig::default)
            .effort = Some(effort.into());
        req
    }

    /// `(row, request, effort on the body)` for the composed-effort table.
    type ComposedRow = (&'static str, ChatRequest, Option<&'static str>);

    fn composed_effort_rows() -> Vec<ComposedRow> {
        let mut rows: Vec<ComposedRow> = vec![(
            "composed minimal ships as low",
            adaptive_with_composed_effort("minimal"),
            Some("low"),
        )];
        for level in ["low", "medium", "high", "xhigh", "max"] {
            rows.push((level, adaptive_with_composed_effort(level), Some(level)));
        }
        rows.push((
            "client-sent minimal ships as sent",
            sent(json!({"type": "adaptive"}), Some("minimal")),
            Some("minimal"),
        ));
        rows.push(("canonical none ships no effort", translated("none"), None));
        rows
    }

    fn assert_composed_effort(lane: &str, row: &str, wire: &Value, effort: Option<&str>) {
        assert_eq!(
            wire.pointer("/output_config/effort")
                .and_then(Value::as_str),
            effort,
            "{lane} {row}: {wire}"
        );
    }

    #[test]
    fn a_composed_effort_beside_adaptive_ships_in_anthropics_range_on_anthropic_api_and_mantle() {
        for (lane, mantle_lane) in [("anthropic-api", false), ("mantle", true)] {
            for (row, req, effort) in composed_effort_rows() {
                // Act
                let wire =
                    super::super::normalize("p", &req, false, None, false, true, mantle_lane)
                        .expect("normalize");

                // Assert
                assert_composed_effort(lane, row, &wire, effort);
            }
        }
    }

    #[cfg(feature = "bedrock")]
    #[test]
    fn a_composed_effort_beside_adaptive_ships_in_anthropics_range_on_bedrock_invoke() {
        let cfg = invoke_cfg();
        for (row, req, effort) in composed_effort_rows() {
            // Act
            let wire = crate::bedrock::invoke::normalize_request(&cfg, &req).expect("invoke body");

            // Assert
            assert_composed_effort("invoke", row, &wire, effort);
        }
    }

    /// The rewritten level rides the one `output_config` add assembly
    /// already declares for a composed effort.
    #[test]
    fn a_composed_minimal_is_declared_as_the_output_config_add() {
        // Arrange
        let mut req = adaptive_with_composed_effort("minimal");
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());

        // Act
        let wire = body(&req);

        // Assert
        let effort_edits: Vec<(String, EditKind)> = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .filter(|edit| edit.site() == EditSite::EffortInjection)
            .map(|edit| (edit.path().to_string(), edit.kind()))
            .collect();
        assert_eq!(
            effort_edits,
            vec![("/output_config".to_string(), EditKind::Add)],
            "{wire}"
        );
        assert_eq!(wire["output_config"], json!({"effort": "low"}), "{wire}");
    }
}
