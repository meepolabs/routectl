//! What a Claude target is sent when a Responses client sends back the
//! history of a turn that searched: which of Claude's thinking stays, where a
//! turn ends, and a search Claude asked for beside a function call, which
//! never ran. Every request runs through the real `ingress_handle`. Upstreams
//! are loopback mocks; no test leaves the host.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Bytes, to_bytes};
use routectl_core::reasoning_envelope;
use routectl_usage::CHANNEL_CAPACITY;
use routectl_usage::test_support::start_writer;
use serde_json::{Value, json};

use super::codex_search_e2e_tests::{
    PAGE, action, found, message, output_of, search, searching, text, upstream, upstream_with, used,
};
use super::converted_search_e2e_tests::learned_about_search;
use super::ingress_handle::ingress_handle;
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{received, responses_reply};
use super::zero_detection_tests::{
    anthropic_complete, chat_complete, json_headers, responses_stream, router_for,
};
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;

fn thinking(text: &str) -> Value {
    json!({"type": "thinking", "thinking": text, "signature": format!("sig-{text}")})
}

fn call(id: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "look", "input": {"q": "x"}})
}

/// The item a Responses client holds for [`thinking`].
fn thought(text: &str) -> Value {
    let signature = format!("sig-{text}");
    json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": text}],
           "encrypted_content": reasoning_envelope::wrap("anthropic-claude-v1", None, &signature)})
}

fn searched() -> Value {
    json!({"type": "web_search_call", "id": "ws_1", "status": "completed",
           "action": {"type": "search", "query": "q"}})
}

fn user(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": text})
}

fn called(id: &str) -> Value {
    json!({"type": "function_call", "call_id": id, "name": "look", "arguments": "{\"q\":\"x\"}"})
}

fn answered(id: &str) -> Value {
    json!({"type": "function_call_output", "call_id": id, "output": "found it"})
}

/// The messages a Claude upstream receives for the client's `input`.
async fn sent_to_claude(input: &[Value]) -> Vec<Value> {
    let session = Session::with([("anthropic-api", anthropic_complete())]).await;
    let input = Value::Array(input.to_vec());
    session
        .responses_client_bytes("anthropic-api", &input, false)
        .await;
    let body = session.upstream_body("anthropic-api").await;
    body["messages"].as_array().expect("messages").clone()
}

/// The assistant blocks of `messages`, in order.
fn assistant_blocks(messages: &[Value]) -> Vec<Value> {
    let own = messages.iter().filter(|turn| turn["role"] == "assistant");
    own.flat_map(|turn| match &turn["content"] {
        Value::Array(blocks) => blocks.clone(),
        plain => vec![text(plain.as_str().expect("text"))],
    })
    .collect()
}

/// The thinking blocks of `messages`, by their text.
fn thoughts(messages: &[Value]) -> Vec<String> {
    assistant_blocks(messages)
        .iter()
        .filter_map(|block| block["thinking"].as_str().map(str::to_owned))
        .collect()
}

/// Claude's thinking that stood after a search is not sent back, since the
/// search before it is not either. Everything else of the reply is.
#[tokio::test]
async fn thinking_after_a_search_is_left_out_of_the_next_request() {
    let (one, two, three) = (thinking("one"), thinking("two"), thinking("three"));
    let redacted = json!({"type": "redacted_thinking", "data": "blob"});
    let cited = json!({"type": "text", "text": "Open.", "citations": [
        {"type": "web_search_result_location", "url": PAGE, "title": "t",
         "encrypted_index": "e", "cited_text": "c"}]});
    let ran = |id: &str| [used(id, "q"), found(id, &[PAGE])];
    let look = call("toolu_1");
    let around = |before: &[Value], after: &[Value]| [before, &ran("srvtoolu_1"), after].concat();
    // (row, reply, blocks sent back of a whole reply, of a streamed one)
    let rows = [
        (
            "thinking, search, thinking, call",
            around(std::slice::from_ref(&one), &[two.clone(), look.clone()]),
            vec![one.clone(), look.clone()],
            None,
        ),
        (
            "thinking, text, search, thinking, call",
            around(
                &[one.clone(), text("Let me look.")],
                &[two.clone(), look.clone()],
            ),
            vec![one.clone(), text("Let me look."), look.clone()],
            None,
        ),
        (
            "search, thinking, call",
            around(&[], &[two.clone(), look.clone()]),
            vec![look.clone()],
            None,
        ),
        (
            "thinking, search, thinking, cited text",
            around(std::slice::from_ref(&one), &[two.clone(), cited]),
            vec![one.clone(), text("Open.")],
            None,
        ),
        (
            "two searches with thinking around both",
            [
                around(std::slice::from_ref(&one), &[two]),
                ran("srvtoolu_2").to_vec(),
                vec![three, look.clone()],
            ]
            .concat(),
            vec![one.clone(), look.clone()],
            None,
        ),
        (
            // A whole reply with redacted thinking shows none of its thinking.
            "thinking, search, redacted thinking, call",
            around(std::slice::from_ref(&one), &[redacted, look.clone()]),
            vec![look.clone()],
            Some(vec![one.clone(), look.clone()]),
        ),
        (
            "control: no search",
            vec![one.clone(), look.clone()],
            vec![one, look],
            None,
        ),
    ];
    for (row, blocks, whole, stream) in rows {
        for streamed in [false, true] {
            // Arrange
            let calls = blocks.iter().any(|block| block["type"] == "tool_use");
            let stop = if calls { "tool_use" } else { "end_turn" };
            let reply = upstream(&blocks, stop, streamed);
            let client = received(&searching(streamed, reply)).await;
            let next = if calls {
                answered("toolu_1")
            } else {
                user("more")
            };
            let input = [
                vec![user("first")],
                output_of(&client, streamed),
                vec![next],
            ]
            .concat();

            // Act
            let sent = sent_to_claude(&input).await;

            // Assert
            let expected = stream.as_ref().filter(|_| streamed).unwrap_or(&whole);
            assert_eq!(
                &assistant_blocks(&sent),
                expected,
                "{row}, streamed={streamed}"
            );
            assert_eq!(sent[0]["role"], "user", "{row}, streamed={streamed}");
            let last = sent.last().expect("a last turn");
            assert_eq!(last["role"], "user", "{row}, streamed={streamed}");
            assert_eq!(
                last.to_string().contains("tool_result"),
                calls,
                "{row}, streamed={streamed}"
            );
        }
    }
}

/// What one request left out stays out of the next, and the thinking Claude
/// wrote after the function's output is sent back.
#[tokio::test]
async fn thinking_left_out_once_stays_out_and_later_thinking_is_kept() {
    for streamed in [false, true] {
        // Arrange
        let first = [
            thinking("one"),
            used("srvtoolu_1", "q"),
            found("srvtoolu_1", &[PAGE]),
            thinking("two"),
            call("toolu_1"),
        ];
        let second = [thinking("three"), call("toolu_2")];
        let reply = |blocks: &[Value]| upstream(blocks, "tool_use", streamed);
        let mut input = vec![user("first")];
        let client = received(&searching(streamed, reply(&first))).await;
        input.extend(output_of(&client, streamed));
        input.push(answered("toolu_1"));

        // Act
        let one = sent_to_claude(&input).await;
        let client = received(&searching(streamed, reply(&second))).await;
        input.extend(output_of(&client, streamed));
        input.push(answered("toolu_2"));
        let two = sent_to_claude(&input).await;

        // Assert
        assert_eq!(
            assistant_blocks(&one),
            [thinking("one"), call("toolu_1")],
            "streamed={streamed}"
        );
        assert_eq!(two[..one.len()], one, "streamed={streamed}");
        assert_eq!(
            assistant_blocks(&two[one.len()..]),
            [thinking("three"), call("toolu_2")],
            "streamed={streamed}"
        );
    }
}

/// A turn ends at a message that is not Claude's and at a tool's output,
/// modeled or not. Anything else leaves it open.
#[tokio::test]
async fn a_turn_ends_at_a_message_of_the_client_and_at_any_tool_output() {
    let output = |kind: &str| {
        (
            kind.to_owned(),
            json!({"type": kind, "call_id": "c", "output": "done"}),
            true,
        )
    };
    let mut rows = vec![
        ("a user message".to_owned(), user("go on"), true),
        (
            "a message without a type".to_owned(),
            json!({"role": "user", "content": "go on"}),
            true,
        ),
        (
            "a developer message".to_owned(),
            json!({"type": "message", "role": "developer", "content": "go on"}),
            true,
        ),
        ("an answer of the model".to_owned(), message("So"), false),
        (
            "an unmodeled call".to_owned(),
            json!({"type": "custom_tool_call", "call_id": "c", "name": "n", "input": "i"}),
            false,
        ),
        (
            "an unknown kind".to_owned(),
            json!({"type": "future_item", "output": "o"}),
            false,
        ),
        (
            "an item with no type and no role".to_owned(),
            json!({"output": "o"}),
            false,
        ),
    ];
    rows.extend(
        [
            "function_call_output",
            "custom_tool_call_output",
            "tool_search_output",
            "local_shell_call_output",
            "shell_call_output",
            "apply_patch_call_output",
            "computer_call_output",
        ]
        .map(output),
    );
    for (row, item, ends) in rows {
        // Arrange
        let input = [
            user("first"),
            thought("one"),
            searched(),
            thought("two"),
            called("c"),
            item,
            thought("three"),
            called("toolu_2"),
            answered("toolu_2"),
        ];

        // Act
        let sent = sent_to_claude(&input).await;

        // Assert
        let kept: &[&str] = if ends { &["one", "three"] } else { &["one"] };
        assert_eq!(thoughts(&sent), kept, "{row}");
    }
}

/// A turn left with nothing sends no empty assistant message.
#[tokio::test]
async fn a_turn_of_thinking_after_a_search_alone_sends_no_message() {
    let input = [user("first"), searched(), thought("two"), user("more")];

    let sent = sent_to_claude(&input).await;

    assert!(
        sent.iter().all(|turn| turn["role"] == "user"),
        "an assistant message went out: {sent:?}"
    );
    assert!(sent.iter().all(|turn| turn["content"] != json!([])));
}

/// The rule is about Claude's thinking alone. An OpenAI target gets its own
/// reasoning after a search as the client sent it, and none of Claude's.
#[tokio::test]
async fn an_openai_target_keeps_its_own_reasoning_after_a_search() {
    // Arrange
    let own = json!({"type": "reasoning", "id": "rs_1",
                     "summary": [{"type": "summary_text", "text": "own"}],
                     "encrypted_content": "gAAAA-opaque"});
    let rest = |reasoning: Vec<Value>| {
        let end = vec![called("toolu_1"), answered("toolu_1")];
        [vec![user("first"), searched()], reasoning, end].concat()
    };
    let sent_of = |input: Vec<Value>| async move {
        let session = Session::with([("responses", responses_stream())]).await;
        session
            .responses_client_bytes("responses", &Value::Array(input), false)
            .await;
        session.upstream_body("responses").await["input"].clone()
    };

    // Act
    let with_own = sent_of(rest(vec![own.clone()])).await;
    let with_claudes = sent_of(rest(vec![thought("two"), own.clone()])).await;

    // Assert
    let items = with_own.as_array().expect("input");
    let kinds: Vec<&str> = items.iter().filter_map(|i| i["type"].as_str()).collect();
    assert_eq!(
        kinds,
        [
            "message",
            "web_search_call",
            "reasoning",
            "function_call",
            "function_call_output"
        ]
    );
    assert_eq!(items[1], searched());
    assert_eq!(items[2], own);
    assert_eq!(with_claudes, with_own);
}

/// A Chat target that keeps reasoning is sent Claude's as text, but none that
/// stood after a search.
#[tokio::test]
async fn a_chat_target_that_keeps_reasoning_gets_none_from_after_a_search() {
    const TARGET: &str = "chat-keeping-reasoning";
    let rows = [
        ("no search", vec![thought("one"), thought("two")], "onetwo"),
        (
            "between them",
            vec![thought("one"), searched(), thought("two")],
            "one",
        ),
        ("before it", vec![searched(), thought("two")], ""),
    ];
    for (row, reply, kept) in rows {
        // Arrange
        let end = vec![called("toolu_1"), answered("toolu_1")];
        let input = Value::Array([vec![user("first")], reply, end].concat());
        let session = Session::with([(TARGET, chat_complete())]).await;

        // Act
        session.responses_client_bytes(TARGET, &input, false).await;

        // Assert
        let body = session.upstream_body(TARGET).await;
        let answer = &body["messages"][1];
        assert_eq!(answer["role"], "assistant", "{row}");
        assert_eq!(answer["reasoning_content"], kept, "{row}");
        assert_eq!(answer["tool_calls"][0]["id"], "toolu_1", "{row}");
    }
}

/// Claude asked for a search and a function together: the search never ran.
/// The client gets the call beside an unfinished search in a completed reply,
/// and the reply shows neither that the target can search nor that it cannot.
#[tokio::test]
async fn a_search_asked_for_beside_a_function_call_did_not_run() {
    let blocks = [thinking("one"), used("srvtoolu_1", "q"), call("toolu_1")];
    for count in [
        json!({}),
        json!({"server_tool_use": {"web_search_requests": 0}}),
    ] {
        for streamed in [false, true] {
            // Arrange
            let context = format!("{count}, streamed={streamed}");
            let mut cached = count.clone();
            cached["cache_read_input_tokens"] = json!(20);
            let reply = |usage: &Value| upstream_with(&blocks, "tool_use", usage, streamed);

            // Act
            let client = received(&searching(streamed, reply(&count))).await;
            let learned = learned_about_search(&searching(streamed, reply(&cached))).await;
            let output = output_of(&client, streamed);
            let input = [
                vec![user("first")],
                output.clone(),
                vec![answered("toolu_1")],
            ]
            .concat();
            let sent = sent_to_claude(&input).await;

            // Assert
            let (_, status, usage) = responses_reply(&client, streamed);
            assert_eq!(status, "completed", "{context}");
            assert_eq!(
                usage,
                json!({"input_tokens": 3, "output_tokens": 9, "total_tokens": 12}),
                "{context}"
            );
            let of = |kind: &str| -> Vec<Value> {
                let own = output.iter().filter(|item| item["type"] == kind);
                own.cloned().collect()
            };
            let [asked] = &of("web_search_call")[..] else {
                panic!("{context}: {output:?}");
            };
            let mut asked = asked.clone();
            asked.as_object_mut().expect("item").remove("id");
            assert_eq!(asked, search("incomplete", action("q")), "{context}");
            assert_eq!(of("function_call")[0]["call_id"], "toolu_1", "{context}");
            assert_eq!(output.len(), 3, "{context}: {output:?}");
            assert!(learned.is_empty(), "{context}: {learned:?}");
            assert_eq!(
                assistant_blocks(&sent),
                [thinking("one"), call("toolu_1")],
                "{context}"
            );
            let last = sent.last().expect("a last turn");
            assert!(last.to_string().contains("tool_result"), "{context}");
        }
    }
}

/// The usage database counts a request that lost thinking this way once,
/// however many blocks it lost, and shows no search for one that never ran.
#[tokio::test]
async fn the_ledger_counts_the_lost_thinking_once_and_no_search_that_did_not_run() {
    // Arrange
    let dir = tempfile::tempdir().expect("ledger dir");
    let path = dir.path().join("usage.db");
    let (usage, _writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    let history = |after: Vec<Value>| {
        let end = vec![called("toolu_1"), answered("toolu_1")];
        [vec![user("first"), searched()], after, end].concat()
    };
    let rows = [
        ("kept", history(vec![])),
        ("lost", history(vec![thought("two"), thought("three")])),
    ];
    let unrun = [used("srvtoolu_1", "q"), call("toolu_1")];
    let mut expected = 0;

    // Act
    for (row, input) in rows {
        for streamed in [false, true] {
            let reply = upstream_with(&unrun, "tool_use", &json!({}), streamed);
            let mut probe = searching(streamed, reply.clone());
            probe.body["input"] = Value::Array(input.clone());
            let server = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(reply)
                .mount(&server)
                .await;
            let router = router_for(&probe, &server.uri()).await;
            let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
            let state = AppState::for_test_with_usage(swap, usage.clone());
            let id = Some(RequestId(format!("{row}-{streamed}")));
            let body = Ok(Bytes::from(probe.body.to_string()));
            let resp = ingress_handle(state, json_headers(), id, body, ResponsesIngress).await;
            to_bytes(resp.into_body(), usize::MAX).await.expect("body");
            expected += 1;
        }
    }

    // Assert
    let deadline = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
    while usage.counters().persisted() < expected {
        assert!(Instant::now() < deadline, "rows never landed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let db = routectl_usage::open(path).expect("open ledger");
    let mut query = db
        .conn()
        .prepare("SELECT request_id, translation_drops, server_tool_use FROM requests")
        .expect("prepare");
    let rows: std::collections::BTreeMap<String, (i64, Option<String>)> = query
        .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    for streamed in [false, true] {
        let (kept, _) = rows[&format!("kept-{streamed}")];
        let (lost, _) = rows[&format!("lost-{streamed}")];
        assert_eq!(lost, kept + 1, "streamed={streamed}");
    }
    assert!(rows.values().all(|(_, count)| count.is_none()), "{rows:?}");
}
