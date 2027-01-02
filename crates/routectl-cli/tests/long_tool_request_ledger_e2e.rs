//! A long tool-heavy conversation, end to end: a real routectl server, the
//! anthropic-api egress against a mock upstream, and the persisted row read
//! back.
//!
//! The conversation re-reads one file unchanged and another after an edit,
//! which is the content a trimmer would drop. The upstream must receive every
//! message of it, and the row must hold no trim measurement while the
//! calibration estimate, the minifier's counters and the cache decisions keep
//! their values. A caller's cache marker ahead of that JSON result must also
//! reach the upstream where the caller put it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_router::{
    AliasValue, CacheCapability, Config, ModelEntry, ProviderEntry, RetryPolicy,
};
use serde_json::{Value, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const UPSTREAM_MODEL: &str = "claude-sonnet-4-5";
const SESSION: &str = "long-tool-session";
const DIRECT_ALIAS: &str = "claude-direct";
const FALLBACK_ALIAS: &str = "claude-fallback";
const LARGE_REQUEST_TOKENS: i64 = 100_000;

/// The columns that held trim, duplicate and prefix-shift measurements.
const RETIRED_COLUMNS: [&str; 10] = [
    "would_trim_tokens",
    "would_trim_break_even_k",
    "would_trim_k_floor",
    "would_trim_shadow_misfire",
    "would_trim_dedup_tokens",
    "would_trim_supersession_tokens",
    "would_trim_path_units",
    "would_trim_path_extractable",
    "would_trim_recorder_version",
    "would_trim_context_fraction",
];

fn usage() -> Value {
    json!({
        "input_tokens": 400,
        "cache_creation_input_tokens": 50,
        "cache_read_input_tokens": 9000,
        "output_tokens": 7
    })
}

fn buffered_response() -> Value {
    json!({
        "id": "msg_01",
        "type": "message",
        "role": "assistant",
        "model": UPSTREAM_MODEL,
        "content": [{"type": "text", "text": "done"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": usage()
    })
}

fn streamed_response() -> String {
    [
        json!({"type": "message_start", "message": {
            "id": "msg_01", "type": "message", "role": "assistant", "content": [],
            "model": UPSTREAM_MODEL, "stop_reason": null, "stop_sequence": null,
            "usage": usage()}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "done"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 7}}),
        json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|event| {
        let name = event["type"].as_str().expect("an event type");
        format!("event: {name}\ndata: {event}\n\n")
    })
    .collect()
}

/// `/served` answers every turn; `/failing` answers none.
async fn start_upstream() -> MockServer {
    let upstream = MockServer::start().await;
    for (stream, template) in [
        (
            false,
            ResponseTemplate::new(200).set_body_json(buffered_response()),
        ),
        (
            true,
            ResponseTemplate::new(200).set_body_raw(streamed_response(), "text/event-stream"),
        ),
    ] {
        let served = Mock::given(method("POST")).and(path("/served/v1/messages"));
        let served = if stream {
            served.and(body_partial_json(json!({"stream": true})))
        } else {
            served
        };
        served
            .respond_with(template)
            .with_priority(if stream { 1 } else { 2 })
            .mount(&upstream)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/failing/v1/messages"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({
            "type": "error", "error": {"type": "api_error", "message": "down"}
        })))
        .mount(&upstream)
        .await;
    upstream
}

/// A routectl server reaching the served model directly under one alias and
/// behind a failing target under another, plus the path of its ledger.
async fn start_routectl(upstream: &MockServer) -> (String, std::path::PathBuf) {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    for name in ["served", "failing"] {
        let mut provider = ProviderEntry::anthropic_api(common::file_ref("k"))
            .with_base_url(format!("{}/{name}", upstream.uri()));
        provider.cache_capability = Some(CacheCapability::new(true, true));
        providers.insert(format!("p-{name}"), provider);
        models.insert(
            name.to_string(),
            ModelEntry::new(format!("p-{name}"), UPSTREAM_MODEL).with_context_window(1_000_000),
        );
    }
    let mut aliases = BTreeMap::new();
    aliases.insert(
        DIRECT_ALIAS.to_string(),
        AliasValue::Single("served".into()),
    );
    aliases.insert(
        FALLBACK_ALIAS.to_string(),
        AliasValue::Chain(vec!["failing".into(), "served".into()]),
    );
    let config = common::isolate_usage_db(Arc::new(Config {
        providers,
        models,
        aliases,
        retry,
        ..Default::default()
    }));
    let ledger = config.usage.db_path.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        routectl_cli::server::serve_on_listener(config, listener, None)
            .await
            .expect("server failed");
    });
    common::readiness::await_health(&base).await;
    (base, ledger)
}

fn read_call(id: &str, file: &str) -> Value {
    json!({"role": "assistant", "content": [
        {"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": file}}]})
}

fn read_result(id: &str, content: &str) -> Value {
    json!({"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": id, "content": content}]})
}

/// Four large file reads (one repeated unchanged, one repeated after an edit)
/// and a recent tail holding an indented JSON result, which dispatch minifies.
fn long_tool_messages() -> Vec<Value> {
    let unchanged = "same line\n".repeat(12_000);
    let before_edit = "old line\n".repeat(13_000);
    let after_edit = "new line\n".repeat(13_000);
    let mut messages = vec![
        json!({"role": "user", "content": "Tidy the two files."}),
        json!({"role": "assistant", "content": "Reading them."}),
        json!({"role": "user", "content": "Go on."}),
    ];
    for (id, file, content) in [
        ("toolu_1", "/src/a.rs", &unchanged),
        ("toolu_2", "/src/b.rs", &before_edit),
        ("toolu_3", "/src/a.rs", &unchanged),
        ("toolu_4", "/src/b.rs", &after_edit),
    ] {
        messages.push(read_call(id, file));
        messages.push(read_result(id, content));
    }
    for turn in 0..3 {
        messages.push(json!({"role": "assistant", "content": format!("Step {turn} is done.")}));
        messages.push(json!({"role": "user", "content": format!("Continue with step {turn}.")}));
    }
    messages.push(read_call("toolu_5", "/src/data.json"));
    messages.push(read_result("toolu_5", &indented_json()));
    messages
}

fn json_rows() -> Value {
    json!({"rows": (0..200).collect::<Vec<u32>>()})
}

fn indented_json() -> String {
    serde_json::to_string_pretty(&json_rows()).expect("indented json")
}

fn turn_body(alias: &str, stream: bool, messages: &[Value]) -> Value {
    json!({
        "model": alias,
        "max_tokens": 2048,
        "stream": stream,
        "system": [{"type": "text", "text": "You edit files."}],
        "tools": [{"name": "Read", "description": "Read a file.",
                   "input_schema": {"type": "object",
                                    "properties": {"file_path": {"type": "string"}}}}],
        "messages": messages
    })
}

async fn send_turn(base: &str, request_id: &str, alias: &str, stream: bool, messages: &[Value]) {
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/messages"))
        .header("x-request-id", request_id)
        .header("x-claude-code-session-id", SESSION)
        .json(&turn_body(alias, stream, messages))
        .send()
        .await
        .expect("request sent");
    assert_eq!(resp.status(), 200, "{request_id}");
    let _ = resp.text().await.expect("body");
}

/// Every column of the ledger row for `request_id`, once it lands.
async fn ledger_row(ledger: &std::path::Path, request_id: &str) -> BTreeMap<String, Value> {
    let deadline = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
    loop {
        if let Ok(db) = routectl_usage::open_readonly(ledger)
            && let Ok(row) = db.conn().query_row(
                "SELECT * FROM requests WHERE request_id = ?1",
                [request_id],
                |row| {
                    row.as_ref()
                        .column_names()
                        .enumerate()
                        .map(|(i, name)| {
                            let value = match row.get_ref(i)? {
                                rusqlite::types::ValueRef::Null => Value::Null,
                                rusqlite::types::ValueRef::Integer(n) => json!(n),
                                rusqlite::types::ValueRef::Real(n) => json!(n),
                                rusqlite::types::ValueRef::Text(t)
                                | rusqlite::types::ValueRef::Blob(t) => {
                                    json!(String::from_utf8_lossy(t))
                                }
                            };
                            Ok((name.to_string(), value))
                        })
                        .collect::<rusqlite::Result<BTreeMap<_, _>>>()
                },
            )
        {
            return row;
        }
        assert!(Instant::now() < deadline, "row {request_id} never landed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The messages of `body` with every cache marker removed.
fn unmarked_messages(body: &Value) -> Vec<Value> {
    let mut messages = body["messages"].as_array().expect("messages").clone();
    for message in &mut messages {
        for part in message["content"].as_array_mut().into_iter().flatten() {
            part.as_object_mut()
                .expect("a content part")
                .remove("cache_control");
        }
    }
    messages
}

#[tokio::test]
async fn a_long_tool_request_reaches_the_upstream_whole_and_records_no_trim_measurement() {
    // Arrange: enough earlier turns, small and long, that the session has a
    // measured reuse history and a previous long turn to compare against.
    let upstream = start_upstream().await;
    let (base, ledger) = start_routectl(&upstream).await;
    let messages = long_tool_messages();
    for turn in 0..12 {
        send_turn(
            &base,
            &format!("earlier-{turn}"),
            DIRECT_ALIAS,
            false,
            &messages[..1],
        )
        .await;
        ledger_row(&ledger, &format!("earlier-{turn}")).await;
    }
    send_turn(&base, "earlier-long", DIRECT_ALIAS, false, &messages).await;
    ledger_row(&ledger, "earlier-long").await;
    let mut expected = messages.clone();
    expected.last_mut().expect("a last message")["content"][0]["content"] =
        json!(json_rows().to_string());

    for (request_id, alias, stream, fallbacks) in [
        ("direct-complete", DIRECT_ALIAS, false, 0),
        ("direct-stream", DIRECT_ALIAS, true, 0),
        ("fallback-complete", FALLBACK_ALIAS, false, 1),
        ("fallback-stream", FALLBACK_ALIAS, true, 1),
    ] {
        // Act
        send_turn(&base, request_id, alias, stream, &messages).await;

        // Assert: the served target received the whole conversation, changed
        // only by the lossless minifier.
        let row = ledger_row(&ledger, request_id).await;
        let received = upstream.received_requests().await.expect("recorded");
        let last = received.last().expect("a dispatched request");
        assert_eq!(last.url.path(), "/served/v1/messages", "{request_id}");
        let body: Value = serde_json::from_slice(&last.body).expect("a JSON body");
        assert!(
            unmarked_messages(&body) == expected,
            "{request_id}: a message of the conversation was changed"
        );

        // Assert: nothing measured what a trim would have saved.
        for column in RETIRED_COLUMNS {
            assert_eq!(
                row.get(column),
                Some(&Value::Null),
                "{request_id}: {column}"
            );
        }

        // Assert: the measurements taken on the same path are still there.
        let estimate = row["calib_estimated_tokens"].as_i64().expect("an estimate");
        assert!(
            estimate > LARGE_REQUEST_TOKENS,
            "{request_id}: sanity: the request estimates at {estimate}"
        );
        for (column, value) in [
            ("fallback_count", json!(fallbacks)),
            ("calib_prompt_tokens", json!(9450)),
            (
                "cache_front_decision",
                json!("auto_skipped:provider_disabled"),
            ),
            ("cache_terminal_decision", json!("auto_emitted")),
            ("prefix_epoch_event", json!(0)),
        ] {
            assert_eq!(row[column], value, "{request_id}: {column}");
        }
        assert!(
            row["reduction_bytes_saved"].as_i64() > Some(0),
            "{request_id}: the minifier's saving is recorded"
        );
    }
}

const INDENTED_RESULT: &str = "{\n  \"rows\": [\n    1,\n    2\n  ]\n}";
const MINIFIED_RESULT: &str = "{\"rows\":[1,2]}";

/// Index of the message that carries the caller's marker in `marked_turn`.
const MARKED_MESSAGE: usize = 2;

/// Two reads of the same indented JSON. The first result shares its message
/// with a text block, and `marked_block` of that message carries `marker`.
fn marked_turn(marked_block: usize, marker: &Value) -> Vec<Value> {
    let mut messages = unmarked_turn();
    messages[MARKED_MESSAGE]["content"][marked_block]["cache_control"] = marker.clone();
    messages
}

fn unmarked_turn() -> Vec<Value> {
    let mut earlier = read_result("toolu_1", INDENTED_RESULT);
    earlier["content"]
        .as_array_mut()
        .expect("content blocks")
        .push(json!({"type": "text", "text": "Read it again."}));
    vec![
        json!({"role": "user", "content": "Check the data file."}),
        read_call("toolu_1", "/src/data.json"),
        earlier,
        read_call("toolu_2", "/src/data.json"),
        read_result("toolu_2", INDENTED_RESULT),
    ]
}

/// The one body the upstream received for `messages`, as transmitted.
async fn transmitted_body(messages: &[Value]) -> String {
    let upstream = start_upstream().await;
    let (base, _ledger) = start_routectl(&upstream).await;
    send_turn(&base, "marker-turn", DIRECT_ALIAS, true, messages).await;
    let received = upstream.received_requests().await.expect("recorded");
    assert_eq!(received.len(), 1, "one dispatched request");
    String::from_utf8(received[0].body.clone()).expect("a UTF-8 body")
}

/// `messages` with the tool result opening each message in `minified` compacted.
fn with_minified_results(messages: &[Value], minified: &[usize]) -> Vec<Value> {
    let mut expected = messages.to_vec();
    for &index in minified {
        expected[index]["content"][0]["content"] = json!(MINIFIED_RESULT);
    }
    expected
}

#[tokio::test]
async fn a_caller_marker_reaches_the_upstream_in_place_when_the_tail_after_it_is_minified() {
    // An hour, so it cannot be mistaken for an automatic five-minute marker.
    let marker = json!({"type": "ephemeral", "ttl": "1h"});
    for (name, marked_block) in [("on a tool result", 0), ("on a text block", 1)] {
        // Arrange
        let messages = marked_turn(marked_block, &marker);
        let tail = messages.len() - 1;

        // Act
        let raw = transmitted_body(&messages).await;

        // Assert
        let body: Value = serde_json::from_str(&raw).expect("a JSON body");
        assert_eq!(
            body["messages"][tail]["content"][0]["content"],
            json!(MINIFIED_RESULT),
            "{name}: the tail was minified"
        );
        assert_eq!(
            body["messages"][MARKED_MESSAGE]["content"][marked_block]["cache_control"], marker,
            "{name}: the caller's marker"
        );
        let expected = turn_body(
            UPSTREAM_MODEL,
            true,
            &with_minified_results(&messages, &[tail]),
        );
        assert_eq!(
            body, expected,
            "{name}: only the tail changed, and no marker was added"
        );
        let frozen = serde_json::to_string(&messages[..=MARKED_MESSAGE]).expect("frozen messages");
        let frozen = frozen.strip_suffix(']').expect("an array");
        assert!(
            raw.contains(&format!("\"messages\":{frozen},")),
            "{name}: the bytes up to the marker changed: {raw}"
        );
    }
}

#[tokio::test]
async fn an_unmarked_turn_is_minified_throughout_and_gets_only_the_automatic_marker() {
    // Arrange
    let messages = unmarked_turn();
    let tail = messages.len() - 1;

    // Act
    let raw = transmitted_body(&messages).await;

    // Assert
    let body: Value = serde_json::from_str(&raw).expect("a JSON body");
    let mut expected = turn_body(
        UPSTREAM_MODEL,
        true,
        &with_minified_results(&messages, &[MARKED_MESSAGE, tail]),
    );
    expected["cache_control"] = json!({"type": "ephemeral", "ttl": "5m"});
    assert_eq!(body, expected);
}
