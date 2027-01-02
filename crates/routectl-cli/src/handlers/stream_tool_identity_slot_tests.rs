//! Streamed tool-call identity across slots, failures and fallback, at the
//! client boundary: the real Chat Completions handler over an openai-compat
//! upstream whose stream names identity on every delta, folded the way the
//! openai-python SDK folds it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, Router};
use serde_json::{Value, json};
use wiremock::MockServer;

use super::stream_tool_identity_tests::{
    ALIAS, AssembledCall, TOOL_NAME, UPSTREAM_MODEL, assert_identity_once_per_slot, entry_router,
    fold_served_sse, mock_upstream, serve_chat_body, serve_chat_stream, sse_template,
};

/// One `delta.tool_calls` entry naming its full identity, as a lane that
/// repeats identity on every delta sends it.
fn call(index: u64, id: &str, name: &str, args: &str) -> Value {
    json!({"index": index, "id": id, "type": "function",
           "function": {"name": name, "arguments": args}})
}

/// A Chat Completions stream: a role chunk, then one chunk per entry of
/// `steps` (each a list of `(choice, tool_calls)`), then a terminal chunk
/// for every choice named.
fn compat_stream(steps: &[Vec<(u64, Vec<Value>)>]) -> String {
    let chunk = |choices: Vec<Value>| {
        json!({"id": "c1", "object": "chat.completion.chunk",
               "created": 1_700_000_000_i64, "model": UPSTREAM_MODEL, "choices": choices})
    };
    let mut choices_seen: Vec<u64> = steps.iter().flatten().map(|(choice, _)| *choice).collect();
    choices_seen.sort_unstable();
    choices_seen.dedup();
    let mut chunks = vec![chunk(
        choices_seen
            .iter()
            .map(|c| json!({"index": c, "delta": {"role": "assistant"}, "finish_reason": null}))
            .collect(),
    )];
    for step in steps {
        chunks.push(chunk(
            step.iter()
                .map(|(c, calls)| {
                    json!({"index": c, "delta": {"tool_calls": calls}, "finish_reason": null})
                })
                .collect(),
        ));
    }
    chunks.push(chunk(
        choices_seen
            .iter()
            .map(|c| json!({"index": c, "delta": {}, "finish_reason": "tool_calls"}))
            .collect(),
    ));
    let mut wire: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    wire.push_str("data: [DONE]\n\n");
    wire
}

async fn compat_router(upstream: &MockServer) -> Router {
    let provider = ProviderEntry::openai_compat(upstream.uri(), crate::test_secret::file_ref("k"));
    entry_router(provider).await
}

fn expected(id: &str, name: &str, arguments: &str) -> AssembledCall {
    AssembledCall {
        id: id.into(),
        name: name.into(),
        arguments: arguments.into(),
    }
}

#[tokio::test]
async fn interleaved_calls_in_one_choice_each_assemble_one_identity() {
    // Arrange: calls 0 and 1 alternate, one chunk carrying both.
    let steps = vec![
        vec![(0, vec![call(0, "call_a", "first", "{\"x\":")])],
        vec![(0, vec![call(1, "call_b", "second", "{\"y\":")])],
        vec![(
            0,
            vec![
                call(0, "call_a", "first", "1}"),
                call(1, "call_b", "second", "2}"),
            ],
        )],
    ];
    let upstream = mock_upstream(sse_template(compat_stream(&steps))).await;

    // Act
    let served = serve_chat_stream(compat_router(&upstream).await).await;

    // Assert
    assert_eq!(served.call(0, 0), expected("call_a", "first", "{\"x\":1}"));
    assert_eq!(served.call(0, 1), expected("call_b", "second", "{\"y\":2}"));
    assert_identity_once_per_slot(&served);
}

#[tokio::test]
async fn two_choices_sharing_tool_index_zero_each_assemble_their_own_identity() {
    // Arrange
    let steps = vec![
        vec![
            (0, vec![call(0, "call_a", TOOL_NAME, "{")]),
            (1, vec![call(0, "call_b", TOOL_NAME, "[")]),
        ],
        vec![
            (1, vec![call(0, "call_b", TOOL_NAME, "]")]),
            (0, vec![call(0, "call_a", TOOL_NAME, "}")]),
        ],
    ];
    let upstream = mock_upstream(sse_template(compat_stream(&steps))).await;

    // Act
    let served = serve_chat_stream(compat_router(&upstream).await).await;

    // Assert
    assert_eq!(served.call(0, 0), expected("call_a", TOOL_NAME, "{}"));
    assert_eq!(served.call(1, 0), expected("call_b", TOOL_NAME, "[]"));
    assert_identity_once_per_slot(&served);
}

#[tokio::test]
async fn a_changed_name_mid_call_ends_the_stream_with_an_error_chunk() {
    // Arrange
    let steps = vec![
        vec![(0, vec![call(0, "call_a", TOOL_NAME, "{")])],
        vec![(0, vec![call(0, "call_a", "other_tool", "}")])],
    ];
    let upstream = mock_upstream(sse_template(compat_stream(&steps))).await;

    // Act
    let (status, body) = serve_chat_body(compat_router(&upstream).await).await;

    // Assert: the head was committed, so the failure is in-stream; the
    // changed name never reaches the client.
    assert!(status.is_success(), "{status}: {body}");
    assert!(body.contains("\"error\""), "{body}");
    assert!(!body.contains("other_tool"), "{body}");
    assert!(body.trim_end().ends_with("data: [DONE]"), "{body}");
    let served = fold_served_sse(&body);
    assert_eq!(served.call(0, 0).id, "call_a");
}

// ---------------------------------------------------------------------------
// Fallback: only the answering attempt's identity reaches the client
// ---------------------------------------------------------------------------

const FIRST: &str = "first";
const SECOND: &str = "second";

/// A stream that opens and then ends with no content and no terminal: a
/// failure before content, which walks to the next model.
fn opened_then_cut() -> String {
    let role = json!({"id": "c0", "object": "chat.completion.chunk",
        "created": 1_700_000_000_i64, "model": UPSTREAM_MODEL,
        "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": null}]});
    format!("data: {role}\n\n")
}

pub(super) async fn chain_router(first: &MockServer, second: &MockServer) -> Router {
    let provider = |server: &MockServer| {
        ProviderEntry::openai_compat(server.uri(), crate::test_secret::file_ref("k"))
    };
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([
            (FIRST.to_string(), provider(first)),
            (SECOND.to_string(), provider(second)),
        ]),
        models: BTreeMap::from([
            (FIRST.to_string(), ModelEntry::new(FIRST, UPSTREAM_MODEL)),
            (SECOND.to_string(), ModelEntry::new(SECOND, UPSTREAM_MODEL)),
        ]),
        aliases: BTreeMap::from([(
            ALIAS.to_string(),
            AliasValue::Chain(vec![FIRST.to_string(), SECOND.to_string()]),
        )]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    crate::server::build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("build router")
}

/// Serve a chain whose first model fails before content and whose second
/// answers slot (0, 0) with its own id, the second after `delay`.
async fn serve_fallback(delay: Duration) -> (super::stream_tool_identity_tests::Served, usize) {
    let first = mock_upstream(sse_template(opened_then_cut())).await;
    let steps = vec![
        vec![(0, vec![call(0, "call_second", TOOL_NAME, "{")])],
        vec![(0, vec![call(0, "call_second", TOOL_NAME, "}")])],
    ];
    let second = mock_upstream(sse_template(compat_stream(&steps)).set_delay(delay)).await;
    let served = serve_chat_stream(chain_router(&first, &second).await).await;
    let first_calls = first.received_requests().await.expect("recorded").len();
    assert_eq!(
        second.received_requests().await.expect("recorded").len(),
        1,
        "the second model must answer"
    );
    (served, first_calls)
}

/// The fast path: the dispatch resolves inside the early-flush grace window,
/// so the renderer's state is built after the fallback settled.
#[tokio::test]
async fn fallback_inside_the_grace_window_serves_only_the_answering_identity() {
    // Arrange / Act
    let (served, first_calls) = serve_fallback(Duration::ZERO).await;

    // Assert
    assert_eq!(first_calls, 1, "the first model was tried");
    assert_eq!(served.call(0, 0), expected("call_second", TOOL_NAME, "{}"));
    assert_identity_once_per_slot(&served);
}

/// The warm path: the dispatch outlives the 2.5 s grace window, so the
/// renderer's state exists before the fallback settles; nothing reaches it
/// until the answering stream does.
#[tokio::test]
async fn fallback_past_the_grace_window_serves_only_the_answering_identity() {
    // Arrange / Act
    let (served, first_calls) = serve_fallback(Duration::from_millis(2_700)).await;

    // Assert
    assert_eq!(first_calls, 1, "the first model was tried");
    assert_eq!(served.call(0, 0), expected("call_second", TOOL_NAME, "{}"));
    assert_identity_once_per_slot(&served);
}
