//! A Mantle account refuses encrypted reasoning another account made. The
//! real Responses provider sends each request to a mock upstream, so what is
//! asserted is the body on the wire: the refused target is asked once more
//! with every encrypted reasoning item gone and nothing else changed, and the
//! refusal teaches the router nothing.

#![cfg(feature = "openai-responses")]

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::StreamExt;
use routectl_core::{
    ANTHROPIC_CLAUDE_V1, BEDROCK_MANTLE, CODEX_OAUTH, ChatRequest, ContentPart, KnownContentPart,
    Message, MessageContent, OPENAI_RESPONSES_V1, ReasoningDetail, ReasoningDetailKind,
    ReplayScheme, Role, reasoning_envelope,
};
use routectl_providers::openai_responses::{AuthKind, OpenAiResponsesConfig};
use routectl_router::{
    AliasValue, Config, DispatchMeta, ProviderEntry, ResolvedModel, Router, RouterOptions,
};
use routectl_testkit::capture_lines;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

mod common;

/// The refusals a Mantle account answered with, verbatim.
const CROSS_ACCOUNT_REJECTION: &str = r#"{"error":{"code":"validation_error","message":"encrypted reasoning was created for a different account or provider","param":null,"type":"invalid_request_error"}}"#;
const PREFIX_REJECTION: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

const BLOB: &str = "rsn_SYNTHETIC-BLOB";
/// Reasoning the asked account made itself.
const OWN_BLOB: &str = "rsn_SYNTHETIC-OWN-BLOB";
const ITEM_ID: &str = "rs_SYNTHETIC-ITEM";
const NATIVE_REDACTED: &str = "SYNTHETIC-CLAUDE-REDACTED";

/// Which requests the upstream refuses.
#[derive(Clone, Copy)]
enum Refuses {
    EncryptedReasoning,
    OthersReasoning,
    Everything,
    Nothing,
}

struct Account {
    refuses: Refuses,
    rejection: &'static str,
}

impl Respond for Account {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: Value = request.body_json().expect("a JSON body");
        let refused = match self.refuses {
            Refuses::EncryptedReasoning => encrypted_items(&body) > 0,
            Refuses::OthersReasoning => {
                let items = body["input"].as_array().expect("input items");
                items
                    .iter()
                    .any(|item| is_encrypted_item(item) && item["encrypted_content"] != OWN_BLOB)
            }
            Refuses::Everything => true,
            Refuses::Nothing => false,
        };
        if refused {
            return ResponseTemplate::new(400)
                .insert_header("content-type", "application/json")
                .set_body_string(self.rejection);
        }
        ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(served_sse())
    }
}

fn served_sse() -> String {
    [
        json!({"type": "response.created", "response": {
            "id": "resp_ok", "object": "response", "status": "in_progress", "model": "wire"}}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": {
            "type": "message", "id": "msg_1", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "item_id": "msg_1", "output_index": 0,
               "content_index": 0, "delta": "pong"}),
        json!({"type": "response.completed", "response": {
            "id": "resp_ok", "object": "response", "status": "completed", "model": "wire",
            "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                        "content": [{"type": "output_text", "text": "pong"}]}],
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect()
}

fn is_encrypted_item(item: &Value) -> bool {
    item["type"] == "reasoning" && item.get("encrypted_content").is_some()
}

fn encrypted_items(body: &Value) -> usize {
    let items = body["input"].as_array().expect("input items");
    items.iter().filter(|item| is_encrypted_item(item)).count()
}

/// `body` as it reads once its encrypted reasoning items are taken out.
fn without_encrypted_items(body: &Value) -> Value {
    let mut body = body.clone();
    body["input"]
        .as_array_mut()
        .expect("input items")
        .retain(|item| !is_encrypted_item(item));
    body
}

async fn account(refuses: Refuses, rejection: &'static str) -> MockServer {
    let server = MockServer::start().await;
    answer_with(&server, refuses, rejection).await;
    server
}

async fn answer_with(server: &MockServer, refuses: Refuses, rejection: &'static str) {
    Mock::given(method("POST"))
        .respond_with(Account { refuses, rejection })
        .mount(server)
        .await;
}

async fn bodies(server: &MockServer) -> Vec<Value> {
    let requests = server.received_requests().await.expect("captured requests");
    requests
        .iter()
        .map(|request| request.body_json().expect("a JSON body"))
        .collect()
}

/// A chain over `accounts`, each its own Mantle provider entry.
fn router(accounts: &[&MockServer]) -> Router {
    let mut config = Config::default();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    let mut chain = Vec::new();
    for (position, server) in accounts.iter().enumerate() {
        let provider_name = format!("account-{position}");
        let nickname = format!("model-{position}");
        let mut cfg = OpenAiResponsesConfig::new(&provider_name, "test-key");
        cfg.auth_kind = AuthKind::BedrockMantle;
        cfg.base_url = server.uri();
        config.providers.insert(
            provider_name.clone(),
            ProviderEntry::openai_responses(common::file_ref("k")),
        );
        models.insert(
            nickname.clone(),
            Arc::new(ResolvedModel::new(
                &nickname,
                &provider_name,
                Arc::new(common::ScratchJar::new().provider(cfg)),
                format!("wire-{position}"),
            )),
        );
        chain.push(nickname);
    }
    config
        .aliases
        .insert("chain".into(), AliasValue::Chain(chain));
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn detail(kind: ReasoningDetailKind, format: &str, id: &str, payload: Value) -> ReasoningDetail {
    ReasoningDetail {
        kind,
        id: Some(id.into()),
        format: Some(format.into()),
        index: None,
        payload,
    }
}

fn encrypted(format: &str, id: &str) -> ReasoningDetail {
    encrypted_blob(format, id, BLOB)
}

fn encrypted_blob(format: &str, id: &str, blob: &str) -> ReasoningDetail {
    let payload = json!({"encrypted_content": blob});
    detail(ReasoningDetailKind::Encrypted, format, id, payload)
}

fn redacted(data: &str) -> ContentPart {
    ContentPart::Known(KnownContentPart::RedactedThinking {
        data: data.into(),
        extras: serde_json::Map::new(),
    })
}

fn envelope(format: &str) -> ContentPart {
    redacted(&reasoning_envelope::wrap(format, Some(ITEM_ID), BLOB))
}

fn message(role: Role, content: MessageContent, details: Vec<ReasoningDetail>) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: details,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A tool-using history whose assistant turn holds `reasoning_parts` ahead of
/// a Claude thinking part, a native redacted part, text and a call, with
/// `details` beside them.
fn request(reasoning_parts: Vec<ContentPart>, details: Vec<ReasoningDetail>) -> ChatRequest {
    let mut parts = reasoning_parts;
    parts.extend([
        ContentPart::Known(KnownContentPart::Thinking {
            thinking: "claude thought".into(),
            signature: Some("claude-signature".into()),
            extras: serde_json::Map::new(),
        }),
        redacted(NATIVE_REDACTED),
    ]);
    let readable: Vec<ContentPart> = serde_json::from_value(json!([
        {"type": "text", "text": "looking it up"},
        {"type": "tool_use", "id": "call_1", "name": "lookup", "input": {"q": "caf\u{e9}"}}
    ]))
    .expect("content parts");
    parts.extend(readable);
    let answer: Vec<ContentPart> = serde_json::from_value(json!([
        {"type": "tool_result", "tool_use_id": "call_1", "content": "found"}
    ]))
    .expect("content parts");
    ChatRequest {
        model: "chain".into(),
        max_tokens: Some(64),
        messages: vec![
            message(Role::User, MessageContent::Text("hi".into()), Vec::new()),
            message(Role::Assistant, MessageContent::Parts(parts), details),
            message(Role::User, MessageContent::Parts(answer), Vec::new()),
        ]
        .into(),
        ..Default::default()
    }
}

#[derive(Clone, Copy, Debug)]
enum Surface {
    Whole,
    Streamed,
}

const SURFACES: [Surface; 2] = [Surface::Whole, Surface::Streamed];

/// Dispatch to the end, returning whether the request was served.
async fn send(router: &Router, surface: Surface, req: ChatRequest) -> (bool, DispatchMeta) {
    match surface {
        Surface::Whole => {
            let sent = router
                .complete_with_options(req, RouterOptions::new())
                .await;
            (sent.result.is_ok(), sent.meta)
        }
        Surface::Streamed => {
            let sent = router.stream_with_options(req, RouterOptions::new()).await;
            let served = match sent.result {
                Ok(body) => body.collect::<Vec<_>>().await.iter().all(Result::is_ok),
                Err(_) => false,
            };
            (served, sent.meta)
        }
    }
}

fn assert_nothing_learned(router: &Router, meta: &DispatchMeta, row: &str) {
    assert!(meta.learned_capabilities.is_empty(), "{row}: learned rows");
    assert!(meta.cleared_capabilities.is_empty(), "{row}: cleared rows");
    assert!(
        router.learned_capability_snapshot().is_empty(),
        "{row}: the registry"
    );
}

/// One history shape: its name, its request, the encrypted items the lane is
/// sent, and the artifacts and schemes the repair reports.
struct Carrier {
    name: &'static str,
    req: ChatRequest,
    on_wire: usize,
    artifacts: usize,
    schemes: Vec<ReplayScheme>,
}

fn carriers() -> Vec<Carrier> {
    let mantle = || encrypted(BEDROCK_MANTLE, ITEM_ID);
    let summary = detail(
        ReasoningDetailKind::Summary,
        BEDROCK_MANTLE,
        ITEM_ID,
        json!({"text": "why"}),
    );
    vec![
        Carrier {
            name: "detail",
            req: request(vec![], vec![mantle()]),
            on_wire: 1,
            artifacts: 1,
            schemes: vec![ReplayScheme::Mantle],
        },
        Carrier {
            name: "redacted_thinking part",
            req: request(vec![envelope(BEDROCK_MANTLE)], vec![]),
            on_wire: 1,
            artifacts: 1,
            schemes: vec![ReplayScheme::Mantle],
        },
        Carrier {
            name: "a detail in front of a part the egress holds back",
            req: request(vec![envelope(BEDROCK_MANTLE)], vec![mantle()]),
            on_wire: 1,
            artifacts: 2,
            schemes: vec![ReplayScheme::Mantle],
        },
        Carrier {
            name: "an item with a summary",
            req: request(vec![], vec![summary, mantle()]),
            on_wire: 1,
            artifacts: 2,
            schemes: vec![ReplayScheme::Mantle],
        },
        Carrier {
            name: "an unestablished scheme beside the lane's own",
            req: request(
                vec![],
                vec![encrypted(OPENAI_RESPONSES_V1, "rs_other"), mantle()],
            ),
            on_wire: 2,
            artifacts: 2,
            schemes: vec![ReplayScheme::Gray, ReplayScheme::Mantle],
        },
        Carrier {
            name: "an unestablished scheme alone",
            req: request(vec![], vec![encrypted(OPENAI_RESPONSES_V1, ITEM_ID)]),
            on_wire: 1,
            artifacts: 1,
            schemes: vec![ReplayScheme::Gray],
        },
    ]
}

#[tokio::test]
async fn a_cross_account_refusal_is_answered_once_without_the_encrypted_reasoning() {
    for surface in SURFACES {
        for carrier in carriers() {
            // Arrange
            let row = format!("{surface:?}, {}", carrier.name);
            let server = account(Refuses::EncryptedReasoning, CROSS_ACCOUNT_REJECTION).await;
            let router = router(&[&server]);

            // Act: the same history twice.
            let (served, meta) = send(&router, surface, carrier.req.clone()).await;
            let (served_again, meta_again) = send(&router, surface, carrier.req).await;

            // Assert: each request carries its reasoning first, then goes out
            // once more with only the encrypted items gone.
            assert!(served && served_again, "{row}: served");
            let sent = bodies(&server).await;
            assert_eq!(sent.len(), 4, "{row}: two calls per request");
            assert_eq!(encrypted_items(&sent[0]), carrier.on_wire, "{row}");
            assert_eq!(sent[1], without_encrypted_items(&sent[0]), "{row}");
            assert_eq!(sent[2..], sent[..2], "{row}: the next request");

            for meta in [&meta, &meta_again] {
                assert_nothing_learned(&router, meta, &row);
                let [record] = meta.replay_degradations.as_slice() else {
                    panic!("{row}: one repair record");
                };
                assert_eq!(record.artifact_count, carrier.artifacts, "{row}");
                assert_eq!(record.source_schemes, carrier.schemes, "{row}");
                assert_eq!(record.target_lane, ReplayScheme::Mantle, "{row}");
                assert!(record.repair_succeeded && !record.learned, "{row}");
            }
        }
    }
}

#[tokio::test]
async fn an_account_is_still_sent_its_own_reasoning_after_a_cross_account_refusal() {
    // The tag Responses clients' reasoning arrives under, and the lane's own.
    for format in [OPENAI_RESPONSES_V1, BEDROCK_MANTLE] {
        for surface in SURFACES {
            // Arrange: a turn holding another account's reasoning was refused
            // and repaired.
            let row = format!("{surface:?}, {format}");
            let server = account(Refuses::OthersReasoning, CROSS_ACCOUNT_REJECTION).await;
            let router = router(&[&server]);
            let foreign = request(vec![], vec![encrypted(format, ITEM_ID)]);
            assert!(send(&router, surface, foreign).await.0, "{row}: premise");
            assert_eq!(bodies(&server).await.len(), 2, "{row}: premise");

            // Act
            let own = request(vec![], vec![encrypted_blob(format, ITEM_ID, OWN_BLOB)]);
            let (served, meta) = send(&router, surface, own).await;

            // Assert
            assert!(served, "{row}");
            let sent = bodies(&server).await;
            assert_eq!(sent.len(), 3, "{row}: one call");
            assert_eq!(encrypted_items(&sent[2]), 1, "{row}: carried");
            assert!(meta.replay_degradations.is_empty(), "{row}");
        }
    }
}

#[tokio::test]
async fn a_target_that_still_refuses_is_left_for_the_next_one() {
    for surface in SURFACES {
        // Arrange
        let refusing = account(Refuses::Everything, CROSS_ACCOUNT_REJECTION).await;
        let serving = account(Refuses::Nothing, CROSS_ACCOUNT_REJECTION).await;
        let router = router(&[&refusing, &serving]);

        // Act
        let req = request(vec![envelope(BEDROCK_MANTLE)], vec![]);
        let (served, meta) = send(&router, surface, req).await;

        // Assert: the next target is sent the reasoning again.
        let row = format!("{surface:?}");
        assert!(served, "{row}");
        assert_eq!(bodies(&refusing).await.len(), 2, "{row}: one repair");
        let next = bodies(&serving).await;
        assert_eq!(next.len(), 1, "{row}");
        assert_eq!(encrypted_items(&next[0]), 1, "{row}");
        assert_nothing_learned(&router, &meta, &row);
        let [record] = meta.replay_degradations.as_slice() else {
            panic!("{row}: one repair record");
        };
        assert!(!record.repair_succeeded && !record.learned, "{row}");
    }
}

#[tokio::test]
async fn a_refusal_the_strip_cannot_answer_is_not_retried() {
    let own = || request(vec![], vec![encrypted(BEDROCK_MANTLE, ITEM_ID)]);
    let own_part = || request(vec![envelope(BEDROCK_MANTLE)], vec![]);
    let rows = [
        (
            "cross-account, no reasoning",
            CROSS_ACCOUNT_REJECTION,
            request(vec![], vec![]),
        ),
        (
            "cross-account, reasoning the egress drops for this lane",
            CROSS_ACCOUNT_REJECTION,
            request(
                vec![envelope(CODEX_OAUTH)],
                vec![
                    encrypted(CODEX_OAUTH, ITEM_ID),
                    encrypted(ANTHROPIC_CLAUDE_V1, "claude"),
                ],
            ),
        ),
        ("prefix, the lane's own detail", PREFIX_REJECTION, own()),
        ("prefix, the lane's own part", PREFIX_REJECTION, own_part()),
    ];
    for surface in SURFACES {
        for (name, rejection, req) in &rows {
            // Arrange
            let row = format!("{surface:?}, {name}");
            let server = account(Refuses::Everything, rejection).await;
            let router = router(&[&server]);

            // Act
            let (served, meta) = send(&router, surface, req.clone()).await;

            // Assert
            assert!(!served, "{row}");
            assert_eq!(bodies(&server).await.len(), 1, "{row}: one call");
            assert!(meta.replay_degradations.is_empty(), "{row}");
            assert_nothing_learned(&router, &meta, &row);
        }
    }
}

#[tokio::test]
async fn a_prefix_refusal_beside_accepted_reasoning_removes_and_learns_only_the_other_scheme() {
    for surface in SURFACES {
        // Arrange
        let server = account(Refuses::OthersReasoning, PREFIX_REJECTION).await;
        let router = router(&[&server]);
        let details = vec![
            encrypted(OPENAI_RESPONSES_V1, "rs_other"),
            encrypted_blob(BEDROCK_MANTLE, ITEM_ID, OWN_BLOB),
        ];

        // Act
        let (served, meta) = send(&router, surface, request(vec![], details)).await;

        // Assert
        assert!(served, "{surface:?}");
        let sent = bodies(&server).await;
        let counts: Vec<usize> = sent.iter().map(encrypted_items).collect();
        assert_eq!(counts, [2, 1], "{surface:?}");
        assert_eq!(meta.learned_capabilities.len(), 1, "{surface:?}");
        assert_eq!(router.learned_capability_snapshot().len(), 1, "{surface:?}");
    }
}

/// Reasoning removed before sending cannot be what a refusal is about.
#[tokio::test]
async fn after_a_removal_before_sending_only_what_is_left_can_be_repaired() {
    let learned = || encrypted(OPENAI_RESPONSES_V1, "rs_other");
    let own = || encrypted_blob(BEDROCK_MANTLE, ITEM_ID, OWN_BLOB);
    // Name, refusal, the details, the encrypted items of each call.
    let rows: [(&str, &'static str, Vec<ReasoningDetail>, &[usize]); 4] = [
        (
            "prefix, nothing left",
            PREFIX_REJECTION,
            vec![learned()],
            &[0],
        ),
        (
            "cross-account, nothing left",
            CROSS_ACCOUNT_REJECTION,
            vec![learned()],
            &[0],
        ),
        (
            "prefix, the lane's own left",
            PREFIX_REJECTION,
            vec![learned(), own()],
            &[1],
        ),
        (
            "cross-account, the lane's own left",
            CROSS_ACCOUNT_REJECTION,
            vec![learned(), own()],
            &[1, 0],
        ),
    ];
    for surface in SURFACES {
        for (name, rejection, details, calls) in &rows {
            // Arrange: the other scheme is refused and learned.
            let row = format!("{surface:?}, {name}");
            let server = account(Refuses::OthersReasoning, PREFIX_REJECTION).await;
            let router = router(&[&server]);
            let lesson = request(vec![], vec![learned()]);
            assert!(send(&router, surface, lesson).await.0, "{row}: premise");
            assert_eq!(
                router.learned_capability_snapshot().len(),
                1,
                "{row}: premise"
            );
            server.reset().await;
            answer_with(&server, Refuses::Everything, rejection).await;

            // Act
            let (served, meta) = send(&router, surface, request(vec![], details.clone())).await;

            // Assert
            assert!(!served, "{row}");
            let sent: Vec<usize> = bodies(&server).await.iter().map(encrypted_items).collect();
            assert_eq!(sent, *calls, "{row}");
            assert_eq!(meta.replay_degradations.len(), calls.len() - 1, "{row}");
            for record in &meta.replay_degradations {
                assert_eq!(record.artifact_count, 1, "{row}");
                assert_eq!(record.source_schemes, [ReplayScheme::Mantle], "{row}");
            }
        }
    }
}

#[tokio::test]
async fn an_accepted_replay_goes_out_once_as_the_client_sent_it() {
    for surface in SURFACES {
        // Arrange
        let server = account(Refuses::Nothing, CROSS_ACCOUNT_REJECTION).await;
        let router = router(&[&server]);
        let req = request(vec![envelope(BEDROCK_MANTLE)], vec![]);

        // Act
        let (served, meta) = send(&router, surface, req).await;

        // Assert
        assert!(served, "{surface:?}");
        let sent = bodies(&server).await;
        assert_eq!(sent.len(), 1, "{surface:?}");
        let expected = json!({"type": "reasoning", "id": ITEM_ID, "summary": [],
                              "encrypted_content": BLOB});
        assert_eq!(sent[0]["input"][1], expected, "{surface:?}");
        assert!(meta.replay_degradations.is_empty(), "{surface:?}");
        assert_nothing_learned(&router, &meta, &format!("{surface:?}"));
    }
}

#[tokio::test]
async fn no_line_of_a_repaired_request_holds_a_piece_of_the_reasoning() {
    // Arrange
    let refusing = account(Refuses::Everything, CROSS_ACCOUNT_REJECTION).await;
    let repaired = account(Refuses::EncryptedReasoning, CROSS_ACCOUNT_REJECTION).await;
    let router = router(&[&refusing, &repaired]);
    let req = request(vec![envelope(BEDROCK_MANTLE)], vec![]);

    // Act
    let ((served, meta), lines) = capture_lines(Box::pin(send(&router, Surface::Whole, req))).await;

    // Assert
    assert!(served);
    let warned = lines
        .iter()
        .filter(|line| line.contains("reasoning_replay_degraded"))
        .count();
    assert_eq!(warned, 2, "premise: both repairs were logged");
    let redacted = format!("<redacted len={}>", BLOB.len());
    assert!(
        lines.iter().any(|line| line.contains(&redacted)),
        "premise: the capture holds the line that shows the item"
    );
    for line in &lines {
        for piece in [BLOB, ITEM_ID] {
            assert!(!line.contains(piece), "{line}");
        }
    }
    let records = format!("{:?}", meta.replay_degradations);
    assert!(!records.contains(BLOB) && !records.contains(ITEM_ID));
}
