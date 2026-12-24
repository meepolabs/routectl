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

fn nameless_tool_reference() -> Value {
    json!({"type": "tool_reference", "name": "mcp_foo"})
}

fn tool_reference_text() -> Value {
    text("Tool reference: mcp_foo")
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

fn document() -> Value {
    json!({
        "type": "document",
        "source": {"type": "base64", "media_type": "application/pdf", "data": "AA=="}
    })
}

fn image_url_part() -> Value {
    json!({"type": "image_url", "image_url": {"url": "https://example.com/a.png"}})
}

fn file_part() -> Value {
    json!({"type": "file", "file": {"file_id": "file-abc"}})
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
/// declared removals and rewrites of a content part, the declared removals of
/// a whole message, and the WARN events.
struct Run {
    messages: Value,
    drop_delta: u64,
    declared_part_removals: usize,
    declared_part_rewrites: usize,
    declared_message_removals: Vec<String>,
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

    let edits: Vec<(EditKind, String)> = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.site() == EditSite::DialectFieldStrip)
        .map(|e| (e.kind(), e.path().to_owned()))
        .collect();
    let declared_part_rewrites = edits
        .iter()
        .filter(|(kind, path)| *kind == EditKind::Rewrite && path == "/messages/*/content/*")
        .count();
    let removals: Vec<String> = edits
        .into_iter()
        .filter(|(kind, _)| *kind == EditKind::Remove)
        .map(|(_, path)| path)
        .collect();
    let declared_part_removals = removals
        .iter()
        .filter(|path| *path == "/messages/*/content/*")
        .count();
    let declared_message_removals = removals
        .into_iter()
        .filter(|path| {
            path.strip_prefix("/messages/")
                .is_some_and(|rest| !rest.contains('/'))
        })
        .collect();
    Run {
        messages: body["messages"].clone(),
        drop_delta,
        declared_part_removals,
        declared_part_rewrites,
        declared_message_removals,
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
    /// Tag named by each dropped block's WARN, paired with that WARN's
    /// `context`, in emission order.
    dropped: &'static [(&'static str, &'static str)],
    drop_delta: u64,
    removed_messages: &'static [&'static str],
    /// Whether one content-part rewrite is declared for the request.
    rewritten: bool,
}

fn user_turn_row(
    name: &'static str,
    provenance: RequestProvenance,
    block: Value,
    dropped: &'static [(&'static str, &'static str)],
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
        removed_messages: &[],
        rewritten: false,
    }
}

/// An assistant turn of text and a refusal part, with `lost` after them.
fn past_refusal_row(name: &'static str, provenance: RequestProvenance, lost: Option<Value>) -> Row {
    let refusal = json!({"type": "refusal", "refusal": "no"});
    let sent = if provenance == RequestProvenance::ResponsesIngress {
        text("no")
    } else {
        refusal.clone()
    };
    let drops = lost.is_some();
    let input = [text("keep me"), refusal].into_iter().chain(lost).collect();
    Row {
        name,
        provenance,
        input: vec![turn(Role::Assistant, input)],
        wire: json!([{"role": "assistant", "content": [text("keep me"), sent]}]),
        dropped: if drops {
            &[("input_audio_x", "message 0")]
        } else {
            &[]
        },
        drop_delta: u64::from(drops),
        removed_messages: &[],
        rewritten: false,
    }
}

/// A user turn whose `block` the egress translates into `translated`.
fn translated_row(
    name: &'static str,
    provenance: RequestProvenance,
    block: Value,
    translated: Value,
) -> Row {
    Row {
        name,
        provenance,
        input: vec![turn(Role::User, vec![text("keep me"), block])],
        wire: json!([{"role": "user", "content": [text("keep me"), translated]}]),
        dropped: &[],
        drop_delta: 0,
        removed_messages: &[],
        rewritten: true,
    }
}

fn rows() -> Vec<Row> {
    use RequestProvenance as P;
    vec![
        user_turn_row(
            "anthropic tool_addition drops",
            P::AnthropicIngress,
            tool_addition(),
            &[("tool_addition", "message 0")],
        ),
        user_turn_row(
            "anthropic tool_removal drops",
            P::AnthropicIngress,
            tool_removal(),
            &[("tool_removal", "message 0")],
        ),
        translated_row(
            "anthropic tool_reference becomes text",
            P::AnthropicIngress,
            tool_reference(),
            tool_reference_text(),
        ),
        translated_row(
            "responses tool_reference becomes text",
            P::ResponsesIngress,
            tool_reference(),
            tool_reference_text(),
        ),
        user_turn_row(
            "anthropic tool_reference with no tool_name drops",
            P::AnthropicIngress,
            nameless_tool_reference(),
            &[("tool_reference", "message 0")],
        ),
        user_turn_row(
            "anthropic tool_reference with an empty tool_name drops",
            P::AnthropicIngress,
            json!({"type": "tool_reference", "tool_name": ""}),
            &[("tool_reference", "message 0")],
        ),
        user_turn_row(
            "anthropic tool_reference with a blank tool_name drops",
            P::AnthropicIngress,
            json!({"type": "tool_reference", "tool_name": " \t"}),
            &[("tool_reference", "message 0")],
        ),
        translated_row(
            "anthropic tool_reference keeps a padded tool_name verbatim",
            P::AnthropicIngress,
            json!({"type": "tool_reference", "tool_name": " mcp_foo "}),
            text("Tool reference:  mcp_foo "),
        ),
        user_turn_row(
            "chat tool_reference forwards",
            P::OpenaiIngress,
            tool_reference(),
            &[],
        ),
        user_turn_row(
            "library tool_reference forwards",
            P::Library,
            tool_reference(),
            &[],
        ),
        Row {
            name: "two tool_references declare one rewrite",
            provenance: P::AnthropicIngress,
            input: vec![
                turn(Role::User, vec![tool_reference()]),
                plain(Role::Assistant, "ok"),
                turn(Role::User, vec![text("more"), tool_reference()]),
            ],
            wire: json!([
                {"role": "user", "content": [tool_reference_text()]},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": [text("more"), tool_reference_text()]},
            ]),
            dropped: &[],
            drop_delta: 0,
            removed_messages: &[],
            rewritten: true,
        },
        user_turn_row(
            "responses input_audio_x drops",
            P::ResponsesIngress,
            responses_audio_part(),
            &[("input_audio_x", "message 0")],
        ),
        past_refusal_row(
            "responses refusal in an assistant turn becomes text",
            P::ResponsesIngress,
            None,
        ),
        past_refusal_row(
            "responses input_audio_x beside a refusal still drops",
            P::ResponsesIngress,
            Some(responses_audio_part()),
        ),
        past_refusal_row("chat refusal part forwards", P::OpenaiIngress, None),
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
                    vec![tool_removal(), text("two"), nameless_tool_reference()],
                ),
            ],
            wire: json!([
                {"role": "user", "content": [text("one")]},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": [text("two")]},
            ]),
            dropped: &[
                ("tool_addition", "message 0"),
                ("tool_removal", "message 2"),
                ("tool_reference", "message 2"),
            ],
            drop_delta: 1,
            removed_messages: &[],
            rewritten: false,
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
            dropped: &[("tool_addition", "message 1")],
            drop_delta: 1,
            removed_messages: &["/messages/1"],
            rewritten: false,
        },
        Row {
            name: "later drops name the index before a removal",
            provenance: P::AnthropicIngress,
            input: vec![
                turn(Role::System, vec![tool_addition()]),
                turn(Role::User, vec![text("hi"), tool_removal()]),
            ],
            wire: json!([{"role": "user", "content": [text("hi")]}]),
            dropped: &[
                ("tool_addition", "message 0"),
                ("tool_removal", "message 1"),
            ],
            drop_delta: 1,
            removed_messages: &["/messages/0"],
            rewritten: false,
        },
        Row {
            name: "library document-only system turn is removed",
            provenance: P::Library,
            input: vec![
                plain(Role::User, "first"),
                turn(Role::System, vec![document()]),
                plain(Role::Assistant, "ok"),
            ],
            wire: json!([
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "ok"},
            ]),
            dropped: &[("document", "message 1")],
            drop_delta: 0,
            removed_messages: &["/messages/1"],
            rewritten: false,
        },
        Row {
            name: "already empty system turn is kept",
            provenance: P::AnthropicIngress,
            input: vec![
                plain(Role::User, "first"),
                turn(Role::System, vec![]),
                plain(Role::Assistant, "ok"),
            ],
            wire: json!([
                {"role": "user", "content": "first"},
                {"role": "system", "content": []},
                {"role": "assistant", "content": "ok"},
            ]),
            dropped: &[],
            drop_delta: 0,
            removed_messages: &[],
            rewritten: false,
        },
        Row {
            name: "anthropic known non-text blocks pass",
            provenance: P::AnthropicIngress,
            input: vec![turn(
                Role::User,
                vec![text("look"), image_url_part(), file_part()],
            )],
            wire: json!([{
                "role": "user",
                "content": [text("look"), image_url_part(), file_part()],
            }]),
            dropped: &[],
            drop_delta: 0,
            removed_messages: &[],
            rewritten: false,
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
    if run.declared_part_rewrites != usize::from(row.rewritten) {
        out.push(format!(
            "{name}: declared part rewrites {}",
            run.declared_part_rewrites
        ));
    }
    if run.declared_message_removals != row.removed_messages {
        out.push(format!(
            "{name}: declared message removals {:?}",
            run.declared_message_removals
        ));
    }
    let warned: Vec<(String, String)> = run
        .warns
        .iter()
        .map(|w| {
            (
                w.field("what").unwrap_or_default().to_owned(),
                w.field("context").unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let matches_row = warned.len() == row.dropped.len()
        && warned
            .iter()
            .zip(row.dropped)
            .all(|((what, context), (tag, expected))| what.contains(tag) && context == expected);
    if !matches_row {
        out.push(format!("{name}: WARN (what, context) {warned:?}"));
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

/// A canonical tool turn's part holding inline media outside a media slot
/// (a `file` part's `file_data`) becomes the placeholder text and the request
/// counts one drop; a file reference and plain string content are unchanged.
#[test]
fn a_tool_turn_part_holding_inline_media_becomes_the_placeholder() {
    use crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER;
    use crate::tool_result_blocks::fixture::{png_base64, strings_holding};

    let media_count = || {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| {
                e.lane == "openai-compat" && e.drop_class == "tool_result_media_unrepresentable"
            })
            .map_or(0, |e| e.drop_count)
    };
    let b64 = png_base64();
    let uri = format!("data:image/png;base64,{b64}");
    let tool = |content: MessageContent| Message {
        tool_call_id: Some("call_1".into()),
        ..message(Role::Tool, content)
    };
    let rows: Vec<(&str, Message, Value, u64)> = vec![
        (
            "inline file part",
            tool(MessageContent::Parts(
                serde_json::from_value(json!([
                    text("caf\u{e9}"),
                    {"type": "file", "file": {"filename": "a.png", "file_data": uri}}
                ]))
                .expect("parts decode"),
            )),
            json!([text("caf\u{e9}"), text(MEDIA_OMITTED_PLACEHOLDER)]),
            1,
        ),
        (
            "file reference",
            tool(MessageContent::Parts(
                serde_json::from_value(json!([file_part()])).expect("parts decode"),
            )),
            json!([file_part()]),
            0,
        ),
        (
            "whole string data uri",
            tool(MessageContent::Text(uri.clone())),
            json!(uri),
            0,
        ),
    ];
    for (name, msg, expected, expected_delta) in rows {
        // Arrange
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![msg].into(),
            ..Default::default()
        };
        let before = media_count();

        // Act
        let body = normalize(
            "test",
            &req,
            ReasoningDialect::Passthrough,
            HistoryReasoning::Auto,
            None,
        )
        .expect("normalize");

        // Assert
        assert_eq!(body["messages"][0]["content"], expected, "{name}: {body}");
        assert_eq!(media_count() - before, expected_delta, "{name}");
        if expected_delta == 1 {
            assert!(strings_holding(&body, &b64).is_empty(), "{name}: {body}");
        }
    }
}
