//! The ingress installs the request's observation slot before dispatch, so
//! what the router counts against the request, and what the ingress parse
//! found before the slot existed, reaches its ledger row, on both the
//! complete and the stream path.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, Router};
use routectl_usage::{CHANNEL_CAPACITY, UsageWriter};
use serde_json::{Value, json};
use tokio::sync::Notify;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::stream_refusal_settle_tests::{
    CLEAN, Lane, NICKNAME, build_router, compat_wire, config as stream_config, data_lines, headers,
};
use crate::handlers::ingress_handle::ingress_handle;
use crate::handlers::reply_content_e2e_tests::request as client_request;
use crate::handlers::reply_lane_content_e2e_tests::{item_added, item_done};
use crate::handlers::zero_detection_tests::{ALIAS, Ingress, chat_complete, sse_response};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::test_support::drain_usage_writer_strict;

async fn anthropic_api_router(base: &str) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(
            "p".to_string(),
            ProviderEntry::anthropic_api(crate::test_secret::file_ref("k")).with_base_url(base),
        )]),
        models: BTreeMap::from([("m".to_string(), ModelEntry::new("p", "upstream"))]),
        aliases: BTreeMap::from([("a".to_string(), AliasValue::Single("m".to_string()))]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    crate::server::build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("build router")
}

/// A chat request the anthropic-api egress refuses locally: a tool result
/// with an empty call id.
fn refused_body(stream: bool) -> Bytes {
    let body = json!({
        "model": "a", "max_tokens": 16, "stream": stream,
        "messages": [
            {"role": "user", "content": "q"},
            {"role": "tool", "tool_call_id": "", "content": "r"}
        ]
    });
    Bytes::from(serde_json::to_vec(&body).expect("body serializes"))
}

/// Send one refused request through the real ingress and return the
/// client status and the persisted `local_refusals` of every row.
async fn refusals_persisted(stream: bool) -> (StatusCode, Vec<Option<i64>>) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&upstream)
        .await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(
        anthropic_api_router(&upstream.uri()).await,
    ));
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (usage, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let state = AppState::for_test_with_usage(swap, usage);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let resp = ingress_handle(
        state,
        headers,
        None,
        Ok(refused_body(stream)),
        OpenAiIngress,
    )
    .await;
    let status = resp.status();
    to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("response body drains");
    tokio::task::spawn_blocking(move || writer.shutdown())
        .await
        .expect("usage writer shutdown");

    let conn = rusqlite::Connection::open(&db_path).expect("read open");
    let mut query = conn
        .prepare("SELECT local_refusals FROM requests")
        .expect("prepare");
    let rows = query
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<Vec<Option<i64>>, _>>()
        .expect("rows");
    (status, rows)
}

#[tokio::test]
async fn a_router_refusal_reaches_the_persisted_row_on_both_paths() {
    let mut observed = Vec::new();
    for stream in [false, true] {
        observed.push((stream, refusals_persisted(stream).await));
    }

    assert_eq!(
        observed,
        [
            (false, (StatusCode::BAD_REQUEST, vec![Some(1)])),
            (true, (StatusCode::BAD_REQUEST, vec![Some(1)])),
        ]
    );
}

/// A Responses body declaring `shared` flat and inside a namespace when
/// `colliding`, else declaring the namespaced member under its own name.
fn responses_body(stream: bool, colliding: bool) -> Bytes {
    let member = if colliding { "shared" } else { "member_only" };
    let body = json!({
        "model": "a", "max_output_tokens": 16, "stream": stream,
        "tools": [
            {"type": "function", "name": "shared", "parameters": {"type": "object"}},
            {"type": "namespace", "name": "ns_one", "tools": [
                {"type": "function", "name": member, "parameters": {"type": "object"}}
            ]}
        ],
        "input": [{"type": "message", "role": "user", "content": "q"}]
    });
    Bytes::from(serde_json::to_vec(&body).expect("body serializes"))
}

/// Serve one Responses request through the real ingress; the persisted
/// `translation_drops` of every row. The upstream fails, which no ingress-side
/// count depends on.
async fn responses_drops_persisted(body: Bytes) -> Vec<Option<i64>> {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&upstream)
        .await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(
        anthropic_api_router(&upstream.uri()).await,
    ));
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    let (usage, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let state = AppState::for_test_with_usage(swap, usage);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );

    let resp = ingress_handle(state, headers, None, Ok(body), ResponsesIngress).await;
    to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("response body drains");
    tokio::task::spawn_blocking(move || writer.shutdown())
        .await
        .expect("usage writer shutdown");

    let conn = rusqlite::Connection::open(&db_path).expect("read open");
    let mut query = conn
        .prepare("SELECT translation_drops FROM requests")
        .expect("prepare");
    query
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<Vec<Option<i64>>, _>>()
        .expect("rows")
}

#[tokio::test]
#[serial_test::serial(translation_drop_globals)]
async fn a_namespace_name_collision_reaches_the_persisted_row_on_both_paths() {
    for stream in [false, true] {
        // Arrange: the clean body is the control; it shares every other loss.
        let clean = responses_body(stream, false);
        let colliding = responses_body(stream, true);

        // Act
        let clean_rows = responses_drops_persisted(clean).await;
        let colliding_rows = responses_drops_persisted(colliding).await;

        // Assert
        let [Some(clean)] = clean_rows[..] else {
            panic!("stream={stream}: one row with a count: {clean_rows:?}");
        };
        let [Some(colliding)] = colliding_rows[..] else {
            panic!("stream={stream}: one row with a count: {colliding_rows:?}");
        };
        assert_eq!(colliding - clean, 1, "stream={stream}");
    }
}

const WAIT: Duration = Duration::from_secs(10);

/// How the second target of the chain answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Second {
    Serves,
    /// Ends its stream inside a text block.
    CutsOff,
    /// Holds the request without answering.
    Holds,
}

/// Announces each request it receives, then answers as `answer` says.
struct SecondUpstream {
    answer: Second,
    stream: bool,
    arrived: Arc<Notify>,
}

impl Respond for SecondUpstream {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.arrived.notify_one();
        let ok = ResponseTemplate::new(200);
        if self.answer == Second::Holds {
            return ok.set_delay(Duration::from_mins(1));
        }
        if !self.stream {
            return ok.set_body_json(json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}
            }));
        }
        let mut frames = vec![
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 0}}}),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "ok"}}),
        ];
        if self.answer == Second::Serves {
            frames.extend([
                json!({"type": "content_block_stop", "index": 0}),
                json!({"type": "message_delta",
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                       "usage": {"output_tokens": 1}}),
                json!({"type": "message_stop"}),
            ]);
        }
        let wire: String = frames
            .iter()
            .map(|f| {
                format!(
                    "event: {}\ndata: {f}\n\n",
                    f["type"].as_str().expect("a type")
                )
            })
            .collect();
        ok.set_body_raw(wire, "text/event-stream")
    }
}

/// Alias `a` over a Chat target, which a completion tries twice, then an
/// Anthropic target.
async fn fallback_router(first: &str, second: &str) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 2;
    retry.initial_backoff_ms = 1;
    retry.jitter_ms = 0;
    let key = || crate::test_secret::file_ref("k");
    let config = Config {
        providers: BTreeMap::from([
            ("p1".to_string(), ProviderEntry::openai_compat(first, key())),
            (
                "p2".to_string(),
                ProviderEntry::anthropic_api(key()).with_base_url(second),
            ),
        ]),
        models: BTreeMap::from([
            ("m1".to_string(), ModelEntry::new("p1", "upstream")),
            ("m2".to_string(), ModelEntry::new("p2", "upstream")),
        ]),
        aliases: BTreeMap::from([(
            "a".to_string(),
            AliasValue::Chain(vec!["m1".to_string(), "m2".to_string()]),
        )]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    crate::server::build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("build router")
}

/// The persisted columns that say how a request ended and what it lost.
#[derive(Debug, PartialEq, Eq)]
struct LossRow {
    outcome: String,
    fallback_count: i64,
    translation_drops: Option<i64>,
    extra: Option<Value>,
}

/// Send one Responses request declaring `tools` through the chain. The first
/// target fails every attempt, the second answers as `answer` says; a held
/// one has its handler dropped once the request arrived.
async fn row_after_a_fallback(tools: &Value, stream: bool, answer: Second) -> LossRow {
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&first)
        .await;
    let arrived = Arc::new(Notify::new());
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(SecondUpstream {
            answer,
            stream,
            arrived: Arc::clone(&arrived),
        })
        .mount(&second)
        .await;
    let router = fallback_router(&first.uri(), &second.uri()).await;
    let dir = tempfile::tempdir().expect("usage tempdir");
    let db_path = dir.path().join("usage.db");
    routectl_usage::open(&db_path)
        .map(drop)
        .expect("create the usage schema before the writer starts");
    let (usage, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(arc_swap::ArcSwap::from_pointee(router)), usage);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = json!({
        "model": "a", "max_output_tokens": 16, "stream": stream, "tools": tools,
        "input": [{"type": "message", "role": "user", "content": "q"}]
    });
    let body = Bytes::from(serde_json::to_vec(&body).expect("body serializes"));

    let handler = tokio::spawn(ingress_handle(
        state,
        headers,
        None,
        Ok(body),
        ResponsesIngress,
    ));
    if answer == Second::Holds {
        tokio::time::timeout(WAIT, arrived.notified())
            .await
            .expect("the second target receives the request");
        handler.abort();
        let joined = handler.await;
        assert!(
            joined.is_err_and(|e| e.is_cancelled()),
            "dropped mid-flight"
        );
    } else {
        let resp = handler.await.expect("the handler finishes");
        to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("response body drains");
    }
    drain_usage_writer_strict(writer).await;

    let tried = first.received_requests().await.expect("recorded").len();
    assert_eq!(
        tried,
        if stream { 1 } else { 2 },
        "premise: only a completion retries its target, stream={stream}, {answer:?}"
    );
    only_loss_row(&db_path)
}

fn only_loss_row(db_path: &Path) -> LossRow {
    let conn = rusqlite::Connection::open(db_path).expect("read open");
    conn.query_row(
        "SELECT outcome, fallback_count, translation_drops, extra FROM requests",
        [],
        |r| {
            let extra: Option<String> = r.get(3)?;
            Ok(LossRow {
                outcome: r.get(0)?,
                fallback_count: r.get(1)?,
                translation_drops: r.get(2)?,
                extra: extra.map(|text| serde_json::from_str(&text).expect("extra is JSON")),
            })
        },
    )
    .expect("one row")
}

#[tokio::test]
async fn a_fallback_chain_saves_the_kind_each_format_lost_however_the_request_ends() {
    let function = json!({"type": "function", "name": "lookup", "parameters": {"type": "object"}});
    let lossless = json!([function]);
    let lossy = json!([function, {"type": "web_search", "search_context_size": "low"}]);
    let kinds = json!({"dropped": [
        "anthropic/search_setting_unsupported",
        "openai-compat/non_custom_tool_unrepresentable",
    ]});
    let named = json!({"translation_kinds": kinds});
    let named_cut = json!({"stream_stage": "mid_stream", "translation_kinds": kinds});
    let cut = json!({"stream_stage": "mid_stream"});
    let rows = [
        (&lossy, false, Second::Serves, "ok", 2, Some(&named)),
        (&lossy, true, Second::Serves, "ok", 2, Some(&named)),
        (
            &lossy,
            true,
            Second::CutsOff,
            "upstream_error",
            2,
            Some(&named_cut),
        ),
        (&lossy, false, Second::Holds, "cancelled", 2, Some(&named)),
        (&lossless, false, Second::Serves, "ok", 0, None),
        (&lossless, true, Second::Serves, "ok", 0, None),
        (
            &lossless,
            true,
            Second::CutsOff,
            "upstream_error",
            0,
            Some(&cut),
        ),
        (&lossless, false, Second::Holds, "cancelled", 0, None),
    ];
    for (tools, stream, answer, outcome, drops, extra) in rows {
        // Act
        let row = row_after_a_fallback(tools, stream, answer).await;

        // Assert: a dropped dispatch reports no fallback count.
        let expected = LossRow {
            outcome: outcome.to_string(),
            fallback_count: i64::from(answer != Second::Holds),
            translation_drops: Some(drops),
            extra: extra.cloned(),
        };
        assert_eq!(row, expected, "{tools}, stream={stream}, {answer:?}");
    }
}

// ---------------------------------------------------------------------------
// Responses streams with content or a done event that has no place in them
// ---------------------------------------------------------------------------

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];
const LATE: &str = "openai-responses/late_content_never_opened";
const UNPLACED: &str = "openai-responses/text_delta_without_open_item";
const OTHER_CALL: &str = "openai-responses/done_event_names_other_call";

fn odd_call(id: &str, arguments: &str) -> Value {
    json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": format!("call_{id}"),
           "name": "lookup", "arguments": arguments})
}

fn odd_message(text: &str) -> Value {
    let content = if text.is_empty() {
        json!([])
    } else {
        json!([{"type": "output_text", "text": text, "annotations": []}])
    };
    json!({"type": "message", "id": "msg_1", "role": "assistant", "content": content})
}

fn text_delta(index: usize, text: &str) -> Value {
    json!({"type": "response.output_text.delta", "output_index": index, "content_index": 0,
           "delta": text})
}

/// A streamed message, whole.
fn served_message() -> Vec<Value> {
    vec![
        item_added(0, odd_message("")),
        text_delta(0, "served"),
        item_done(0, &odd_message("served")),
    ]
}

fn ended(status: &str, output: &Value) -> Value {
    json!({"type": format!("response.{status}"), "response": {
    "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
    "status": status, "model": "upstream", "output": output,
    "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4},
    "error": if status == "failed" {
        json!({"code": "server_error", "message": "stopped"})
    } else {
        Value::Null
    }}})
}

/// Send one request of `client` to a Responses target that streams `events`,
/// with a Chat target behind it: the reply and the persisted row, its `extra`
/// cut down to the saved kinds.
async fn after_responses_stream(
    client: Ingress,
    streamed: bool,
    events: &[Value],
) -> (String, LossRow) {
    let mut frames = vec![json!({"type": "response.created", "response": {
        "id": "resp_1", "status": "in_progress", "model": "upstream", "output": []}})];
    frames.extend_from_slice(events);
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sse_response(data_lines(&frames)))
        .mount(&first)
        .await;
    let second = MockServer::start().await;
    let answer = if streamed {
        sse_response(compat_wire(CLEAN))
    } else {
        chat_complete()
    };
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&second)
        .await;
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = stream_config(Lane::ResponsesOverResponses, &first.uri());
    config.providers.insert(
        "p-fallback".into(),
        ProviderEntry::openai_compat(second.uri(), crate::test_secret::file_ref("k")),
    );
    config
        .models
        .insert("fallback".into(), ModelEntry::new("p-fallback", "other"));
    let chain = vec![NICKNAME.into(), "fallback".into()];
    config
        .aliases
        .insert(ALIAS.into(), AliasValue::Chain(chain));
    let router = build_router(config, dir.path()).await;
    let db_path = dir.path().join("usage.db");
    let (usage, writer) = UsageWriter::start(db_path.clone(), CHANNEL_CAPACITY, 0);
    let state =
        AppState::for_test_with_usage(Arc::new(arc_swap::ArcSwap::from_pointee(router)), usage);
    let body = Ok(Bytes::from(client_request(client, streamed).to_string()));

    let resp = match client {
        Ingress::Anthropic => ingress_handle(state, headers(), None, body, AnthropicIngress).await,
        Ingress::Chat => ingress_handle(state, headers(), None, body, OpenAiIngress).await,
        Ingress::Responses => ingress_handle(state, headers(), None, body, ResponsesIngress).await,
    };
    let reply = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("response body drains");
    drain_usage_writer_strict(writer).await;
    // A Messages stream's row names its opening figures in `extra` too.
    let mut row = only_loss_row(&db_path);
    row.extra = row
        .extra
        .and_then(|extra| extra.get("translation_kinds").cloned());
    (String::from_utf8(reply.to_vec()).expect("UTF-8"), row)
}

/// The streams of one kind: one whose reply is served beside the odd event,
/// and one that holds nothing to serve, so the next target answers.
struct OddKind {
    kinds: Value,
    drops: i64,
    served: Vec<Value>,
    given_up: Vec<Value>,
}

fn odd_kinds() -> Vec<OddKind> {
    let args = r#"{"q":"hidden"}"#;
    let late = odd_call("late", args);
    let other_done = |arguments: &str| {
        json!({"type": "response.function_call_arguments.done", "output_index": 0,
               "call_id": "call_other", "arguments": arguments})
    };
    let with_message = |events: &[Value]| [served_message().as_slice(), events].concat();
    vec![
        OddKind {
            kinds: json!({"dropped": [LATE]}),
            drops: 1,
            served: with_message(&[item_done(1, &late), ended("completed", &json!([]))]),
            given_up: vec![ended("completed", &json!([odd_message("hidden")]))],
        },
        OddKind {
            kinds: json!({"dropped": [UNPLACED]}),
            drops: 1,
            served: with_message(&[text_delta(5, "hidden"), ended("completed", &json!([]))]),
            given_up: vec![text_delta(5, "hidden"), ended("completed", &json!([]))],
        },
        OddKind {
            kinds: json!({"odd_events": [OTHER_CALL]}),
            drops: 0,
            served: vec![
                item_added(0, odd_call("open", "")),
                other_done(args),
                item_done(0, &odd_call("open", args)),
                ended("completed", &json!([])),
            ],
            given_up: vec![
                item_added(0, odd_call("open", "")),
                other_done(""),
                ended("failed", &json!([])),
            ],
        },
    ]
}

#[tokio::test]
#[serial_test::serial(translation_drop_globals)]
async fn an_odd_responses_stream_names_its_kind_on_the_row_alone_and_after_a_fallback() {
    for kind in odd_kinds() {
        for client in CLIENTS {
            for (events, fallbacks) in [(&kind.served, 0), (&kind.given_up, 1)] {
                // Act
                let (reply, row) = after_responses_stream(client, true, events).await;

                // Assert
                let name = format!("{}, {client:?}, fallbacks {fallbacks}", kind.kinds);
                let expected = LossRow {
                    outcome: "ok".to_string(),
                    fallback_count: fallbacks,
                    translation_drops: Some(kind.drops),
                    extra: Some(kind.kinds.clone()),
                };
                assert_eq!(row, expected, "{name}: {reply}");
            }
        }
    }
}

/// A late call that only a done event shows is on the row when the stream
/// then fails or is cut: before content the next target answers, after it the
/// request ends in the error.
#[tokio::test]
#[serial_test::serial(translation_drop_globals)]
async fn a_late_call_of_a_stream_that_breaks_off_names_its_kind_on_the_row() {
    let late = item_done(1, &odd_call("late", r#"{"q":"hidden"}"#));
    let failed = ended("failed", &json!([]));
    let kinds = json!({"dropped": [LATE]});
    for client in CLIENTS {
        for (before, outcome, fallbacks) in
            [(vec![], "ok", 1), (served_message(), "upstream_error", 0)]
        {
            for (end, last) in [("cut", None), ("failed", Some(&failed))] {
                for (shown, drops, extra) in [(None, 0, None), (Some(&late), 1, Some(&kinds))] {
                    // Arrange
                    let mut events = before.clone();
                    events.extend(shown.cloned());
                    events.extend(last.cloned());

                    // Act
                    let (reply, row) = after_responses_stream(client, true, &events).await;

                    // Assert
                    let expected = LossRow {
                        outcome: outcome.to_string(),
                        fallback_count: fallbacks,
                        translation_drops: Some(drops),
                        extra: extra.cloned(),
                    };
                    assert_eq!(row, expected, "{end}, {outcome}, {client:?}: {reply}");
                }
            }
        }
    }
}

/// A stream without an odd event, and a whole reply, which is read from the
/// closing events alone.
#[tokio::test]
#[serial_test::serial(translation_drop_globals)]
async fn an_ordinary_responses_stream_and_a_whole_reply_leave_no_kind_on_the_row() {
    let repeated = json!([odd_message("served")]);
    let ordinary = [
        served_message().as_slice(),
        &[ended("completed", &repeated)],
    ]
    .concat();
    let late = &odd_kinds()[0].served;
    for client in CLIENTS {
        for (name, streamed, events) in [
            ("ordinary stream", true, &ordinary),
            ("ordinary whole reply", false, &ordinary),
            ("whole reply with a late call", false, late),
        ] {
            // Act
            let (reply, row) = after_responses_stream(client, streamed, events).await;

            // Assert
            let expected = LossRow {
                outcome: "ok".to_string(),
                fallback_count: 0,
                translation_drops: Some(0),
                extra: None,
            };
            assert_eq!(row, expected, "{name}, {client:?}: {reply}");
            assert_eq!(
                reply.contains("call_late"),
                name.ends_with("late call"),
                "{name}, {client:?}: {reply}"
            );
        }
    }
}
