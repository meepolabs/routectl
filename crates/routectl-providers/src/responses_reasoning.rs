//! The Responses-dialect `reasoning` remainder a Responses client's request
//! carries in `provider_extras["reasoning"]`: every sub-key but `effort`,
//! which the ingress lifts onto the canonical reasoning config.
//!
//! The Anthropic-shaped egresses (anthropic-api, Bedrock Mantle Anthropic,
//! Bedrock Invoke) and Bedrock Converse have no slot for the object. One
//! request in it still reaches them: a summary of the reasoning, which the
//! Responses ingress records as `thinking.display = "summarized"` on the
//! display carrier those egresses read. Anthropic has one summary setting, so
//! `concise` and `detailed` arrive as the same summary as `auto`.
//!
//! [`account_reasoning_remainder`] declares the object removed and says
//! whether the request lost a control: any sub-key other than the summary,
//! or a summary that did not ship (no active thinking to summarize).

use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{ChatRequest, RequestProvenance};
use serde_json::{Map, Value};

/// Top-level `provider_extras` key the Responses ingress parks the remainder
/// under.
pub const REASONING_REMAINDER_KEY: &str = "reasoning";

/// The summary controls of the remainder: `summary` and its older spelling.
const SUMMARY_KEYS: [&str; 2] = ["summary", "generate_summary"];

/// The `thinking.display` value that carries a requested summary.
const SUMMARIZED_DISPLAY: &str = "summarized";

/// The Responses ingress's reasoning remainder on `req`, when the request
/// came from that ingress and carries one.
pub fn reasoning_remainder(req: &ChatRequest) -> Option<&Map<String, Value>> {
    if req.routectl_internal.provenance != RequestProvenance::ResponsesIngress {
        return None;
    }
    req.provider_extras
        .as_ref()?
        .get(REASONING_REMAINDER_KEY)?
        .as_object()
}

/// Declare the remainder removed from the body and return true when the
/// request lost a control the body could not carry. `shipped_display` is
/// the `thinking.display` of the body as it ships.
pub fn account_reasoning_remainder(req: &ChatRequest, shipped_display: Option<&str>) -> bool {
    let Some(remainder) = reasoning_remainder(req) else {
        return false;
    };
    if let Some(tap) = crate::wire_declare::tap(req) {
        crate::wire_declare::declare(
            tap,
            EditSite::ManagedExtrasStrip,
            "/reasoning",
            EditKind::Remove,
        );
    }
    remainder
        .iter()
        .any(|(key, value)| !summary_honored(key, value, shipped_display))
}

/// True when `key` is a summary control the shipped body honors: a summary
/// asked for and shipped as a summarized display, or `"none"` and no
/// summarized display.
fn summary_honored(key: &str, value: &Value, shipped_display: Option<&str>) -> bool {
    if !SUMMARY_KEYS.contains(&key) {
        return false;
    }
    let summarized = shipped_display == Some(SUMMARIZED_DISPLAY);
    match value.as_str() {
        Some("auto" | "concise" | "detailed") => summarized,
        Some("none") => !summarized,
        _ => false,
    }
}

/// Shared fixtures for each lane's reasoning-remainder rows, so the four
/// Anthropic-shaped and Converse lanes judge one request shape.
#[cfg(test)]
pub mod test_support {
    use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, Leg, WireTap};
    use routectl_core::{
        ChatRequest, Message, MessageContent, ReasoningConfig, RequestProvenance, Role,
    };
    use serde_json::Value;

    /// The class each lane counts.
    pub const CLASS: &str = "reasoning_controls_unrepresentable";

    /// A Responses client's request as its ingress parses it: `effort`
    /// lifted onto the canonical config, the rest of `reasoning` and every
    /// other unconsumed member in `provider_extras`, and a requested summary
    /// on the display carrier.
    pub fn responses_request(model: &str, reasoning: &Value, extras: &Value) -> ChatRequest {
        let mut remainder = reasoning.as_object().cloned().unwrap_or_default();
        let effort = remainder
            .remove("effort")
            .and_then(|v| v.as_str().map(str::to_string));
        let mut provider_extras = extras.as_object().cloned().unwrap_or_default();
        let summarized = ["summary", "generate_summary"].iter().any(|key| {
            matches!(
                remainder.get(*key).and_then(Value::as_str),
                Some("auto" | "concise" | "detailed")
            )
        });
        if !remainder.is_empty() {
            provider_extras.insert("reasoning".into(), Value::Object(remainder));
        }
        let mut req = ChatRequest {
            model: model.into(),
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
            max_tokens: Some(4096),
            reasoning: effort.map(|effort| ReasoningConfig {
                effort: Some(effort),
                ..Default::default()
            }),
            provider_extras: Some(Value::Object(provider_extras)),
            ..Default::default()
        };
        req.routectl_internal.provenance = RequestProvenance::ResponsesIngress;
        if summarized {
            req.routectl_internal.anthropic_thinking_display = Some("summarized".into());
        }
        req
    }

    /// `req` with a fresh tap riding it, and the tap.
    pub fn tapped(req: &ChatRequest) -> (ChatRequest, WireTap) {
        let mut req = req.clone();
        let tap = WireTap::admitted();
        req.routectl_internal.wire_tap = Some(tap.clone());
        (req, tap)
    }

    /// Every request edit the tap holds.
    pub fn request_edits(tap: &WireTap) -> Vec<DeclaredEdit> {
        tap.take_request().edits(Leg::Request).to_vec()
    }

    /// The `/reasoning` removals among `edits`.
    pub fn remainder_strips(edits: &[DeclaredEdit]) -> usize {
        edits
            .iter()
            .filter(|e| {
                e.site() == EditSite::ManagedExtrasStrip
                    && e.kind() == EditKind::Remove
                    && e.path() == "/reasoning"
            })
            .count()
    }

    /// The `(lane, CLASS)` drop counter.
    pub fn drop_count(lane: &str) -> u64 {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == lane && e.drop_class == CLASS)
            .map_or(0, |e| e.drop_count)
    }

    /// One reasoning-remainder row: the client's `reasoning` object, whether
    /// the body must ship a summarized display, and the expected count.
    pub struct RemainderRow {
        pub name: &'static str,
        pub reasoning: fn() -> Value,
        pub summarized: bool,
        pub counted: u64,
    }

    /// The rows every lane runs. Effort "high" makes thinking active; a row
    /// without effort ships no thinking, so a summary has nothing to
    /// summarize.
    pub const REMAINDER_ROWS: &[RemainderRow] = &[
        RemainderRow {
            name: "summary auto beside active thinking ships as a summarized display",
            reasoning: || serde_json::json!({"effort": "high", "summary": "auto"}),
            summarized: true,
            counted: 0,
        },
        RemainderRow {
            name: "detailed summary ships as the one summarized display",
            reasoning: || serde_json::json!({"effort": "high", "summary": "detailed"}),
            summarized: true,
            counted: 0,
        },
        RemainderRow {
            name: "summary with no thinking to summarize is counted",
            reasoning: || serde_json::json!({"summary": "auto"}),
            summarized: false,
            counted: 1,
        },
        RemainderRow {
            name: "context alone is counted",
            reasoning: || serde_json::json!({"effort": "high", "context": "all_turns"}),
            summarized: false,
            counted: 1,
        },
        RemainderRow {
            name: "summary and context ship the display and count once",
            reasoning: || {
                serde_json::json!({
                    "effort": "high", "summary": "auto", "context": "all_turns", "mode": "pro"
                })
            },
            summarized: true,
            counted: 1,
        },
    ];

    /// Run every row of [`REMAINDER_ROWS`] through `wire` (the lane's
    /// assembly, returning the `thinking` object it ships) on `lane`, and
    /// check display, count and the one `/reasoning` declaration.
    pub fn assert_remainder_rows(lane: &str, model: &str, wire: impl Fn(&ChatRequest) -> Value) {
        for row in REMAINDER_ROWS {
            // Arrange
            let (req, tap) = tapped(&responses_request(
                model,
                &(row.reasoning)(),
                &serde_json::json!({}),
            ));

            // Act
            let before = drop_count(lane);
            let thinking = wire(&req);
            let delta = drop_count(lane) - before;

            // Assert
            let display = thinking.get("display").and_then(Value::as_str);
            assert_eq!(
                display == Some("summarized"),
                row.summarized,
                "{lane}: {}: {thinking}",
                row.name
            );
            assert_eq!(delta, row.counted, "{lane}: {}", row.name);
            assert_eq!(
                remainder_strips(&request_edits(&tap)),
                1,
                "{lane}: {}",
                row.name
            );
        }
    }
}

#[cfg(test)]
#[path = "responses_reasoning_tests.rs"]
mod tests;
