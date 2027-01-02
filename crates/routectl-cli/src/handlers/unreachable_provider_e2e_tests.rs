//! What a provider that cannot be reached leaves in the log and gives the
//! client, on every lane, whole and streamed: the real `ingress_handle` and
//! the real egress against loopback servers that refuse the connection, hang
//! up, or cut their reply short. Every event at every level is captured, the
//! HTTP libraries' own included.

use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::extract::State;
use axum::response::Response;
use routectl_router::config::PoolEntry;
use routectl_router::{ProviderEntry, Router};
use routectl_testkit::{CapturedEvent, ClosingServer, with_capture};
use serde_json::json;
use wiremock::ResponseTemplate;

use super::opening_rig;
use crate::handlers::ingress_handle::ingress_handle;
use crate::handlers::messages_count_tokens::count_tokens;
use crate::handlers::reply_content_e2e_tests::request;
use crate::handlers::zero_detection_tests::{
    ALIAS, BEDROCK_MODEL_ID, BedrockShape, Case, Egress, Ingress, PROVIDER, anthropic_provider,
    bedrock_case, case, chat_provider, json_headers, responses_provider, router_for,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::server::AppState;

/// Planted in the path of the configured `base_url`.
const BASE_MARK: &str = "PLANTEDBASE";
/// What the Gemini lane sends after the `?` of a streamed request.
const QUERY: &str = "alt=sse";
const REPLY_HTTP_0: &str = "upstream error (HTTP 0)";
const REPLY_BAD_BODY: &str = "upstream response could not be processed";
const REPLY_CUT_SSE: &str = "streaming: Transport error: error decoding response body";

/// One egress: how its provider is built, whether an operator wrote its base
/// URL, the path its log lines show, and what a client is told when a
/// successful reply is cut short. Pairs are (whole, streamed).
struct Lane {
    name: &'static str,
    egress: Egress,
    is_configured_base: bool,
    shown: (&'static str, &'static str),
    cut: (&'static str, &'static str),
}

fn gemini_provider(base: &str) -> ProviderEntry {
    ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
}

fn bedrock(shape: BedrockShape) -> Egress {
    Egress::Bedrock {
        shape,
        model_id: BEDROCK_MODEL_ID,
    }
}

fn lanes() -> Vec<Lane> {
    let configured = |name, egress, shown, cut| Lane {
        name,
        egress,
        is_configured_base: true,
        shown,
        cut,
    };
    let built_in = |name, egress, shown, cut| Lane {
        name,
        egress,
        is_configured_base: false,
        shown,
        cut,
    };
    vec![
        configured(
            "anthropic-messages",
            Egress::Entry(anthropic_provider),
            ("/[redacted]/v1/messages", "/[redacted]/v1/messages"),
            (REPLY_BAD_BODY, REPLY_CUT_SSE),
        ),
        configured(
            "openai-chat",
            Egress::Entry(chat_provider),
            (
                "/[redacted]/chat/completions",
                "/[redacted]/chat/completions",
            ),
            (
                REPLY_BAD_BODY,
                "streaming: provider `openai-compat:p`: SSE error: Transport error: error \
                 decoding response body",
            ),
        ),
        configured(
            "openai-responses",
            Egress::Entry(responses_provider),
            ("/[redacted]/responses", "/[redacted]/responses"),
            (REPLY_CUT_SSE, REPLY_CUT_SSE),
        ),
        configured(
            "openai-responses, ChatGPT login",
            Egress::ResponsesChatgptOauth,
            ("/[redacted]/responses", "/[redacted]/responses"),
            (REPLY_CUT_SSE, REPLY_CUT_SSE),
        ),
        configured(
            "gemini",
            Egress::Entry(gemini_provider),
            (
                "/[redacted]/models/upstream:generateContent",
                "/[redacted]/models/upstream:streamGenerateContent",
            ),
            (REPLY_HTTP_0, REPLY_CUT_SSE),
        ),
        built_in(
            "bedrock-invoke",
            bedrock(BedrockShape::Invoke),
            (
                "/model/us.anthropic.claude-sonnet-4-5/invoke",
                "/model/us.anthropic.claude-sonnet-4-5/invoke-with-response-stream",
            ),
            (
                REPLY_BAD_BODY,
                "streaming: bedrock upstream byte read failed: error decoding response body",
            ),
        ),
        built_in(
            "bedrock-converse",
            bedrock(BedrockShape::Converse),
            (
                "/model/us.anthropic.claude-sonnet-4-5/converse",
                "/model/us.anthropic.claude-sonnet-4-5/converse-stream",
            ),
            (
                REPLY_BAD_BODY,
                "streaming: bedrock converse upstream byte read failed: error decoding response \
                 body",
            ),
        ),
        built_in(
            "anthropic-messages on aws",
            Egress::AnthropicMantle,
            ("/anthropic/v1/messages", "/anthropic/v1/messages"),
            (REPLY_BAD_BODY, REPLY_CUT_SSE),
        ),
        built_in(
            "openai-chat on aws",
            Egress::ChatMantle,
            ("/openai/v1/chat/completions", "/openai/v1/chat/completions"),
            (
                REPLY_BAD_BODY,
                "streaming: provider `p`: SSE error: Transport error: error decoding response body",
            ),
        ),
        built_in(
            "openai-responses on aws",
            Egress::ResponsesMantle,
            ("/openai/v1/responses", "/openai/v1/responses"),
            (REPLY_CUT_SSE, REPLY_CUT_SSE),
        ),
    ]
}

const fn pick(pair: (&'static str, &'static str), streamed: bool) -> &'static str {
    if streamed { pair.1 } else { pair.0 }
}

impl Lane {
    fn base(&self, origin: &str) -> String {
        if self.is_configured_base {
            format!("{origin}/{BASE_MARK}/v1")
        } else {
            origin.to_string()
        }
    }

    fn case(&self, streamed: bool) -> Case {
        let mut case = case(
            self.name,
            Ingress::Anthropic,
            request(Ingress::Anthropic, streamed),
            ResponseTemplate::new(200),
            anthropic_provider,
        );
        case.egress = self.egress;
        case
    }

    /// Send one request to this lane at `origin`.
    async fn ask(&self, origin: &str, streamed: bool) -> (Reply, Vec<CapturedEvent>) {
        let case = self.case(streamed);
        Box::pin(with_capture(async {
            let router = router_for(&case, &self.base(origin)).await;
            send(router, case.body.clone()).await
        }))
        .await
    }
}

#[derive(Debug, PartialEq)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    /// The Messages error envelope a failure before any content gives.
    fn error(status: u16, message: &str) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: json!({"error": {"message": message, "type": "api_error"}, "type": "error"})
                .to_string(),
        }
    }

    async fn of(resp: Response) -> Self {
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
            .collect();
        let body = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        Self {
            status,
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }
}

fn state_of(router: Router) -> Arc<AppState> {
    AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)))
}

async fn send(router: Router, body: serde_json::Value) -> Reply {
    let body = Bytes::from(serde_json::to_vec(&body).unwrap());
    let resp = ingress_handle(
        state_of(router),
        json_headers(),
        None,
        Ok(body),
        AnthropicIngress,
    )
    .await;
    Reply::of(resp).await
}

/// An address that refuses connections. The bound socket is held, so no other
/// test can take the port.
fn refusing() -> (tokio::net::TcpSocket, String) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let origin = format!("http://{}", socket.local_addr().unwrap());
    (socket, origin)
}

/// The `error` field of each line saying a target failed.
fn failures(events: &[CapturedEvent]) -> Vec<&str> {
    events
        .iter()
        .filter(|e| {
            e.level == tracing::Level::WARN
                && (e.message.starts_with("chain exhausted") || e.message == "fallback to next")
        })
        .map(|e| e.field("error").expect("the error"))
        .collect()
}

/// The `error` field of the one WARN saying the client got a reduced message.
#[track_caller]
fn sanitized_error(events: &[CapturedEvent]) -> Option<&str> {
    let lines: Vec<&CapturedEvent> = events
        .iter()
        .filter(|e| e.message == "upstream error sanitized in HTTP response")
        .collect();
    assert_eq!(lines.len(), 1, "{events:#?}");
    assert_eq!(lines[0].level, tracing::Level::WARN);
    lines[0].field("error")
}

#[track_caller]
fn assert_unlogged(events: &[CapturedEvent], planted: &str, what: &str) {
    for event in events {
        assert!(
            !format!("{event:?}").contains(planted),
            "{what}: {planted} reached the log: {event:#?}"
        );
    }
}

#[track_caller]
fn assert_one_failure(events: &[CapturedEvent], expected: &str, what: &str) {
    let failures = failures(events);
    assert_eq!(failures.len(), 1, "{what}: {failures:#?}");
    assert!(
        failures[0].contains(&format!("\"{expected}\"")),
        "{what}: expected {expected}, got {}",
        failures[0]
    );
}

#[tokio::test]
async fn an_unreachable_provider_is_logged_by_address_name_path_and_reason() {
    for lane in lanes() {
        for streamed in [false, true] {
            // Arrange
            let what = format!("{}, streamed={streamed}", lane.name);
            let path = pick(lane.shown, streamed);
            let hangs_up = ClosingServer::start(|_| Vec::new()).await;
            let (_held, refuses) = refusing();

            // Act
            let (hung_up_on, after_hang_up) = lane.ask(&hangs_up.uri(), streamed).await;
            let (refused, after_refusal) = lane.ask(&refuses, streamed).await;

            // Assert: what the log must not hold was in the request.
            let heads = hangs_up.heads();
            assert_eq!(heads.len(), 1, "{what}");
            assert_eq!(heads[0].contains(BASE_MARK), lane.is_configured_base);
            assert_eq!(
                heads[0].contains(QUERY),
                lane.name == "gemini" && streamed,
                "{what}"
            );
            for (events, origin, reason) in [
                (&after_hang_up, hangs_up.uri(), "connection closed"),
                (&after_refusal, refuses, "connection refused"),
            ] {
                assert_unlogged(events, BASE_MARK, &what);
                assert_unlogged(events, QUERY, &what);
                assert_one_failure(
                    events,
                    &format!("could not reach {origin}{path} (provider: {PROVIDER}): {reason}"),
                    &what,
                );
            }
            // Assert: the client learns none of it.
            assert_eq!(hung_up_on, Reply::error(502, REPLY_HTTP_0), "{what}");
            assert_eq!(refused, Reply::error(502, REPLY_HTTP_0), "{what}");
        }
    }
}

#[tokio::test]
async fn a_token_count_to_an_unreachable_provider_is_logged_the_same_way() {
    let aimed = bedrock_case(
        "count",
        BedrockShape::Invoke,
        json!({}),
        ResponseTemplate::new(200),
    );
    let rows = [
        (
            lanes().remove(0).case(false),
            format!("/{BASE_MARK}/v1"),
            "/[redacted]/v1/messages/count_tokens",
        ),
        (
            aimed,
            String::new(),
            "/model/us.anthropic.claude-sonnet-4-5/count-tokens",
        ),
    ];
    for (case, base_path, shown) in rows {
        // Arrange
        let hangs_up = ClosingServer::start(|_| Vec::new()).await;
        let origin = hangs_up.uri();
        let body = json!({"model": ALIAS, "messages": [{"role": "user", "content": "hi"}]});

        // Act
        let (reply, events) = Box::pin(with_capture(async {
            let router = router_for(&case, &format!("{origin}{base_path}")).await;
            let body = Bytes::from(body.to_string());
            Reply::of(count_tokens(State(state_of(router)), json_headers(), None, Ok(body)).await)
                .await
        }))
        .await;

        // Assert
        assert!(hangs_up.heads()[0].contains(&base_path), "{shown}");
        assert_unlogged(&events, BASE_MARK, shown);
        assert_eq!(
            sanitized_error(&events),
            Some(
                format!(
                    "could not reach {origin}{shown} (provider: {PROVIDER}): connection closed"
                )
                .as_str()
            ),
        );
        assert_eq!(reply, Reply::error(502, REPLY_HTTP_0), "{shown}");
    }
}

/// The start of a reply that announces more than it sends.
fn cut_reply(status: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: 900\r\n\r\n")
        .into_bytes()
}

#[tokio::test]
async fn a_reply_cut_short_leaves_the_configured_path_and_the_query_out_of_the_log() {
    for lane in lanes() {
        for streamed in [false, true] {
            for (status, expected) in [
                ("200 OK", Reply::error(502, pick(lane.cut, streamed))),
                ("500 Oops", Reply::error(500, "upstream error (HTTP 500)")),
            ] {
                // Arrange
                let what = format!("{}, streamed={streamed}, {status}", lane.name);
                let cuts = ClosingServer::start(move |_| cut_reply(status)).await;

                // Act
                let (reply, events) = lane.ask(&cuts.uri(), streamed).await;

                // Assert
                assert_eq!(cuts.heads()[0].contains(BASE_MARK), lane.is_configured_base);
                assert!(
                    events
                        .iter()
                        .any(|e| format!("{e:?}").contains("error decoding response body")),
                    "{what}: the cut is logged: {events:#?}"
                );
                assert_unlogged(&events, BASE_MARK, &what);
                assert_unlogged(&events, QUERY, &what);
                assert_eq!(reply, expected, "{what}");
            }
        }
    }
}

/// The second case is a failure the vendor reports inside a stream: like an
/// unreachable provider it has no HTTP status, but its text is the vendor's.
#[tokio::test]
async fn what_the_vendor_answered_stays_off_the_reduced_message_line() {
    const ANSWER_MARK: &str = "PLANTEDANSWER";
    let refusal = json!({"error": {"type": "api_error", "message": ANSWER_MARK}}).to_string();
    let failed = json!({"type": "response.failed", "response": {
        "id": "r", "status": "failed", "model": "m", "output": [],
        "error": {"code": "server_error", "message": ANSWER_MARK}}});
    let failed = format!("event: response.failed\ndata: {failed}\n\n");
    let rows = [
        (
            0,
            "500 Oops",
            refusal,
            500,
            format!("upstream error (HTTP 500): {ANSWER_MARK}"),
        ),
        (2, "200 OK", failed, 502, REPLY_HTTP_0.to_string()),
    ];
    for (lane, status, body, status_shown, message) in rows {
        // Arrange
        let lane = lanes().remove(lane);
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let answers = ClosingServer::start(move |_| answer.clone().into_bytes()).await;

        // Act
        let (reply, events) = lane.ask(&answers.uri(), false).await;

        // Assert
        assert!(
            events
                .iter()
                .any(|e| format!("{e:?}").contains(ANSWER_MARK)),
            "{}: another line shows the answer",
            lane.name
        );
        assert_eq!(sanitized_error(&events), None, "{}", lane.name);
        let line = events
            .iter()
            .find(|e| e.message == "upstream error sanitized in HTTP response");
        assert!(!format!("{line:?}").contains(ANSWER_MARK), "{line:?}");
        assert_eq!(reply, Reply::error(status_shown, &message), "{}", lane.name);
    }
}

/// Entries that share an address differ only by name, so each line has to
/// name the entry it dialed: here the two targets of a chain, then the two
/// login seats of a pool.
#[tokio::test]
async fn each_line_names_the_entry_it_dialed_when_entries_share_an_address() {
    let (_held, origin) = refusing();
    let seats = || {
        ["team-a", "team-b"]
            .map(|name| (name, opening_rig::oauth_seat(&origin, "", name)))
            .to_vec()
    };
    let chain = opening_rig::config(
        seats(),
        &[("one", "team-a", "x"), ("two", "team-b", "y")],
        &[(ALIAS, &["one", "two"])],
    );
    let mut pool = opening_rig::config(seats(), &[("one", "team", "x")], &[(ALIAS, &["one"])]);
    pool.pools.insert(
        "team".to_string(),
        PoolEntry::new(vec!["team-a".into(), "team-b".into()]),
    );
    for (what, config) in [("a chain", chain), ("a pool", pool)] {
        // Act
        let (reply, events) = Box::pin(with_capture(async {
            let router = opening_rig::build(config).await;
            send(router, request(Ingress::Anthropic, false)).await
        }))
        .await;

        // Assert
        assert_eq!(reply, Reply::error(502, REPLY_HTTP_0), "{what}");
        for name in ["team-a", "team-b"] {
            let expected = format!(
                "could not reach {origin}/v1/messages (provider: {name}): connection refused"
            );
            assert!(
                failures(&events)
                    .iter()
                    .any(|error| error.contains(&expected)),
                "{what}: no line for {name}: {events:#?}"
            );
        }
    }
}
