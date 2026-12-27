//! What the thinking cache of a provider with `context_management = true`
//! puts back into the two requests after a reply that searched. Every request
//! runs through the real `ingress_handle`. Upstreams are loopback mocks; no
//! test leaves the host.

use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use routectl_router::ProviderEntry;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer};

use super::chat_search_e2e_tests::{asking, function};
use super::chat_search_thinking_e2e_tests::{PAGE, call, kept_message, redacted, thinking};
use super::codex_search_e2e_tests::{found, output_of, searching, upstream, used};
use super::ingress_handle::ingress_handle;
use super::reply_content_e2e_tests::messages_reply;
use super::zero_detection_tests::{
    ALIAS, Ingress, anthropic_complete, anthropic_provider, case, json_headers, router_for,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

fn edit() -> Value {
    json!({"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]})
}

fn caching(base: &str) -> ProviderEntry {
    let mut provider = anthropic_provider(base);
    provider.context_management = Some(true);
    provider
}

fn caching_and_asking(base: &str) -> ProviderEntry {
    caching(base).with_payload_extras(json!({"context_management": edit()}))
}

/// Who asks for the edit, and whether the provider keeps a thinking cache.
struct Setup {
    name: &'static str,
    provider: fn(&str) -> ProviderEntry,
    client_asks: bool,
    uses_cache: bool,
}

const SETUPS: [Setup; 4] = [
    Setup {
        name: "the client asks",
        provider: caching,
        client_asks: true,
        uses_cache: true,
    },
    Setup {
        name: "the operator asks",
        provider: caching_and_asking,
        client_asks: false,
        uses_cache: true,
    },
    Setup {
        name: "nobody asks",
        provider: caching,
        client_asks: false,
        uses_cache: false,
    },
    Setup {
        name: "no cache",
        provider: anthropic_provider,
        client_asks: true,
        uses_cache: false,
    },
];

/// The request of `client` that sends `history`, with thinking on.
fn request(client: Ingress, history: &[Value], streamed: bool, asks: bool) -> Value {
    let mut body = match client {
        Ingress::Responses => {
            let mut body = searching(streamed, anthropic_complete()).body;
            body["input"] = json!(history);
            body["reasoning"] = json!({"effort": "high"});
            body
        }
        Ingress::Chat => {
            let more = json!({"messages": history, "tools": [function("look")],
                              "max_tokens": 32000, "reasoning_effort": "high"});
            asking(&json!({}), &more, streamed)
        }
        Ingress::Anthropic => json!({
            "model": ALIAS, "max_tokens": 32000, "stream": streamed, "messages": history,
            "thinking": {"type": "enabled", "budget_tokens": 2048},
            "tools": [{"type": "web_search_20250305", "name": "web_search"},
                      {"name": "look", "input_schema": {"type": "object"}}]}),
    };
    if asks {
        body["context_management"] = edit();
    }
    body
}

/// What `client` adds to its history for a reply: the reply as received or
/// without its reasoning, and the output of each call in `ids`.
fn turn(client: Ingress, reply: &[u8], ids: &[&str], streamed: bool, keeps: bool) -> Vec<Value> {
    match client {
        Ingress::Responses => {
            let mut items = output_of(reply, streamed);
            items.retain(|item| keeps || item["type"] != "reasoning");
            items.extend(ids.iter().map(
                |id| json!({"type": "function_call_output", "call_id": id, "output": "found it"}),
            ));
            items
        }
        Ingress::Chat => {
            let mut message = kept_message(reply, streamed);
            if !keeps {
                let members = message.as_object_mut().expect("message");
                members.remove("reasoning");
                members.remove("reasoning_details");
            }
            let results = ids
                .iter()
                .map(|id| json!({"role": "tool", "tool_call_id": id, "content": "found it"}));
            std::iter::once(message).chain(results).collect()
        }
        Ingress::Anthropic => {
            let (mut blocks, ..) = messages_reply(reply, streamed);
            blocks.retain(|block| keeps || block["type"] != "thinking");
            let results = ids
                .iter()
                .map(|id| json!({"type": "tool_result", "tool_use_id": id, "content": "found it"}));
            vec![
                json!({"role": "assistant", "content": blocks}),
                json!({"role": "user", "content": results.collect::<Vec<_>>()}),
            ]
        }
    }
}

/// The bodies Claude receives for the two requests after a reply of `blocks`.
/// It answers the first of them with thinking and another call.
async fn two_next_requests(
    client: Ingress,
    setup: &Setup,
    blocks: &[Value],
    streamed: bool,
    keeps: bool,
) -> [Value; 2] {
    let server = MockServer::start().await;
    let later = [thinking("three"), call("toolu_2")];
    for reply in [blocks, &later[..]] {
        Mock::given(method("POST"))
            .respond_with(upstream(reply, "tool_use", streamed))
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .respond_with(upstream(
            &[json!({"type": "text", "text": "ok"})],
            "end_turn",
            streamed,
        ))
        .mount(&server)
        .await;
    let unused = anthropic_complete();
    let probe = case("cache", client, Value::Null, unused, setup.provider);
    let router = Box::pin(router_for(&probe, &server.uri())).await;
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));
    let ids: Vec<&str> = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .filter_map(|block| block["id"].as_str())
        .collect();
    let mut history = vec![json!({"role": "user", "content": "hi"})];
    for ids in [&ids[..], &["toolu_2"], &[]] {
        let body = request(client, &history, streamed, setup.client_asks);
        let (state, headers) = (Arc::clone(&state), json_headers());
        let body = Ok(Bytes::from(body.to_string()));
        let reply = match client {
            Ingress::Anthropic => {
                Box::pin(ingress_handle(state, headers, None, body, AnthropicIngress)).await
            }
            Ingress::Chat => {
                Box::pin(ingress_handle(state, headers, None, body, OpenAiIngress)).await
            }
            Ingress::Responses => {
                Box::pin(ingress_handle(state, headers, None, body, ResponsesIngress)).await
            }
        };
        let status = reply.status();
        let reply = to_bytes(reply.into_body(), usize::MAX).await.expect("body");
        assert!(status.is_success(), "{}", String::from_utf8_lossy(&reply));
        history.extend(turn(client, &reply, ids, streamed, keeps));
    }
    let sent = server.received_requests().await.expect("requests");
    let bodies: Vec<Value> = sent
        .iter()
        .map(|request| serde_json::from_slice(&request.body).expect("json"))
        .collect();
    let [_, first, second] = <[Value; 3]>::try_from(bodies).expect("three requests");
    [first, second]
}

/// Claude's own blocks in `body` by what identifies them: the signature of
/// thinking, the data of redacted thinking, the id of a call.
fn own_blocks(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().expect("messages");
    messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .flat_map(|message| message["content"].as_array().expect("blocks"))
        .filter_map(|block| match block["type"].as_str()? {
            "thinking" => block["signature"].as_str(),
            "redacted_thinking" => block["data"].as_str(),
            "tool_use" => block["id"].as_str(),
            _ => None,
        })
        .map(str::to_owned)
        .collect()
}

const NEVER_RAN: &str = "a search that never ran";

/// (row, reply, what the next request holds of it when the cache is used)
fn replies() -> Vec<(&'static str, Vec<Value>, &'static [&'static str])> {
    let ran = [used("srvtoolu_1", "q"), found("srvtoolu_1", &[PAGE])];
    let around = |before: &[Value], after: &[Value]| [before, &ran, after].concat();
    let (one, two, look) = (thinking("one"), thinking("two"), call("toolu_1"));
    vec![
        (
            "thinking after the search",
            around(&[], &[two.clone(), look.clone()]),
            &["toolu_1"],
        ),
        (
            "thinking before the search",
            around(std::slice::from_ref(&one), std::slice::from_ref(&look)),
            &["sig-one", "toolu_1"],
        ),
        (
            "thinking on both sides",
            around(std::slice::from_ref(&one), &[two.clone(), look.clone()]),
            &["sig-one", "toolu_1"],
        ),
        (
            "a call on both sides",
            around(
                &[one.clone(), call("toolu_0")],
                &[two.clone(), look.clone()],
            ),
            &["sig-one", "toolu_0", "toolu_1"],
        ),
        (
            "redacted after the search",
            around(
                std::slice::from_ref(&one),
                &[redacted("late"), look.clone()],
            ),
            &["sig-one", "toolu_1"],
        ),
        (
            "redacted on both sides",
            around(&[redacted("early")], &[redacted("late"), two, look.clone()]),
            &["early", "toolu_1"],
        ),
        (
            NEVER_RAN,
            vec![one.clone(), ran[0].clone(), thinking("two"), look.clone()],
            &["sig-one", "toolu_1"],
        ),
        (
            "control: no search",
            vec![one, thinking("more"), look],
            &["sig-one", "sig-more", "toolu_1"],
        ),
    ]
}

/// The cache holds none of Claude's thinking from after a search for a client
/// whose next request has no search, and all other thinking as before. A
/// request it has nothing for still goes out with thinking on.
#[tokio::test]
async fn the_cache_puts_back_no_thinking_from_after_a_converted_search() {
    let mut wrong = Vec::new();
    for client in [Ingress::Responses, Ingress::Chat] {
        for setup in &SETUPS {
            for (row, blocks, cached) in replies() {
                for (streamed, keeps) in
                    [(false, false), (false, true), (true, false), (true, true)]
                {
                    // Not covered: a stream tells the client of a search
                    // without a result only at the end, so the history as
                    // received has the search after the thinking and carries
                    // that thinking itself, with or without the cache.
                    let never_ran = row == NEVER_RAN && client == Ingress::Responses;
                    if never_ran && streamed && keeps {
                        continue;
                    }

                    // Act
                    let sent = two_next_requests(client, setup, &blocks, streamed, keeps).await;

                    // Assert
                    let context = format!(
                        "{client:?}, {}, {row}, streamed={streamed}, reasoning kept={keeps}",
                        setup.name
                    );
                    let is_call = |id: &&str| id.starts_with("toolu_");
                    let mut expected: Vec<&str> = if setup.uses_cache {
                        cached.to_vec()
                    } else {
                        cached.iter().copied().filter(is_call).collect()
                    };
                    for (body, more) in sent.iter().zip([&[][..], &["sig-three", "toolu_2"]]) {
                        let three = more.iter().copied();
                        expected.extend(three.filter(|id| setup.uses_cache || is_call(id)));
                        let own = own_blocks(body);
                        // What the client itself sends back without the cache
                        // is not the subject here, only that none is late.
                        let is_right = if setup.uses_cache || !keeps {
                            own == expected
                        } else {
                            !own.iter().any(|id| id == "sig-two" || id == "late")
                        };
                        if !is_right {
                            wrong.push(format!("{context}: {own:?}, not {expected:?}"));
                        }
                        if !body["thinking"].is_object() {
                            wrong.push(format!("{context}: thinking {}", body["thinking"]));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
}

/// A Messages client sends the search back, so what Claude thought after it
/// still comes from the cache.
#[tokio::test]
async fn a_messages_client_still_gets_its_thinking_from_after_a_search() {
    let blocks = [
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
        thinking("two"),
        call("toolu_1"),
    ];
    for setup in &SETUPS {
        for streamed in [false, true] {
            // Act
            let client = Ingress::Anthropic;
            let sent = two_next_requests(client, setup, &blocks, streamed, false).await;

            // Assert
            let context = format!("{}, streamed={streamed}", setup.name);
            let expected: [&[&str]; 2] = if setup.uses_cache {
                [
                    &["sig-two", "toolu_1"],
                    &["sig-two", "toolu_1", "sig-three", "toolu_2"],
                ]
            } else {
                [&["toolu_1"], &["toolu_1", "toolu_2"]]
            };
            for (body, expected) in sent.iter().zip(expected) {
                assert_eq!(own_blocks(body), expected, "{context}");
                let wire = body.to_string();
                assert!(wire.contains("web_search_tool_result"), "{context}: {wire}");
            }
        }
    }
}
