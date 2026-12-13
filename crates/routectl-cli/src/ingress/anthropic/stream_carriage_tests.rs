//! Re-emission of carried Anthropic upstream members and events, through the
//! real stream render, against chunks shaped as the Anthropic-API egress
//! builds them.

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect};
use routectl_core::{ChatChunk, ChunkChoice, ChunkDelta, OpaqueSseEvent, UpstreamMeta, UsageDelta};
use routectl_providers::anthropic_api::sse::SseState;
use serde_json::{Map, Value, json};

use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::{IngressAdapter, ResponseEdits, SseEvent};

use super::super::AnthropicStreamState;
use super::super::stream::render_chunk_declared;
use super::{
    MESSAGE_DELTA_DELTA_KEYS, MESSAGE_DELTA_KEYS, MESSAGE_DELTA_USAGE_KEYS, THINKING_DELTA_KEYS,
};

fn members(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn extras(event_type: &str, index: Option<u32>, value: Value) -> OpaqueSseEvent {
    OpaqueSseEvent::KnownEventExtras {
        event_type: event_type.into(),
        upstream_index: index,
        members: members(value),
    }
}

/// A chunk carrying `opaque`, stamped as parsed from an Anthropic body when
/// it carries anything, the way the Anthropic-API egress builds it.
fn carrier(opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    let upstream_meta = (!opaque.is_empty())
        .then(|| UpstreamMeta::default().with_wire_dialect(IngressDialect::Anthropic));
    ChatChunk {
        id: "msg_1".into(),
        model: "m".into(),
        opaque_events: opaque,
        upstream_meta,
        ..Default::default()
    }
}

fn with_delta(delta: ChunkDelta, opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta,
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..carrier(opaque)
    }
}

fn role(opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    with_delta(
        ChunkDelta {
            role: Some(routectl_core::Role::Assistant),
            ..Default::default()
        },
        opaque,
    )
}

fn text(t: &str) -> ChatChunk {
    with_delta(
        ChunkDelta {
            content: Some(t.into()),
            ..Default::default()
        },
        Vec::new(),
    )
}

fn tool(args: &str) -> ChatChunk {
    with_delta(
        ChunkDelta {
            tool_calls: Some(vec![
                json!({"index": 0, "id": "toolu_1", "type": "function",
                                         "function": {"name": "lookup", "arguments": args}}),
            ]),
            ..Default::default()
        },
        Vec::new(),
    )
}

fn closing(opaque: Vec<OpaqueSseEvent>) -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta::default(),
            finish_reason: Some("tool_calls".into()),
            matched_stop_sequence: None,
        }],
        usage: Some(UsageDelta {
            prompt_tokens: Some(3),
            completion_tokens: Some(1),
            ..Default::default()
        }),
        ..carrier(opaque)
    }
}

/// The egress's chunks for a tool-use stream carrying every kind of member
/// and event, one chunk per upstream event, in upstream order.
fn carried_tool_stream() -> Vec<ChatChunk> {
    vec![
        role(vec![extras(
            "message_start",
            None,
            json!({"container": {"id": "cntr_1"}, "context_management": {"applied_edits": []}}),
        )]),
        {
            let mut start = tool("");
            start.opaque_events = vec![extras(
                "content_block_start",
                Some(0),
                json!({"type": "tool_use", "caller": {"type": "direct"}}),
            )];
            start.upstream_meta =
                Some(UpstreamMeta::default().with_wire_dialect(IngressDialect::Anthropic));
            start
        },
        tool("{}"),
        carrier(vec![OpaqueSseEvent::UnknownBlockDelta {
            upstream_index: 0,
            delta: json!({"type": "future_delta", "x": "\u{e9}"}),
        }]),
        carrier(vec![extras("content_block_stop", Some(0), json!({}))]),
        carrier(vec![OpaqueSseEvent::UnknownEvent {
            event_type: "future_event".into(),
            event: json!({"type": "future_event", "payload": {"n": 1}}),
        }]),
        closing(vec![extras(
            "message_delta",
            None,
            json!({"delta": {"stop_details": {"type": "x"}, "container": {"id": "cntr_1"}},
                   "context_management": {"applied_edits": [{"n": 1}]}}),
        )]),
    ]
}

fn render(chunks: Vec<ChatChunk>) -> (Vec<SseEvent>, ResponseEdits) {
    let mut state = AnthropicStreamState::default();
    render_into(&mut state, chunks)
}

fn render_into(
    state: &mut AnthropicStreamState,
    chunks: Vec<ChatChunk>,
) -> (Vec<SseEvent>, ResponseEdits) {
    let mut edits = ResponseEdits::recording();
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(render_chunk_declared(chunk, state, &mut edits).expect("renders"));
    }
    events.extend(AnthropicIngress.render_eos(state));
    (events, edits)
}

fn payload(event: &SseEvent) -> Value {
    serde_json::from_str(&event.data).expect("event data is JSON")
}

fn named<'a>(events: &'a [SseEvent], name: &str) -> Vec<&'a SseEvent> {
    events
        .iter()
        .filter(|e| e.event.as_deref() == Some(name))
        .collect()
}

#[test]
fn message_start_and_message_delta_take_their_carried_members() {
    // Arrange + Act
    let (events, _) = render(carried_tool_stream());

    // Assert
    let start = payload(named(&events, "message_start")[0]);
    assert_eq!(start["message"]["container"]["id"], "cntr_1");
    assert_eq!(
        start["message"]["context_management"]["applied_edits"],
        json!([])
    );
    let delta = payload(named(&events, "message_delta")[0]);
    assert_eq!(delta["delta"]["stop_details"]["type"], "x");
    assert_eq!(delta["delta"]["container"]["id"], "cntr_1");
    assert_eq!(delta["delta"]["stop_reason"], "tool_use");
    assert_eq!(
        delta["context_management"],
        json!({"applied_edits": [{"n": 1}]}),
        "top-level members stay at the top level"
    );
    assert!(
        delta["delta"].get("context_management").is_none(),
        "{delta}"
    );
}

#[test]
fn a_tool_use_start_takes_its_members_and_its_unknown_delta_follows_the_input() {
    // Arrange + Act
    let (events, _) = render(carried_tool_stream());

    // Assert
    let start = payload(named(&events, "content_block_start")[0]);
    assert_eq!(start["content_block"]["caller"]["type"], "direct");
    assert_eq!(start["content_block"]["id"], "toolu_1");
    let deltas: Vec<Value> = named(&events, "content_block_delta")
        .into_iter()
        .map(payload)
        .collect();
    assert_eq!(deltas.len(), 2, "{deltas:?}");
    assert_eq!(deltas[0]["delta"]["type"], "input_json_delta");
    assert_eq!(
        deltas[1]["delta"],
        json!({"type": "future_delta", "x": "\u{e9}"})
    );
    assert_eq!(deltas[1]["index"], start["index"], "the render's own index");
}

#[test]
fn an_unknown_event_is_emitted_under_its_own_name_in_order() {
    // Arrange + Act
    let (events, _) = render(carried_tool_stream());

    // Assert
    let order: Vec<&str> = events.iter().filter_map(|e| e.event.as_deref()).collect();
    assert_eq!(
        order,
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "future_event",
            "message_delta",
            "message_stop",
        ]
    );
    assert_eq!(
        payload(named(&events, "future_event")[0])["payload"]["n"],
        1
    );
}

#[test]
fn a_text_block_start_and_its_unknown_delta_ride_in_upstream_order() {
    // Arrange
    let chunks = vec![
        role(Vec::new()),
        carrier(vec![extras(
            "content_block_start",
            Some(0),
            json!({"type": "text", "citations": []}),
        )]),
        carrier(vec![OpaqueSseEvent::UnknownBlockDelta {
            upstream_index: 0,
            delta: json!({"type": "citations_delta", "citation": {"n": 1}}),
        }]),
        text("ok"),
        carrier(vec![extras("content_block_stop", Some(0), json!({}))]),
        carrier(vec![OpaqueSseEvent::UnknownEvent {
            event_type: "future_event".into(),
            event: json!({"type": "future_event"}),
        }]),
        closing(Vec::new()),
    ];

    // Act
    let (events, _) = render(chunks);

    // Assert
    let order: Vec<String> = events
        .iter()
        .map(|e| {
            let data = payload(e);
            let delta_type = data["delta"]["type"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            format!("{}:{delta_type}", e.event.as_deref().unwrap_or_default())
        })
        .collect();
    assert_eq!(
        order,
        [
            "message_start:",
            "content_block_start:",
            "content_block_delta:citations_delta",
            "content_block_delta:text_delta",
            "content_block_stop:",
            "future_event:",
            "message_delta:",
            "message_stop:",
        ]
    );
    let start = payload(named(&events, "content_block_start")[0]);
    assert_eq!(start["content_block"]["citations"], json!([]));
}

#[test]
fn a_render_member_wins_over_a_carried_member_of_the_same_name() {
    // Arrange
    let chunks = vec![
        role(vec![extras(
            "message_start",
            None,
            json!({"role": "user", "container": {"id": "c"}}),
        )]),
        text("ok"),
        closing(vec![extras(
            "message_delta",
            None,
            json!({"delta": {"stop_reason": "refusal", "stop_details": {}}}),
        )]),
    ];

    // Act
    let (events, _) = render(chunks);

    // Assert
    let start = payload(named(&events, "message_start")[0]);
    assert_eq!(start["message"]["role"], "assistant");
    let delta = payload(named(&events, "message_delta")[0]);
    assert_eq!(delta["delta"]["stop_reason"], "tool_use");
    assert_eq!(delta["delta"]["stop_details"], json!({}));
}

/// Render `chunks` after the warm-hold early frame already sent the
/// stream's `message_start`.
fn render_warm_held(chunks: Vec<ChatChunk>) -> (Vec<SseEvent>, ResponseEdits) {
    let mut state = AnthropicStreamState::default();
    let early = AnthropicIngress.early_frame(&mut state);
    assert_eq!(early.len(), 1, "the early frame is the message_start");
    let (events, edits) = render_into(&mut state, chunks);
    assert!(
        named(&events, "message_start").is_empty(),
        "no second message_start"
    );
    (events, edits)
}

fn removed_paths(edits: &ResponseEdits) -> Vec<&str> {
    edits
        .as_slice()
        .iter()
        .filter(|e| e.kind() == EditKind::Remove)
        .map(|e| e.path())
        .collect()
}

fn closing_delta(events: &[SseEvent]) -> Value {
    let deltas = named(events, "message_delta");
    assert_eq!(deltas.len(), 1, "{events:?}");
    payload(deltas[0])
}

#[test]
fn late_message_start_members_reach_the_client_on_the_closing_message_delta() {
    // Arrange
    let chunks = vec![
        role(vec![extras(
            "message_start",
            None,
            json!({"container": {"id": "cntr_1"}, "diagnostics": {"cache": "miss"}}),
        )]),
        text("ok"),
        closing(Vec::new()),
    ];

    // Act
    let ((events, edits), withheld) = counting_withheld(|| render_warm_held(chunks));

    // Assert
    let delta = closing_delta(&events);
    assert_eq!(delta["container"], json!({"id": "cntr_1"}), "{delta}");
    assert_eq!(delta["diagnostics"], json!({"cache": "miss"}), "{delta}");
    assert_eq!(delta["delta"]["stop_reason"], "tool_use");
    assert!(removed_paths(&edits).is_empty(), "{:?}", edits.as_slice());
    assert_eq!(withheld, 0);
}

/// Upstream events through the Anthropic-API parser a same-dialect client
/// gets, one chunk per event that produced one.
fn parsed(events: &[Value]) -> Vec<ChatChunk> {
    let mut state = SseState::default().with_unmodeled_carriage();
    events
        .iter()
        .filter_map(|event| {
            state
                .parse_event("test", &event.to_string())
                .expect("event parses")
        })
        .collect()
}

/// The warm-hold shape of a live stream: placeholder nulls on the
/// `message_start`, the real values on the `message_delta`.
#[test]
fn a_warm_held_stream_gives_the_client_the_message_delta_values_over_start_nulls() {
    // Arrange
    let upstream = [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0},
            "container": null, "context_management": null}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null,
                         "container": {"id": "cntr_1"}},
               "context_management": {"applied_edits": [{"n": 1}]},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];

    // Act
    let (events, edits) = render_warm_held(parsed(&upstream));

    // Assert
    let delta = closing_delta(&events);
    assert_eq!(
        delta["delta"]["container"],
        json!({"id": "cntr_1"}),
        "{delta}"
    );
    assert!(
        delta.get("container").is_none(),
        "a start null restated in delta is superseded: {delta}"
    );
    assert_eq!(
        delta["context_management"],
        json!({"applied_edits": [{"n": 1}]}),
        "{delta}"
    );
    assert!(removed_paths(&edits).is_empty(), "{:?}", edits.as_slice());
}

#[test]
fn the_message_delta_top_level_wins_over_a_late_start_member_and_the_render_over_both() {
    // Arrange
    let chunks = vec![
        role(vec![extras(
            "message_start",
            None,
            json!({"context_management": {"from": "start"}, "only_start": 1,
                   "stop_reason": "start"}),
        )]),
        text("ok"),
        closing(vec![extras(
            "message_delta",
            None,
            json!({"context_management": {"from": "delta"}, "usage": {"output_tokens": 99},
                   "delta": {"stop_reason": "refusal"}}),
        )]),
    ];

    // Act
    let (events, _) = render_warm_held(chunks);

    // Assert
    let delta = closing_delta(&events);
    assert_eq!(
        delta["context_management"],
        json!({"from": "delta"}),
        "{delta}"
    );
    assert_eq!(delta["only_start"], 1, "{delta}");
    assert_eq!(delta["delta"]["stop_reason"], "tool_use", "{delta}");
    assert!(delta.get("stop_reason").is_none(), "{delta}");
    assert_eq!(delta["usage"]["output_tokens"], 1, "{delta}");
}

/// A carried top-level `type`, `delta` or `usage` never displaces the
/// render's own, including a `usage` the render's `message_delta` omits.
#[test]
fn the_render_message_delta_keys_win_over_carried_top_level_members() {
    // Arrange
    let carried = |late: Value| {
        vec![
            role(vec![extras("message_start", None, late)]),
            text("ok"),
            with_delta(
                ChunkDelta::default(),
                vec![extras(
                    "message_delta",
                    None,
                    json!({"type": "forged", "delta": "flat", "usage": {"output_tokens": 99},
                           "kept": true}),
                )],
            ),
            {
                let mut finish = with_delta(ChunkDelta::default(), Vec::new());
                finish.choices[0].finish_reason = Some("stop".into());
                finish
            },
        ]
    };
    let rows = [
        ("no late start members", json!({})),
        (
            "late start members of the same names",
            json!({"type": "forged", "delta": "flat", "usage": {"output_tokens": 99}}),
        ),
    ];
    for (row, late) in rows {
        // Act
        let (events, _) = render_warm_held(carried(late));

        // Assert
        let delta = closing_delta(&events);
        assert_eq!(delta["type"], "message_delta", "{row}: {delta}");
        assert_eq!(delta["delta"]["stop_reason"], "end_turn", "{row}: {delta}");
        assert!(delta.get("usage").is_none(), "{row}: {delta}");
        assert_eq!(delta["kept"], true, "{row}: {delta}");
    }
}

#[test]
fn late_start_members_of_a_stream_with_no_message_delta_are_withheld_declared_and_counted() {
    // Arrange
    let before = withheld_count();
    let mut state = AnthropicStreamState::default();
    let _ = AnthropicIngress.early_frame(&mut state);
    let mut edits = ResponseEdits::recording();
    let chunk = role(vec![extras(
        "message_start",
        None,
        json!({"container": {"id": "cntr_1"}, "context_management": {}}),
    )]);

    // Act
    let (events, withheld) = counting_withheld(|| {
        let mut events = render_chunk_declared(chunk, &mut state, &mut edits).expect("renders");
        events.extend(AnthropicIngress.render_eos_declared(&mut state, &mut edits));
        events
    });

    // Assert
    assert!(named(&events, "message_delta").is_empty(), "{events:?}");
    assert!(
        !events.iter().any(|e| e.data.contains("cntr_1")),
        "{events:?}"
    );
    assert_eq!(removed_paths(&edits), ["/container", "/context_management"]);
    assert_eq!(withheld, 1);
    assert!(withheld_count() > before);
}

#[test]
fn a_stream_with_no_start_members_after_the_early_frame_counts_nothing() {
    // Arrange
    let mut state = AnthropicStreamState::default();
    let _ = AnthropicIngress.early_frame(&mut state);

    // Act
    let ((_, edits), withheld) =
        counting_withheld(|| render_into(&mut state, vec![role(Vec::new()), text("ok")]));

    // Assert
    assert!(removed_paths(&edits).is_empty(), "{:?}", edits.as_slice());
    assert_eq!(withheld, 0);
}

/// The reserved key lists are what `emit_message_delta` writes when every
/// optional member is present.
#[test]
fn the_message_delta_reserved_keys_are_what_the_render_writes() {
    // Arrange
    let usage = UsageDelta {
        prompt_tokens: Some(3),
        completion_tokens: Some(1),
        cache_creation_input_tokens: Some(1),
        cache_read_input_tokens: Some(1),
        cache_creation: Some(routectl_core::CacheCreation::from_lifetimes([(300, 1)])),
        server_tool_use: Some(json!({"web_search_requests": 1})),
        ..Default::default()
    };
    let mut events = Vec::new();

    // Act
    super::super::stream::emit_message_delta(
        Some("stop"),
        Some("END"),
        Some(&usage),
        None,
        &mut events,
        &mut ResponseEdits::default(),
    );

    // Assert
    let delta = payload(&events[0]);
    let keys = |value: &Value| -> std::collections::BTreeSet<String> {
        value.as_object().expect("object").keys().cloned().collect()
    };
    let reserved = |list: &[&str]| -> std::collections::BTreeSet<String> {
        list.iter().map(|k| (*k).to_owned()).collect()
    };
    assert_eq!(keys(&delta), reserved(MESSAGE_DELTA_KEYS));
    assert_eq!(keys(&delta["delta"]), reserved(MESSAGE_DELTA_DELTA_KEYS));
    assert_eq!(keys(&delta["usage"]), reserved(MESSAGE_DELTA_USAGE_KEYS));
}

/// A closing chunk whose usage carries `members`, stamped as parsed from
/// `dialect`, the way the Anthropic-API egress builds it.
fn closing_with_usage_members(carried: Value, dialect: Option<IngressDialect>) -> ChatChunk {
    let mut chunk = closing(Vec::new());
    let usage = chunk.usage.as_mut().expect("closing usage");
    usage.cache_creation_input_tokens = Some(2);
    usage.cache_creation = Some(routectl_core::CacheCreation::from_lifetimes([(300, 2)]));
    usage.extras = members(carried);
    chunk.upstream_meta = dialect.map(|d| UpstreamMeta::default().with_wire_dialect(d));
    chunk
}

/// The closing usage of an Anthropic-parsed stream takes its carried
/// members after the typed ones, on the inline and the deferred close
/// alike: a carried `cache_creation`, cache-lifetime member or token
/// count never replaces or adds to what the render writes.
#[test]
fn message_delta_usage_takes_carried_members_under_the_typed_ones() {
    // Arrange
    let carried = json!({
        "output_tokens_details": {"thinking_tokens": 0},
        "speed": "standard",
        "cache_creation": {"ephemeral_1h_input_tokens": 99},
        "ephemeral_5m_input_tokens": 99,
        "output_tokens": 99,
    });
    let deferred = || {
        let mut finish = closing(Vec::new());
        finish.usage = None;
        let mut usage_only =
            closing_with_usage_members(carried.clone(), Some(IngressDialect::Anthropic));
        usage_only.choices.clear();
        vec![role(Vec::new()), finish, usage_only]
    };
    let untyped_cache = || {
        let mut chunk =
            closing_with_usage_members(carried.clone(), Some(IngressDialect::Anthropic));
        let usage = chunk.usage.as_mut().expect("closing usage");
        usage.cache_creation_input_tokens = None;
        usage.cache_creation = None;
        vec![role(Vec::new()), chunk]
    };
    let typed_split = json!({"ephemeral_5m_input_tokens": 2});
    let rows: [(&str, Vec<ChatChunk>, Option<&Value>); 3] = [
        (
            "inline",
            vec![
                role(Vec::new()),
                closing_with_usage_members(carried.clone(), Some(IngressDialect::Anthropic)),
            ],
            Some(&typed_split),
        ),
        ("deferred", deferred(), Some(&typed_split)),
        ("typed cache absent", untyped_cache(), None),
    ];

    for (name, chunks, expected_split) in rows {
        // Act
        let (events, _) = render(chunks);

        // Assert
        let deltas = named(&events, "message_delta");
        assert_eq!(deltas.len(), 1, "{name}");
        let usage = &payload(deltas[0])["usage"];
        assert_eq!(
            usage["output_tokens_details"],
            json!({"thinking_tokens": 0}),
            "{name}: {usage}"
        );
        assert_eq!(usage["speed"], "standard", "{name}");
        assert_eq!(
            usage.get("cache_creation"),
            expected_split,
            "{name}: the typed cache_creation, or none, never the carried one"
        );
        assert!(
            usage.get("ephemeral_5m_input_tokens").is_none(),
            "{name}: a lifetime member stays inside cache_creation: {usage}"
        );
        assert_eq!(usage["output_tokens"], 1, "{name}: typed count wins");
    }
}

/// Usage members carried on a chunk not parsed from an Anthropic body never
/// reach the closing `message_delta`. Positive control: the stamped chunk's
/// do.
#[test]
fn message_delta_usage_carries_members_only_from_an_anthropic_body() {
    let rows = [
        ("unstamped", None, false),
        ("chat body", Some(IngressDialect::Chat), false),
        ("responses body", Some(IngressDialect::Responses), false),
        ("anthropic body", Some(IngressDialect::Anthropic), true),
    ];
    for (name, dialect, expected) in rows {
        // Arrange
        let chunk = closing_with_usage_members(json!({"sentinel_usage": 1}), dialect);

        // Act
        let (events, _) = render(vec![role(Vec::new()), chunk]);

        // Assert
        let usage = &payload(named(&events, "message_delta")[0])["usage"];
        assert_eq!(
            usage.get("sentinel_usage").is_some(),
            expected,
            "{name}: {usage}"
        );
    }
}

#[test]
fn a_carried_chunk_after_message_stop_is_dropped_like_any_straggler() {
    // Arrange
    let mut chunks = carried_tool_stream();
    chunks.push(carrier(vec![OpaqueSseEvent::UnknownEvent {
        event_type: "late_event".into(),
        event: json!({"type": "late_event"}),
    }]));

    // Act
    let (events, _) = render(chunks);

    // Assert
    assert!(named(&events, "late_event").is_empty());
    assert_eq!(
        events.last().and_then(|e| e.event.as_deref()),
        Some("message_stop")
    );
}

#[test]
fn an_unknown_event_name_that_is_not_a_token_is_not_emitted() {
    // Arrange
    let chunks = vec![
        role(Vec::new()),
        carrier(vec![OpaqueSseEvent::UnknownEvent {
            event_type: "bad\nname".into(),
            event: json!({"type": "bad\nname"}),
        }]),
        text("ok"),
    ];

    // Act
    let (events, _) = render(chunks);

    // Assert
    assert!(events.iter().all(|e| !e.data.contains("bad")), "{events:?}");
}

/// The census count of streams that withheld members. Shared by every test
/// in the process and only ever rises, so a test reads it as a lower bound
/// and takes its own exact count from [`counting_withheld`].
fn withheld_count() -> u64 {
    routectl_providers::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == "anthropic" && e.drop_class == "unknown_member_withheld")
        .map_or(0, |e| e.drop_count)
}

/// Run `act` and return its result with how many times it counted a stream
/// as withholding members, read from the event the count logs on this
/// thread.
fn counting_withheld<T>(act: impl FnOnce() -> T) -> (T, usize) {
    let mut out = None;
    let logged = routectl_testkit::capture_events(|| out = Some(act()));
    let counted = logged
        .iter()
        .filter(|e| {
            e.target.ends_with("ingress::anthropic::stream_carriage")
                && e.field("withheld").is_some()
        })
        .count();
    (out.expect("act ran"), counted)
}

/// Carried events on a chunk not parsed from an Anthropic body never reach
/// an Anthropic client: no unknown event, no unknown block delta, no
/// message_start member. Positive control: the stamped chunk's do.
#[test]
fn carried_events_render_only_from_an_anthropic_body() {
    let rows = [
        ("unstamped", None, false),
        ("responses body", Some(IngressDialect::Responses), false),
        ("chat body", Some(IngressDialect::Chat), false),
        ("anthropic body", Some(IngressDialect::Anthropic), true),
    ];
    for (name, dialect, expected) in rows {
        // Arrange
        let stamp = |mut chunk: ChatChunk| {
            chunk.upstream_meta = dialect.map(|d| UpstreamMeta::default().with_wire_dialect(d));
            chunk
        };
        let chunks = vec![
            stamp(role(vec![extras(
                "message_start",
                None,
                json!({"zz_start_member": 1}),
            )])),
            text("ok"),
            stamp(carrier(vec![
                OpaqueSseEvent::UnknownEvent {
                    event_type: "zz_future_event".into(),
                    event: json!({"type": "zz_future_event"}),
                },
                OpaqueSseEvent::UnknownBlockDelta {
                    upstream_index: 0,
                    delta: json!({"type": "zz_future_delta"}),
                },
            ])),
        ];

        // Act
        let (events, _) = render(chunks);

        // Assert
        let wire: String = events.iter().map(|e| e.data.as_str()).collect();
        assert_eq!(wire.contains("zz_start_member"), expected, "{name}: {wire}");
        assert_eq!(wire.contains("zz_future_event"), expected, "{name}: {wire}");
        if !expected {
            assert!(!wire.contains("zz_future_delta"), "{name}: {wire}");
        }
    }
}

/// Upstream frames for `count` tool_use blocks, each carrying `caller` and
/// closed by its own `content_block_stop` before the next one starts.
fn tool_use_frames_with_caller(count: u32) -> Vec<Value> {
    let mut frames = vec![json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "content": [], "stop_reason": null, "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 0}}})];
    for index in 0..count {
        frames.extend([
            json!({"type": "content_block_start", "index": index,
                   "content_block": {"type": "tool_use", "id": format!("toolu_{index}"),
                                     "name": "lookup", "input": {},
                                     "caller": {"type": "direct", "n": index}}}),
            json!({"type": "content_block_delta", "index": index,
                   "delta": {"type": "input_json_delta", "partial_json": "{}"}}),
            json!({"type": "content_block_stop", "index": index}),
        ]);
    }
    frames.extend([
        json!({"type": "message_delta",
               "delta": {"stop_reason": "tool_use", "stop_sequence": null},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]);
    frames
}

#[test]
fn every_streamed_tool_use_block_keeps_its_own_caller() {
    for count in [2_u32, 3] {
        // Arrange
        let upstream = tool_use_frames_with_caller(count);

        // Act
        let (events, _) = render(parsed(&upstream));

        // Assert
        let starts: Vec<Value> = named(&events, "content_block_start")
            .into_iter()
            .map(payload)
            .collect();
        let blocks: Vec<(Value, Value)> = starts
            .iter()
            .map(|s| {
                (
                    s["content_block"]["id"].clone(),
                    s["content_block"]["caller"].clone(),
                )
            })
            .collect();
        let expected: Vec<(Value, Value)> = (0..count)
            .map(|n| {
                (
                    json!(format!("toolu_{n}")),
                    json!({"type": "direct", "n": n}),
                )
            })
            .collect();
        assert_eq!(blocks, expected, "{count} blocks: {starts:?}");
    }
}

#[test]
fn every_tool_use_block_of_a_complete_answer_keeps_its_own_caller() {
    // Arrange
    let raw = json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
        "content": [
            {"type": "tool_use", "id": "toolu_0", "name": "lookup", "input": {},
             "caller": {"type": "direct", "n": 0}},
            {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {},
             "caller": {"type": "direct", "n": 1}},
        ],
        "stop_reason": "tool_use", "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1}
    });
    let resp =
        routectl_providers::anthropic_api::response::normalize("test", raw).expect("normalizes");

    // Act
    let body = AnthropicIngress
        .render_response_value(resp)
        .expect("renders");

    // Assert
    let callers: Vec<&Value> = body["content"]
        .as_array()
        .expect("content array")
        .iter()
        .map(|block| &block["caller"])
        .collect();
    assert_eq!(
        callers,
        vec![
            &json!({"type": "direct", "n": 0}),
            &json!({"type": "direct", "n": 1})
        ],
        "{body}"
    );
}

/// An Anthropic stream whose opening usage carries members no typed field
/// models.
fn stream_with_opening_usage_members(close_with_usage: bool) -> Vec<Value> {
    let mut message_delta = json!({"type": "message_delta",
        "delta": {"stop_reason": "end_turn", "stop_sequence": null}});
    if close_with_usage {
        message_delta["usage"] = json!({"output_tokens": 1});
    }
    vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0,
                      "service_tier": "standard", "speed": "fast", "inference_geo": "us"}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        message_delta,
        json!({"type": "message_stop"}),
    ]
}

const OPENING_USAGE_MEMBERS: [(&str, &str); 3] = [
    ("service_tier", "standard"),
    ("speed", "fast"),
    ("inference_geo", "us"),
];

#[test]
fn opening_usage_members_reach_the_message_start_usage() {
    // Arrange
    let chunks = parsed(&stream_with_opening_usage_members(true));

    // Act
    let (events, _) = render(chunks);

    // Assert
    let start = payload(named(&events, "message_start")[0]);
    let usage = &start["message"]["usage"];
    for (member, value) in OPENING_USAGE_MEMBERS {
        assert_eq!(usage[member], value, "{member}: {usage}");
    }
    assert_eq!(usage["input_tokens"], 3, "{usage}");
    for member in ["service_tier", "speed", "inference_geo"] {
        assert!(start["message"].get(member).is_none(), "{member}: {start}");
    }
}

/// A carried opening usage member named like a count the render writes, or
/// a cache-lifetime member, never replaces or adds to the render's usage.
#[test]
fn a_render_usage_count_wins_over_a_carried_opening_usage_member() {
    // Arrange
    let chunks = vec![
        role(vec![extras(
            "message_start",
            None,
            json!({"usage": {"input_tokens": 999, "output_tokens": 999,
                             "cache_read_input_tokens": 999,
                             "ephemeral_5m_input_tokens": 9, "speed": "fast"}}),
        )]),
        text("ok"),
        closing(Vec::new()),
    ];
    let mut state = AnthropicStreamState {
        input_tokens_estimate: 3,
        ..Default::default()
    };

    // Act
    let (events, _) = render_into(&mut state, chunks);

    // Assert
    let usage = &payload(named(&events, "message_start")[0])["message"]["usage"];
    assert_eq!(
        usage,
        &json!({"input_tokens": 3, "output_tokens": 0, "speed": "fast"}),
        "{usage}"
    );
}

/// A `message_start` whose usage members arrive after the warm-hold early
/// frame gives them to the closing `message_delta.usage`, not to its top
/// level.
#[test]
fn late_opening_usage_members_reach_the_closing_message_delta_usage() {
    // Arrange
    let chunks = parsed(&stream_with_opening_usage_members(true));

    // Act
    let ((events, edits), withheld) = counting_withheld(|| render_warm_held(chunks));

    // Assert
    let delta = closing_delta(&events);
    for (member, value) in OPENING_USAGE_MEMBERS {
        assert_eq!(delta["usage"][member], value, "{member}: {delta}");
        assert!(delta.get(member).is_none(), "{member}: {delta}");
    }
    assert_eq!(delta["usage"]["output_tokens"], 1, "{delta}");
    assert!(removed_paths(&edits).is_empty(), "{:?}", edits.as_slice());
    assert_eq!(withheld, 0);
}

/// Late opening usage members with no closing usage to carry them do not
/// reach the client and are not declared, so the wire check reports them;
/// the stream is counted once. Whether the stream closes with a usage-less
/// `message_delta` or with none at all, no `usage` object is made up to
/// hold them. A late top-level member is still declared.
#[test]
fn late_opening_usage_members_with_no_closing_usage_are_reported_not_declared() {
    let usage_less_close = || {
        let mut finish = closing(Vec::new());
        finish.usage = None;
        finish
    };
    // (row, chunks after the opening, message_delta expected)
    let rows: [(&str, Vec<ChatChunk>, usize); 2] = [
        ("usage-less message_delta", vec![usage_less_close()], 1),
        ("no message_delta", vec![text("ok")], 0),
    ];
    for (row, rest, deltas) in rows {
        // Arrange
        let before = withheld_count();
        let mut chunks = vec![role(vec![extras(
            "message_start",
            None,
            json!({"usage": {"service_tier": "standard", "speed": "fast"},
                   "container": {"id": "cntr_1"}}),
        )])];
        chunks.extend(rest);
        let mut state = AnthropicStreamState::default();
        let _ = AnthropicIngress.early_frame(&mut state);
        let mut edits = ResponseEdits::recording();

        // Act
        let (events, withheld) = counting_withheld(|| {
            let mut events = Vec::new();
            for chunk in chunks {
                events
                    .extend(render_chunk_declared(chunk, &mut state, &mut edits).expect("renders"));
            }
            events.extend(AnthropicIngress.render_eos_declared(&mut state, &mut edits));
            events
        });

        // Assert
        assert_eq!(named(&events, "message_delta").len(), deltas, "{row}");
        for member in ["service_tier", "speed"] {
            assert!(
                !events.iter().any(|e| e.data.contains(member)),
                "{row}: {member}: {events:?}"
            );
        }
        let usage_less = named(&events, "message_delta")
            .iter()
            .all(|delta| payload(delta).get("usage").is_none());
        assert!(usage_less, "{row}: no usage object made up: {events:?}");
        let expected_removed: &[&str] = if deltas == 0 { &["/container"] } else { &[] };
        assert_eq!(removed_paths(&edits), expected_removed, "{row}");
        assert_eq!(withheld, 1, "{row}");
        assert!(withheld_count() > before, "{row}");
    }
}

/// The closing usage's own member wins over a late opening usage member of
/// the same name: the closing value is the later one.
#[test]
fn the_closing_usage_member_wins_over_a_late_opening_usage_member() {
    // Arrange
    let chunks = vec![
        role(vec![extras(
            "message_start",
            None,
            json!({"usage": {"service_tier": "standard", "speed": "fast"}}),
        )]),
        text("ok"),
        closing_with_usage_members(
            json!({"service_tier": "priority"}),
            Some(IngressDialect::Anthropic),
        ),
    ];

    // Act
    let (events, _) = render_warm_held(chunks);

    // Assert
    let usage = &closing_delta(&events)["usage"];
    assert_eq!(usage["service_tier"], "priority", "{usage}");
    assert_eq!(usage["speed"], "fast", "{usage}");
}

/// An Anthropic stream with one thinking block streamed in three
/// `thinking_delta` frames of `texts`, each carrying `estimated_tokens` 4 and
/// the first also `display`, then a text block.
fn thinking_frames_with_estimates(texts: [&str; 3]) -> Vec<Value> {
    let mut frames = vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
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

/// The `thinking_delta` payloads the client got, with their block index.
fn thinking_deltas(events: &[SseEvent]) -> Vec<Value> {
    named(events, "content_block_delta")
        .into_iter()
        .map(payload)
        .filter(|p| p["delta"]["type"] == "thinking_delta")
        .collect()
}

fn estimate_rewrites(edits: &ResponseEdits) -> Vec<(EditSite, &str)> {
    edits
        .as_slice()
        .iter()
        .filter(|e| e.kind() == EditKind::Rewrite && e.path().ends_with("estimated_tokens"))
        .map(|e| (e.site(), e.path()))
        .collect()
}

/// Several thinking frames give the client one thinking block whose one
/// `thinking_delta` carries the frames' summed `estimated_tokens`, declared;
/// with display omitted the frames carry no text and the delta's thinking
/// is empty.
#[test]
fn several_thinking_frames_give_one_thinking_delta_with_the_estimated_tokens_summed() {
    // (row, frame texts, thinking the client gets)
    let rows = [
        ("thinking shown", ["plan ", "the ", "work"], "plan the work"),
        ("display omitted", ["", "", ""], ""),
    ];
    for (row, texts, thinking) in rows {
        // Arrange
        let chunks = parsed(&thinking_frames_with_estimates(texts));

        // Act
        let (events, edits) = render(chunks);

        // Assert
        let starts: Vec<Value> = named(&events, "content_block_start")
            .into_iter()
            .map(payload)
            .filter(|p| p["content_block"]["type"] == "thinking")
            .collect();
        assert_eq!(starts.len(), 1, "{row}: {starts:?}");
        assert_eq!(
            thinking_deltas(&events),
            [json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": thinking,
                              "estimated_tokens": 12, "display": "omitted"}})],
            "{row}"
        );
        assert_eq!(
            estimate_rewrites(&edits),
            [(
                EditSite::ThinkingDeltaCoalesce,
                "/content/0/estimated_tokens"
            )],
            "{row}"
        );
    }
}

/// A thinking block whose frames carried members but no `estimated_tokens`
/// gets them on its delta and declares nothing.
#[test]
fn thinking_delta_members_without_an_estimate_declare_nothing() {
    // Arrange
    let mut frames = thinking_frames_with_estimates(["a", "b", "c"]);
    for frame in &mut frames {
        if let Some(delta) = frame.get_mut("delta").and_then(Value::as_object_mut) {
            delta.remove("estimated_tokens");
        }
    }

    // Act
    let (events, edits) = render(parsed(&frames));

    // Assert
    let deltas = thinking_deltas(&events);
    assert_eq!(deltas.len(), 1, "{deltas:?}");
    assert_eq!(deltas[0]["delta"]["display"], "omitted", "{deltas:?}");
    assert!(deltas[0]["delta"].get("estimated_tokens").is_none());
    assert!(
        estimate_rewrites(&edits).is_empty(),
        "{:?}",
        edits.as_slice()
    );
}

/// The egress's chunks for a thinking block of `thinking` whose folded
/// `thinking_delta` members are `members`, carried on its stop chunk.
fn carried_thinking_block(thinking: &str, members: Value) -> Vec<ChatChunk> {
    let detail = routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Text,
        id: Some("th_0".into()),
        format: Some("anthropic-claude-v1".into()),
        index: Some(0),
        payload: json!({"text": thinking, "signature": "sig"}),
    };
    vec![
        role(Vec::new()),
        carrier(vec![extras(
            "content_block_start",
            Some(0),
            json!({"type": "thinking"}),
        )]),
        with_delta(
            ChunkDelta {
                reasoning_details: vec![detail],
                ..Default::default()
            },
            vec![
                extras("content_block_delta", Some(0), members),
                extras("content_block_stop", Some(0), json!({})),
            ],
        ),
        text("ok"),
        closing(Vec::new()),
    ]
}

/// A carried member named like one the render's `thinking_delta` writes
/// never replaces the render's value, whether or not the block has text.
#[test]
fn a_carried_thinking_delta_member_never_replaces_the_render_type_or_thinking() {
    for text in ["plan", ""] {
        // Arrange
        let chunks = carried_thinking_block(
            text,
            json!({"type": "carried_type", "thinking": "carried", "estimated_tokens": 5}),
        );

        // Act
        let (events, _) = render(chunks);

        // Assert
        let deltas = thinking_deltas(&events);
        assert_eq!(
            deltas,
            [json!({"type": "content_block_delta", "index": 0,
                    "delta": {"type": "thinking_delta", "thinking": text,
                              "estimated_tokens": 5}})],
            "text {text:?}"
        );
    }
}

#[test]
fn the_thinking_delta_reserved_keys_are_what_the_render_writes() {
    // Arrange
    let chunks = carried_thinking_block("plan", json!({}));

    // Act
    let (events, _) = render(chunks);

    // Assert
    let deltas = thinking_deltas(&events);
    let mut keys: Vec<&str> = deltas[0]["delta"]
        .as_object()
        .expect("delta object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut reserved = THINKING_DELTA_KEYS.to_vec();
    keys.sort_unstable();
    reserved.sort_unstable();
    assert_eq!(keys, reserved);
}

/// The client document an Anthropic stream client assembles from `events`.
fn assembled(frames: impl IntoIterator<Item = (Option<String>, String)>) -> Value {
    use routectl_core::wire_check::{Assembled, SseFrame, StreamAssembler, StreamExit};
    let mut assembler = StreamAssembler::new(IngressDialect::Anthropic);
    for (event, data) in frames {
        assembler.push(SseFrame::new(event.as_deref(), &data));
    }
    match assembler.finish(StreamExit::Ended) {
        Assembled::Complete(document) => document,
        Assembled::Incomplete(reason) => panic!("stream did not assemble: {reason:?}"),
    }
}

/// The wire check finds nothing undeclared in the summed estimate, and
/// without the declaration reports exactly that change; a second change
/// beside it is still reported.
#[test]
fn the_wire_check_explains_the_summed_estimated_tokens_and_only_it() {
    use routectl_core::wire_check::{LaneClass, PathClass, diff};

    // Arrange
    let frames = thinking_frames_with_estimates(["plan ", "the ", "work"]);
    let upstream = assembled(
        frames
            .iter()
            .map(|f| (f["type"].as_str().map(str::to_owned), f.to_string())),
    );
    let (events, edits) = render(parsed(&frames));
    let client = assembled(events.into_iter().map(|e| (e.event, e.data)));
    let mut client_with_other_change = client.clone();
    client_with_other_change["content"][0]["display"] = json!("summarized");
    let findings = |output: &Value, edits: &[_]| -> Vec<(String, PathClass)> {
        diff(&upstream, output, LaneClass::Fidelity, edits)
            .findings
            .into_iter()
            .map(|f| (f.path.as_str().to_string(), f.class))
            .collect()
    };

    // Act
    let declared = findings(&client, edits.as_slice());
    let undeclared = findings(&client, &[]);
    let control = findings(&client_with_other_change, edits.as_slice());

    // Assert
    assert_eq!(declared, []);
    assert_eq!(
        undeclared,
        [(
            "/content/0/estimated_tokens".to_string(),
            PathClass::Changed
        )]
    );
    assert_eq!(
        control,
        [("/content/0/display".to_string(), PathClass::Changed)]
    );
}
