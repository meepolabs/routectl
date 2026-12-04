//! Unmodeled content blocks on the openai-compat egress, through the whole
//! request translation: forwarded when the request was written for this wire,
//! dropped and counted once per request when it came from another dialect.

use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
use routectl_core::{ChatRequest, ContentPart, Message, MessageContent, RequestProvenance, Role};
use serde_json::{Value, json};

use crate::openai_compat::HistoryReasoning;
use crate::openai_compat::dialect::ReasoningDialect;
use crate::openai_compat::request::normalize;

const CLASS: &str = "unknown_content_block_unrepresentable";

fn tool_addition() -> Value {
    json!({"type": "tool_addition", "tools": [{"name": "lookup_weather"}]})
}

fn tool_removal() -> Value {
    json!({"type": "tool_removal", "tools": [{"name": "lookup_weather"}]})
}

fn tool_reference() -> Value {
    json!({"type": "tool_reference", "tool_name": "mcp_foo"})
}

fn responses_audio_part() -> Value {
    json!({
        "type": "input_audio_x",
        "audio": {"data": "AAAA", "format": "wav"},
        "segments": [1, {"label": "intro"}]
    })
}

fn chat_input_audio() -> Value {
    json!({"type": "input_audio", "input_audio": {"data": "AAAA", "format": "wav"}})
}

fn chat_future_block() -> Value {
    json!({"type": "future_block", "payload": {"k": 1}})
}

fn library_widget_block() -> Value {
    json!({
        "type": "future_widget_block",
        "widget_id": "wdg_01",
        "payload": {"nested": [1, 2, 3]}
    })
}

fn text(body: &str) -> Value {
    json!({"type": "text", "text": body})
}

/// A turn whose content is `blocks`, decoded through `ContentPart`'s own
/// deserializer so each block takes the shape an ingress gives it.
fn turn(role: Role, blocks: Vec<Value>) -> Message {
    let parts: Vec<ContentPart> =
        serde_json::from_value(Value::Array(blocks)).expect("blocks decode");
    message(role, MessageContent::Parts(parts))
}

fn plain(role: Role, body: &str) -> Message {
    message(role, MessageContent::Text(body.into()))
}

fn message(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn drop_count() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == "openai-compat" && e.drop_class == CLASS)
        .map_or(0, |e| e.drop_count)
}

/// What one translation produced: the wire `messages`, the drop delta, the
/// declared removals of a content part, and the WARN events.
struct Run {
    messages: Value,
    drop_delta: u64,
    declared_part_removals: usize,
    warns: Vec<routectl_testkit::CapturedEvent>,
}

fn translate(provenance: RequestProvenance, messages: Vec<Message>) -> Run {
    let tap = WireTap::default();
    let mut req = ChatRequest {
        model: "m".into(),
        messages: messages.into(),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req.routectl_internal.wire_tap = Some(tap.clone());

    let before = drop_count();
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| {
        body = normalize(
            "test",
            &req,
            ReasoningDialect::Passthrough,
            HistoryReasoning::Auto,
            None,
        )
        .expect("normalize");
    });
    let drop_delta = drop_count() - before;

    let declared_part_removals = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| {
            e.site() == EditSite::DialectFieldStrip
                && e.path() == "/messages/*/content/*"
                && e.kind() == EditKind::Remove
        })
        .count();
    Run {
        messages: body["messages"].clone(),
        drop_delta,
        declared_part_removals,
        warns: events
            .into_iter()
            .filter(|e| e.level == tracing::Level::WARN)
            .collect(),
    }
}

struct Row {
    name: &'static str,
    provenance: RequestProvenance,
    input: Vec<Message>,
    wire: Value,
    dropped: &'static [&'static str],
    drop_delta: u64,
}

fn user_turn_row(
    name: &'static str,
    provenance: RequestProvenance,
    block: Value,
    dropped: &'static [&'static str],
) -> Row {
    let kept = if dropped.is_empty() {
        json!([text("keep me"), block])
    } else {
        json!([text("keep me")])
    };
    Row {
        name,
        provenance,
        input: vec![turn(Role::User, vec![text("keep me"), block])],
        wire: json!([{"role": "user", "content": kept}]),
        dropped,
        drop_delta: u64::from(!dropped.is_empty()),
    }
}

fn rows() -> Vec<Row> {
    use RequestProvenance as P;
    vec![
        user_turn_row(
            "anthropic tool_addition drops",
            P::AnthropicIngress,
            tool_addition(),
            &["tool_addition"],
        ),
        user_turn_row(
            "anthropic tool_removal drops",
            P::AnthropicIngress,
            tool_removal(),
            &["tool_removal"],
        ),
        user_turn_row(
            "anthropic tool_reference drops",
            P::AnthropicIngress,
            tool_reference(),
            &["tool_reference"],
        ),
        user_turn_row(
            "responses input_audio_x drops",
            P::ResponsesIngress,
            responses_audio_part(),
            &["input_audio_x"],
        ),
        user_turn_row(
            "chat input_audio forwards",
            P::OpenaiIngress,
            chat_input_audio(),
            &[],
        ),
        user_turn_row(
            "chat future_block forwards",
            P::OpenaiIngress,
            chat_future_block(),
            &[],
        ),
        user_turn_row(
            "library future_widget_block forwards",
            P::Library,
            library_widget_block(),
            &[],
        ),
        Row {
            name: "three dropped blocks count once",
            provenance: P::AnthropicIngress,
            input: vec![
                turn(Role::User, vec![text("one"), tool_addition()]),
                plain(Role::Assistant, "ok"),
                turn(
                    Role::User,
                    vec![tool_removal(), text("two"), tool_reference()],
                ),
            ],
            wire: json!([
                {"role": "user", "content": [text("one")]},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": [text("two")]},
            ]),
            dropped: &["tool_addition", "tool_removal", "tool_reference"],
            drop_delta: 1,
        },
        Row {
            name: "block-only system turn is removed",
            provenance: P::AnthropicIngress,
            input: vec![
                plain(Role::User, "first"),
                turn(Role::System, vec![tool_addition()]),
                plain(Role::Assistant, "noted"),
                plain(Role::User, "second"),
            ],
            wire: json!([
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "noted"},
                {"role": "user", "content": "second"},
            ]),
            dropped: &["tool_addition"],
            drop_delta: 1,
        },
    ]
}

/// Every way `run` differs from what `row` expects, one line each.
fn mismatches(row: &Row, run: &Run) -> Vec<String> {
    let name = row.name;
    let mut out = Vec::new();
    if run.messages != row.wire {
        out.push(format!("{name}: wire messages {}", run.messages));
    }
    if run.drop_delta != row.drop_delta {
        out.push(format!("{name}: drop counter delta {}", run.drop_delta));
    }
    if run.declared_part_removals != usize::from(row.drop_delta > 0) {
        out.push(format!(
            "{name}: declared part removals {}",
            run.declared_part_removals
        ));
    }
    if run.warns.len() != row.dropped.len() {
        out.push(format!("{name}: {} WARN events", run.warns.len()));
    }
    for tag in row.dropped {
        let named = run
            .warns
            .iter()
            .any(|w| w.field("what").is_some_and(|what| what.contains(tag)));
        if !named {
            out.push(format!("{name}: no WARN names {tag}"));
        }
    }
    out
}

#[test]
fn unmodeled_blocks_forward_on_their_own_wire_and_drop_counted_elsewhere() {
    // Arrange
    let rows = rows();

    // Act
    let failures: Vec<String> = rows
        .into_iter()
        .flat_map(|row| {
            let run = translate(row.provenance, row.input.clone());
            mismatches(&row, &run)
        })
        .collect();

    // Assert
    assert!(failures.is_empty(), "{failures:#?}");
}
