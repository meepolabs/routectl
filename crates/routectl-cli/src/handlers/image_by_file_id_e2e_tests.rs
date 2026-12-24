//! An image a client names by an uploaded file's id: what each provider
//! class receives, and what the client reads when the provider cannot use
//! the id. Every case runs through the real `ingress_handle` and a real
//! egress to the body the upstream got. Upstreams are loopback mocks; no
//! test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::http::StatusCode;
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, Router};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ingress_handle::ingress_handle;
use super::zero_detection_tests::{
    ALIAS, BEDROCK_MODEL_ID, BedrockShape, Case, Egress, Ingress, anthropic_provider, case,
    chat_provider, responses_provider, responses_stream, router_for,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

const FILE_ID: &str = "file-synthetic-1";
const IMAGE_BYTES: &str = "iVBORw0KGgo=";

fn gemini_provider(base: &str) -> ProviderEntry {
    ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
}

/// The Responses surfaces, which take the id.
const RESPONSES_LANES: [(&str, Egress); 3] = [
    ("api key", Egress::Entry(responses_provider)),
    ("chatgpt-oauth", Egress::ResponsesChatgptOauth),
    ("bedrock mantle", Egress::ResponsesMantle),
];

/// Every other provider class, none of which can use the id.
const OTHER_LANES: [(&str, Egress); 7] = [
    ("anthropic-api", Egress::Entry(anthropic_provider)),
    ("anthropic-api mantle", Egress::AnthropicMantle),
    (
        "bedrock invoke",
        Egress::Bedrock {
            shape: BedrockShape::Invoke,
            model_id: BEDROCK_MODEL_ID,
        },
    ),
    (
        "bedrock converse",
        Egress::Bedrock {
            shape: BedrockShape::Converse,
            model_id: BEDROCK_MODEL_ID,
        },
    ),
    ("openai-compat", Egress::Entry(chat_provider)),
    ("openai-compat mantle", Egress::ChatMantle),
    ("gemini", Egress::Entry(gemini_provider)),
];

fn image_by_id() -> Value {
    json!({"type": "input_image", "file_id": FILE_ID, "detail": "high"})
}

fn image_by_data_uri() -> Value {
    json!({"type": "input_image", "detail": "high",
           "image_url": format!("data:image/png;base64,{IMAGE_BYTES}")})
}

/// `image` in each place a Responses client can put one, with how the
/// refusal names that place.
fn places(image: &Value) -> [(&'static str, Value, &'static str); 5] {
    let text = json!({"type": "input_text", "text": "look"});
    let user = |content: Value| json!({"type": "message", "role": "user", "content": content});
    let call = json!({"type": "function_call", "call_id": "c1", "name": "shot", "arguments": "{}"});
    let output =
        |blocks: Value| json!({"type": "function_call_output", "call_id": "c1", "output": blocks});
    [
        (
            "beside text",
            json!([user(json!([text, image]))]),
            "in a user message",
        ),
        (
            "alone in a message",
            json!([user(json!([image]))]),
            "in a user message",
        ),
        (
            "alone in a tool output",
            json!([user(json!([text])), call, output(json!([image]))]),
            "in a tool result",
        ),
        (
            "beside text in a tool output",
            json!([user(json!([text])), call, output(json!([text, image]))]),
            "in a tool result",
        ),
        (
            "in a developer message",
            json!([
                user(json!([text])),
                {"type": "message", "role": "developer", "content": [text, image]},
                user(json!([text]))
            ]),
            "in a system or developer message",
        ),
    ]
}

struct Exchange {
    status: StatusCode,
    client: String,
    upstream: Vec<Value>,
    refusals: Vec<(&'static str, u64)>,
}

async fn exchange(case: &Case) -> Exchange {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(case.upstream.clone())
        .mount(&server)
        .await;
    let router = router_for(case, &server.uri()).await;
    exchange_through(case, router, &server).await
}

/// Send `case` through `router`, whose targets all dial `server`.
async fn exchange_through(case: &Case, router: Router, server: &MockServer) -> Exchange {
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test(Arc::clone(&swap));
    let body = Ok(Bytes::from(
        serde_json::to_vec(&case.body).expect("case body"),
    ));
    let headers = case.headers.clone();
    let resp = match case.ingress {
        Ingress::Anthropic => ingress_handle(state, headers, None, body, AnthropicIngress).await,
        Ingress::Chat => ingress_handle(state, headers, None, body, OpenAiIngress).await,
        Ingress::Responses => ingress_handle(state, headers, None, body, ResponsesIngress).await,
    };
    let status = resp.status();
    let client = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    let upstream = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .map(|r| serde_json::from_slice(&r.body).expect("upstream body is JSON"))
        .collect();
    let refusals = swap
        .load()
        .wire_check_snapshot()
        .local_refusals
        .iter()
        .map(|c| (c.reason.as_str(), c.reading.count))
        .collect();
    // A refused exchange never waits on I/O, so a loop of them can spend the
    // task's whole tokio budget in one poll. Dropping a `MockServer` then
    // blocks this thread on a lock only this thread's scheduler could wake.
    tokio::task::yield_now().await;
    Exchange {
        status,
        client: String::from_utf8_lossy(&client).into_owned(),
        upstream,
        refusals,
    }
}

fn responses_case(
    egress: Egress,
    input: &Value,
    streamed: bool,
    upstream: ResponseTemplate,
) -> Case {
    let body = json!({"model": ALIAS, "input": input, "stream": streamed});
    let mut probe = case(
        "image by file id",
        Ingress::Responses,
        body,
        upstream,
        responses_provider,
    );
    probe.egress = egress;
    probe
}

fn chat_case(egress: Egress, image_url: &Value, upstream: ResponseTemplate) -> Case {
    let body = json!({"model": ALIAS, "max_tokens": 16, "messages": [{"role": "user", "content": [
        {"type": "text", "text": "look"}, {"type": "image_url", "image_url": image_url}]}]});
    let mut probe = case(
        "chat image by file id",
        Ingress::Chat,
        body,
        upstream,
        chat_provider,
    );
    probe.egress = egress;
    probe
}

/// The client reads which image is at fault, where, and what to send
/// instead; the id itself and the provider's name stay out.
fn assert_refused(row: &str, got: &Exchange, location: &str) {
    assert_eq!(
        (got.status, got.upstream.len()),
        (StatusCode::BAD_REQUEST, 0),
        "{row}: {}",
        got.client
    );
    let body: Value = serde_json::from_str(&got.client).expect("error body is JSON");
    assert_eq!(
        body["error"]["type"], "invalid_request_error",
        "{row}: {body}"
    );
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains(location), "{row}: {message}");
    assert!(
        message.contains("send the image as a URL or a data URI"),
        "{row}: {message}"
    );
    assert!(!got.client.contains(FILE_ID), "{row}: {message}");
    assert_eq!(got.refusals, [("unrepresentable", 1)], "{row}");
}

#[tokio::test]
async fn a_responses_provider_receives_an_image_by_file_id_as_the_client_sent_it() {
    let mut mismatches = Vec::new();
    for (lane, egress) in RESPONSES_LANES {
        for (place, input, _) in places(&image_by_id()) {
            let probe = responses_case(egress, &input, false, responses_stream());

            let got = exchange(&probe).await;

            assert_eq!(
                got.status,
                StatusCode::OK,
                "{lane}, {place}: {}",
                got.client
            );
            let sent: Vec<&Value> = got.upstream.iter().map(|body| &body["input"]).collect();
            if sent != [&input] {
                mismatches.push(format!("{lane}, {place}: sent {}", json!(sent)));
            }
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[tokio::test]
async fn a_provider_that_cannot_use_a_file_id_refuses_the_image_with_a_clear_error() {
    for (lane, egress) in OTHER_LANES {
        for (place, input, location) in places(&image_by_id()) {
            for streamed in [false, true] {
                let probe = responses_case(egress, &input, streamed, ResponseTemplate::new(500));

                let got = exchange(&probe).await;

                let row = format!("{lane}, {place}, streamed={streamed}");
                assert_refused(&row, &got, location);
            }
        }
    }
}

/// A router whose alias walks `chain` in order, every entry aimed at `base`.
async fn chain_router(chain: &[fn(&str) -> ProviderEntry], base: &str) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let mut config = Config {
        retry,
        ..Default::default()
    };
    let mut nicknames = Vec::new();
    for (i, entry) in chain.iter().enumerate() {
        let (provider, nickname) = (format!("p{i}"), format!("m{i}"));
        config.providers.insert(provider.clone(), entry(base));
        let model = ModelEntry::new(&provider, "upstream");
        config.models.insert(nickname.clone(), model);
        nicknames.push(nickname);
    }
    config.aliases = BTreeMap::from([(ALIAS.to_string(), AliasValue::Chain(nicknames))]);
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    let cookies = tempfile::tempdir().expect("cookie scratch");
    crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        secrets,
        cookies.path().join("chatgpt.json"),
        false,
    )
    .await
    .expect("build router")
}

/// Each target that cannot use the id refuses on its own and the walk goes
/// on, so the last target, a Responses one, serves the client's image.
#[tokio::test]
async fn a_fallback_chain_reaches_a_later_responses_provider_with_the_file_id() {
    let chain = [
        anthropic_provider,
        chat_provider,
        gemini_provider,
        responses_provider,
    ];
    for (place, input, _) in places(&image_by_id()) {
        for streamed in [false, true] {
            // Arrange
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/responses"))
                .respond_with(responses_stream())
                .mount(&server)
                .await;
            let router = chain_router(&chain, &server.uri()).await;
            let probe = responses_case(
                Egress::Entry(responses_provider),
                &input,
                streamed,
                responses_stream(),
            );

            // Act
            let got = exchange_through(&probe, router, &server).await;

            // Assert
            let row = format!("{place}, streamed={streamed}");
            assert_eq!(got.status, StatusCode::OK, "{row}: {}", got.client);
            assert_eq!(got.upstream.len(), 1, "{row}: only the last target dialed");
            assert_eq!(got.upstream[0]["input"], input, "{row}");
            assert_eq!(got.refusals, [("unrepresentable", 1); 3], "{row}");
        }
    }
}

/// The control for the refusal above: the same requests with the image
/// inline are dialed, and outside a system-voice turn carry its bytes.
#[tokio::test]
async fn the_same_requests_with_an_inline_image_reach_every_provider_class() {
    for (lane, egress) in OTHER_LANES.into_iter().chain(RESPONSES_LANES) {
        for (place, input, location) in places(&image_by_data_uri()) {
            let probe = responses_case(egress, &input, false, ResponseTemplate::new(500));

            let got = exchange(&probe).await;

            assert_eq!(got.upstream.len(), 1, "{lane}, {place}: {}", got.client);
            // Gemini has no media slot in a tool result and leaves a placeholder.
            if location == "in a user message" {
                let sent = got.upstream[0].to_string();
                assert!(sent.contains(IMAGE_BYTES), "{lane}, {place}: {sent}");
            }
        }
    }
}

/// An assistant message has no image slot on the Responses wire, so an id
/// there is refused rather than left out.
#[tokio::test]
async fn an_image_by_file_id_in_an_assistant_message_is_refused_by_every_provider() {
    let input = json!([
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "message", "role": "assistant",
         "content": [{"type": "output_text", "text": "here"}, image_by_id()]},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go on"}]}
    ]);
    for (lane, egress) in OTHER_LANES.into_iter().chain(RESPONSES_LANES) {
        let probe = responses_case(egress, &input, false, ResponseTemplate::new(500));

        let got = exchange(&probe).await;

        let error = format!("{lane}: {}", got.client);
        assert_eq!(got.status, StatusCode::BAD_REQUEST, "{error}");
        assert_eq!(got.upstream.len(), 0, "{error}");
        assert!(got.client.contains("in an assistant message"), "{error}");
        assert!(!got.client.contains(FILE_ID), "{error}");
    }
}

#[tokio::test]
async fn a_chat_clients_image_part_reaches_a_chat_provider_verbatim() {
    let rows = [
        json!({"file_id": FILE_ID, "detail": "low"}),
        json!({"file_id": FILE_ID, "zz_future": {"k": 1}}),
        json!({"detail": "low"}),
        json!({"url": "https://example.com/a.png", "file_id": FILE_ID}),
    ];
    for image_url in rows {
        let probe = chat_case(
            Egress::Entry(chat_provider),
            &image_url,
            ResponseTemplate::new(500),
        );

        let got = exchange(&probe).await;

        assert_eq!(got.upstream.len(), 1, "{image_url}: {}", got.client);
        assert_eq!(
            got.upstream[0]["messages"], probe.body["messages"],
            "{image_url}"
        );
    }
}

#[tokio::test]
async fn a_chat_clients_image_by_file_id_reaches_a_responses_provider_and_no_other_dialect() {
    let image_url = json!({"file_id": FILE_ID, "detail": "low"});
    for (lane, egress) in RESPONSES_LANES {
        let got = exchange(&chat_case(egress, &image_url, responses_stream())).await;

        assert_eq!(got.upstream.len(), 1, "{lane}: {}", got.client);
        assert_eq!(
            got.upstream[0]["input"][0]["content"][1],
            json!({"type": "input_image", "file_id": FILE_ID, "detail": "low"}),
            "{lane}"
        );
    }
    let chat_lanes = ["openai-compat", "openai-compat mantle"];
    for (lane, egress) in OTHER_LANES {
        if chat_lanes.contains(&lane) {
            continue;
        }
        let got = exchange(&chat_case(egress, &image_url, ResponseTemplate::new(500))).await;

        assert_refused(lane, &got, "in a user message");
    }
}

/// A Chat conversation that made `call` and then shows an image by file id.
fn chat_case_after_call(egress: Egress, call: &Value) -> Case {
    let image_url = json!({"file_id": FILE_ID, "detail": "low"});
    let mut probe = chat_case(egress, &image_url, ResponseTemplate::new(500));
    let shown = probe.body["messages"][0].take();
    probe.body["messages"] = json!([
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": null, "tool_calls": [call]},
        {"role": "tool", "tool_call_id": "call_1", "content": "3 rows"},
        shown
    ]);
    probe
}

/// Where neither can be sent, the client is told of the past freeform call.
/// The same conversation with a function call shows the image is refused too.
#[tokio::test]
async fn a_past_freeform_call_is_named_before_an_image_by_file_id_where_neither_can_be_sent() {
    let freeform = json!({"id": "call_1", "type": "custom",
                          "custom": {"name": "run_query", "input": "x"}});
    let function = json!({"id": "call_1", "type": "function",
                          "function": {"name": "lookup", "arguments": "{}"}});
    let refusing_both = OTHER_LANES
        .into_iter()
        .filter(|(lane, _)| !lane.starts_with("openai-compat"));
    for (lane, egress) in refusing_both {
        // Act
        let both = exchange(&chat_case_after_call(egress, &freeform)).await;
        let image_only = exchange(&chat_case_after_call(egress, &function)).await;

        // Assert
        let error: Value = serde_json::from_str(&both.client).expect("error body is JSON");
        assert_eq!(
            (both.status, both.upstream.len(), both.refusals),
            (StatusCode::BAD_REQUEST, 0, vec![("unrepresentable", 1)]),
            "{lane}: {error}"
        );
        assert_eq!(
            error["error"],
            json!({"message": "upstream error (HTTP 400): routectl refused the request before \
                               egress: a past freeform tool call cannot be sent in this \
                               provider's format",
                   "type": "invalid_request_error", "param": null,
                   "code": "invalid_request_error"}),
            "{lane}"
        );
        assert_refused(lane, &image_only, "in a user message");
    }
}
