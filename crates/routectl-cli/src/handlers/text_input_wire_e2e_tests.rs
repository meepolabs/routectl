//! A Responses client's `input` sent as plain text: the one user message each
//! Responses surface is sent for it, and what the live wire check warns about
//! when the recorded body holds anything else. Every request runs through the
//! real `ingress_handle` and a real egress. Upstreams are loopback mocks; no
//! test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use futures::stream::BoxStream;
use routectl_core::wire_check::{Leg, WireTap};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Provider, StaticToken};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::wire_check_state::{CheckOutcome, WireCheckParams};
use routectl_router::{AliasValue, Config, ModelEntry, ResolvedModel, Router};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer};

use super::ingress_handle::ingress_handle;
use super::zero_detection_tests::{
    ALIAS, Case, Egress, Ingress, UPSTREAM, case, json_headers, responses_provider,
    responses_stream, serve_recording, undeclared,
};
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

const NICKNAME: &str = "text-input";
const PROVIDER: &str = "text-input-upstream";
const TEXT: &str = "keep every word of this";

const SURFACES: [(&str, Egress); 3] = [
    ("api key", Egress::Entry(responses_provider)),
    ("chatgpt login", Egress::ResponsesChatgptOauth),
    ("bedrock mantle", Egress::ResponsesMantle),
];

fn asking(name: &str, egress: Egress, body: Value) -> Case {
    let mut asked = case(
        name,
        Ingress::Responses,
        body,
        responses_stream(),
        responses_provider,
    );
    asked.egress = egress;
    asked
}

fn user_message(text: &str) -> Value {
    json!([{"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": text}]}])
}

/// `(leg, path, path_class)` of each warning about an unexplained difference.
fn warned(events: &[CapturedEvent]) -> Vec<(String, String, String)> {
    let field = |event: &CapturedEvent, name| event.field(name).unwrap_or_default().to_string();
    events
        .iter()
        .filter(|e| e.message == "wire check found an unexplained difference")
        .map(|e| (field(e, "leg"), field(e, "path"), field(e, "path_class")))
        .collect()
}

fn changed_input() -> Vec<(String, String, String)> {
    vec![("request".into(), "/input".into(), "changed".into())]
}

/// Every body compares clean on both legs, and the upstream is sent the whole
/// text as one user message.
#[tokio::test]
async fn a_text_input_is_sent_as_one_user_message_with_nothing_to_report() {
    let long = "long text ".repeat(60_000);
    let rows = [
        ("plain", json!({"input": TEXT})),
        ("streamed", json!({"input": TEXT, "stream": true})),
        (
            "non-ASCII",
            json!({"input": "caf\u{e9} \u{65e5}\u{672c} \u{1f600}"}),
        ),
        (
            "line breaks",
            json!({"input": "one\r\ntwo\n\n\tthree \"four\" \\ five\n"}),
        ),
        ("very long", json!({"input": long})),
        ("blank", json!({"input": " \n "})),
        (
            "with instructions",
            json!({"input": TEXT, "instructions": "be brief"}),
        ),
    ];
    for (surface, egress) in SURFACES {
        for (name, mut body) in rows.clone() {
            let name = format!("{surface}: {name}");
            body["model"] = json!(ALIAS);
            let expected = user_message(body["input"].as_str().expect("a text"));

            let (_, _, sent) = serve_recording(&asking(&name, egress, body.clone())).await;
            let unexplained = Box::pin(undeclared(asking(&name, egress, body))).await;

            assert_eq!(sent.len(), 1, "{name}");
            let sent: Value = serde_json::from_slice(&sent[0]).expect("upstream body");
            assert!(sent["input"] == expected, "{name}: another input was sent");
            assert!(unexplained.is_empty(), "{name}: {unexplained:?}");
        }
    }
}

#[tokio::test]
async fn the_bytes_sent_for_a_text_input_are_fixed() {
    let body = json!({"model": ALIAS, "input": "caf\u{e9}\nhours?", "instructions": "be brief"});
    let mut bytes = Vec::new();

    for (surface, egress) in SURFACES {
        let (_, _, sent) = serve_recording(&asking(surface, egress, body.clone())).await;
        bytes.extend(sent.iter().map(|b| String::from_utf8_lossy(b).into_owned()));
    }

    let expected = [UPSTREAM, UPSTREAM, "openai.gpt-oss-120b"].map(|model| {
        [
            r#"{"include":["reasoning.encrypted_content"],"input":[{"content":[{"text":"caf"#,
            "\u{e9}",
            r#"\nhours?","type":"input_text"}],"role":"user","type":"message"}],"#,
            r#""instructions":"be brief","model":""#,
            model,
            r#"","parallel_tool_calls":true,"store":false,"stream":true}"#,
        ]
        .concat()
    });
    assert_eq!(bytes, expected);
}

/// A message without content is left out, so an empty text leaves nothing of
/// the client's input: that stays reported.
#[tokio::test]
async fn an_empty_text_input_goes_out_as_an_empty_list_and_is_reported() {
    for (surface, egress) in SURFACES {
        let probe = asking(surface, egress, json!({"model": ALIAS, "input": ""}));

        let ((_, _, sent), events) = Box::pin(with_capture(serve_recording(&probe))).await;

        assert_eq!(sent.len(), 1, "{surface}");
        let sent: Value = serde_json::from_slice(&sent[0]).expect("upstream body");
        assert_eq!(sent["input"], json!([]), "{surface}");
        assert_eq!(warned(&events), changed_input(), "{surface}");
    }
}

/// A Responses egress whose record of the body it sent is altered before the
/// router compares it: an egress that built that body.
struct Altering {
    inner: OpenAiResponsesProvider,
    alter: fn(&mut Value),
}

impl Altering {
    fn alter_record(&self, tap: Option<&WireTap>) {
        let tap = tap.expect("a checked attempt has a tap");
        let contents = tap.take_request();
        for edit in contents.edits(Leg::Request) {
            tap.declare(edit.clone());
        }
        let recorded = contents.request().expect("the egress recorded its body");
        let mut body: Value = serde_json::from_slice(recorded).expect("recorded body");
        (self.alter)(&mut body);
        tap.deposit(Bytes::from(body.to_string()));
    }
}

#[async_trait::async_trait]
impl Provider for Altering {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn normalize_request(&self, req: &ChatRequest) -> routectl_core::Result<Value> {
        self.inner.normalize_request(req)
    }
    fn normalize_response(&self, raw: Value) -> routectl_core::Result<ChatResponse> {
        self.inner.normalize_response(raw)
    }
    async fn complete(&self, req: ChatRequest) -> routectl_core::Result<ChatResponse> {
        let tap = req.routectl_internal.wire_tap.clone();
        let out = self.inner.complete(req).await;
        self.alter_record(tap.as_ref());
        out
    }
    async fn stream(
        &self,
        req: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        let tap = req.routectl_internal.wire_tap.clone();
        let out = self.inner.stream(req).await;
        self.alter_record(tap.as_ref());
        out
    }
}

fn altering_router(base: &str, alter: fn(&mut Value)) -> Router {
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), responses_provider(base))]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        ..Default::default()
    };
    let mut egress =
        OpenAiResponsesConfig::new_with_auth(PROVIDER, Arc::new(StaticToken::new("synthetic")));
    egress.base_url = base.to_string();
    egress.auth_kind = AuthKind::ApiKey;
    egress.persist_cookie_jar = false;
    let provider = Altering {
        inner: OpenAiResponsesProvider::new(egress),
        alter,
    };
    let mut router = Router::new(Arc::new(config))
        .with_wire_check_params(WireCheckParams::sampling_for_tests(u32::MAX, 1));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(provider),
            UPSTREAM,
        )),
    )]));
    router
}

/// What the check warned about one request for `input` whose recorded body was
/// put through `alter`.
async fn warned_after(
    input: &Value,
    streamed: bool,
    alter: fn(&mut Value),
) -> Vec<(String, String, String)> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(responses_stream())
        .mount(&server)
        .await;
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(altering_router(
        &server.uri(),
        alter,
    )));
    let state = AppState::for_test(Arc::clone(&swap));
    let body = json!({"model": ALIAS, "input": input, "stream": streamed}).to_string();

    let (status, events) = Box::pin(with_capture(async {
        let resp = ingress_handle(
            state,
            json_headers(),
            None,
            Ok(Bytes::from(body)),
            ResponsesIngress,
        )
        .await;
        let status = resp.status();
        to_bytes(resp.into_body(), usize::MAX).await.expect("reply");
        status
    }))
    .await;

    assert!(status.is_success(), "{status}");
    let snapshot = swap.load().wire_check_snapshot();
    let is_compared = |o| matches!(o, CheckOutcome::Clean | CheckOutcome::Loss);
    assert!(
        snapshot.checks.iter().any(|c| is_compared(c.outcome)),
        "nothing was compared: {:?}",
        snapshot.checks
    );
    warned(&events)
}

/// The unaltered row is the control: the same harness reports nothing then.
#[tokio::test]
async fn a_text_input_whose_message_was_changed_is_reported() {
    type Row = (&'static str, fn(&mut Value), bool);
    let rows: [Row; 17] = [
        ("unaltered", |_| {}, false),
        (
            "text cut",
            |b| b["input"][0]["content"][0]["text"] = json!("keep every"),
            true,
        ),
        (
            "text changed",
            |b| b["input"][0]["content"][0]["text"] = json!("something else"),
            true,
        ),
        (
            "text emptied",
            |b| b["input"][0]["content"][0]["text"] = json!(""),
            true,
        ),
        (
            "text missing",
            |b| {
                b["input"][0]["content"][0] = json!({"type": "input_text"});
            },
            true,
        ),
        (
            "another role",
            |b| b["input"][0]["role"] = json!("developer"),
            true,
        ),
        (
            "another item type",
            |b| b["input"][0]["type"] = json!("reasoning"),
            true,
        ),
        (
            "another part type",
            |b| b["input"][0]["content"][0]["type"] = json!("output_text"),
            true,
        ),
        (
            "a second part",
            |b| {
                let part = json!({"type": "input_text", "text": "more"});
                b["input"][0]["content"]
                    .as_array_mut()
                    .expect("parts")
                    .push(part);
            },
            true,
        ),
        ("no part", |b| b["input"][0]["content"] = json!([]), true),
        (
            "a second item",
            |b| {
                let item = user_message("more")[0].clone();
                b["input"].as_array_mut().expect("items").push(item);
            },
            true,
        ),
        (
            "the message twice",
            |b| {
                let item = b["input"][0].clone();
                b["input"].as_array_mut().expect("items").push(item);
            },
            true,
        ),
        (
            "an extra message member",
            |b| b["input"][0]["id"] = json!("msg_1"),
            true,
        ),
        (
            "an extra part member",
            |b| b["input"][0]["content"][0]["annotations"] = json!([]),
            true,
        ),
        ("an empty list", |b| b["input"] = json!([]), true),
        (
            "an unrelated list",
            |b| b["input"] = json!([{"type": "item_reference", "id": "x"}]),
            true,
        ),
        (
            "another text",
            |b| b["input"] = json!("something else"),
            true,
        ),
    ];
    for streamed in [false, true] {
        for (name, alter, is_reported) in rows {
            let expected = if is_reported {
                changed_input()
            } else {
                Vec::new()
            };

            let warnings = warned_after(&json!(TEXT), streamed, alter).await;

            assert_eq!(warnings, expected, "{name}, streamed: {streamed}");
        }
    }
}

/// A list is compared member by member, never by the rule for a text.
#[tokio::test]
async fn a_list_input_is_compared_member_by_member() {
    type Row = (&'static str, fn(&mut Value), Option<&'static str>);
    let rows: [Row; 3] = [
        ("unaltered", |_| {}, None),
        (
            "text changed",
            |b| b["input"][0]["content"][0]["text"] = json!("something else"),
            Some("/input/0/content/0/text"),
        ),
        (
            "role changed",
            |b| b["input"][0]["role"] = json!("developer"),
            Some("/input/0/role"),
        ),
    ];
    for (name, alter, path) in rows {
        let expected: Vec<_> = path
            .map(|path| ("request".into(), path.into(), "changed".into()))
            .into_iter()
            .collect();

        let warnings = warned_after(&user_message(TEXT), false, alter).await;

        assert_eq!(warnings, expected, "{name}");
    }
}
