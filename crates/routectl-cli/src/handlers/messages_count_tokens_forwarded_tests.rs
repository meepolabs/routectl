//! Forwarded-lane parity for `/v1/messages/count_tokens`: a count request
//! gets the same pure-proxy admission answer as `/v1/messages` for the same
//! headers, and on the forwarded lane it carries the caller's bearer and
//! `x-stainless-*` identity to the provider. An own-provider count is
//! untouched by either step.
//!
//! Both routes are the real handlers mounted on one axum router over a
//! router whose single target is a recording provider double, so the whole
//! handler -> router -> provider path runs.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use axum::routing::post;
use futures::stream::BoxStream;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, ForwardedBearer, Message, MessageContent,
    Provider, Result, Role, TokenCount, Usage,
};
use routectl_router::config::Auth;
use routectl_router::{AliasValue, ProviderEntry, ResolvedModel};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::ingress::MITM_PROXIED_HEADER;
use crate::server::AppState;

/// Obviously synthetic; never formatted into any assertion message.
const SYNTHETIC_TOKEN: &str = "synthetic-forwarded-test-token";
const SESSION_ID_HEADER: &str = "x-claude-code-session-id";
const BODY: &str = r#"{"model":"a","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}"#;
const STAINLESS: [(&str, &str); 2] = [
    ("x-stainless-lang", "js"),
    ("x-stainless-package-version", "0.0.0-test"),
];

/// What one provider call saw of the forwarded carriers.
struct Seen {
    bearer: Option<ForwardedBearer>,
    stainless: Vec<(String, String)>,
}

impl Seen {
    fn of(req: &ChatRequest) -> Self {
        Self {
            bearer: req.routectl_internal.forwarded_bearer.clone(),
            stainless: req.routectl_internal.stainless_headers.clone(),
        }
    }
}

/// Answers completions and counts, recording what each count call carried.
#[derive(Default)]
struct Recorder {
    counts: Mutex<Vec<Seen>>,
}

#[async_trait::async_trait]
impl Provider for Recorder {
    fn id(&self) -> &'static str {
        "forwarded-recorder"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("forwarded-recorder", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        Ok(ok_response(req.model))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::normalize_response("forwarded-recorder", "unused"))
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.counts
            .lock()
            .expect("counts lock")
            .push(Seen::of(&req));
        Ok(TokenCount {
            input_tokens: 7,
            extras: Default::default(),
        })
    }
}

fn ok_response(model: String) -> ChatResponse {
    ChatResponse {
        model,
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        usage: Some(Usage {
            prompt_tokens: 1,
            completion_tokens: 1,
            total_tokens: 2,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[derive(Clone, Copy)]
enum Credential {
    Forwarded,
    Own,
}

/// A state whose alias `a` names one anthropic-api target served by
/// `recorder`, configured with the given credential.
fn state_with(credential: Credential, recorder: &Arc<Recorder>) -> Arc<AppState> {
    let entry = match credential {
        Credential::Forwarded => ProviderEntry::anthropic_api("forwarded").with_auth(Auth::Bearer),
        Credential::Own => ProviderEntry::anthropic_api("literal:k"),
    };
    let config = routectl_router::Config {
        providers: BTreeMap::from([("p".to_owned(), entry)]),
        aliases: BTreeMap::from([("a".to_owned(), AliasValue::Single("m".to_owned()))]),
        ..routectl_router::Config::default()
    };
    let mut router = routectl_router::Router::new(Arc::new(config));
    let provider = Arc::clone(recorder) as Arc<dyn Provider>;
    router.install_resolved_models(BTreeMap::from([(
        "m".to_owned(),
        Arc::new(ResolvedModel::new("m", "p", provider, "upstream")),
    )]));
    AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)))
}

fn app(state: Arc<AppState>) -> axum::Router {
    axum::Router::new()
        .route("/v1/messages", post(crate::handlers::messages::messages))
        .route("/v1/messages/count_tokens", post(super::count_tokens))
        .with_state(state)
}

#[derive(Clone, Copy)]
enum Seam {
    Matching,
    Spoofed,
    Absent,
}

/// The inbound headers one case sends.
#[derive(Clone, Copy)]
struct Inbound {
    seam: Seam,
    bearer: bool,
    session: bool,
    stainless: bool,
}

fn post_to(uri: &str, state: &AppState, inbound: Inbound) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    match inbound.seam {
        Seam::Matching => {
            builder = builder.header(MITM_PROXIED_HEADER, state.mitm_seam_nonce.header_value());
        }
        Seam::Spoofed => builder = builder.header(MITM_PROXIED_HEADER, "1"),
        Seam::Absent => {}
    }
    if inbound.bearer {
        builder = builder.header("authorization", format!("Bearer {SYNTHETIC_TOKEN}"));
    }
    if inbound.session {
        builder = builder.header(SESSION_ID_HEADER, "sess-count-parity");
    }
    if inbound.stainless {
        for (name, value) in STAINLESS {
            builder = builder.header(name, value);
        }
    }
    builder.body(Body::from(BODY)).expect("request builds")
}

async fn send(app: axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.oneshot(req).await.expect("router is infallible");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    (status, serde_json::from_slice(&bytes).expect("json body"))
}

/// Every combination of the admission inputs, against a configured forwarded
/// provider: the count endpoint answers with the status `/v1/messages`
/// answers, and on a refusal with the identical error envelope.
#[tokio::test]
async fn count_tokens_admission_matches_messages_for_every_forwarded_header_combination() {
    let rows: [(&str, Seam, bool, bool); 12] = [
        ("seam_bearer_session", Seam::Matching, true, true),
        ("seam_bearer_no_session", Seam::Matching, true, false),
        ("seam_no_bearer_session", Seam::Matching, false, true),
        ("seam_no_bearer_no_session", Seam::Matching, false, false),
        ("spoofed_bearer_session", Seam::Spoofed, true, true),
        ("spoofed_bearer_no_session", Seam::Spoofed, true, false),
        ("spoofed_no_bearer_session", Seam::Spoofed, false, true),
        ("spoofed_no_bearer_no_session", Seam::Spoofed, false, false),
        ("no_seam_bearer_session", Seam::Absent, true, true),
        ("no_seam_bearer_no_session", Seam::Absent, true, false),
        ("no_seam_no_bearer_session", Seam::Absent, false, true),
        ("no_seam_no_bearer_no_session", Seam::Absent, false, false),
    ];

    let mut mismatched = Vec::new();
    for (name, seam, bearer, session) in rows {
        let recorder = Arc::new(Recorder::default());
        let state = state_with(Credential::Forwarded, &recorder);
        let inbound = Inbound {
            seam,
            bearer,
            session,
            stainless: false,
        };
        let messages = post_to("/v1/messages", &state, inbound);
        let count = post_to("/v1/messages/count_tokens", &state, inbound);

        let (messages_status, messages_body) = send(app(Arc::clone(&state)), messages).await;
        let (count_status, count_body) = send(app(state), count).await;

        let envelope_differs = !messages_status.is_success() && count_body != messages_body;
        if count_status != messages_status || envelope_differs {
            mismatched.push(format!(
                "{name}: count {count_status} vs messages {messages_status}"
            ));
        }
    }

    assert!(mismatched.is_empty(), "rows that diverge: {mismatched:#?}");
}

/// A count on the forwarded lane reaches the provider carrying the caller's
/// bearer and its `x-stainless-*` headers, as an inference request does.
#[tokio::test]
async fn a_forwarded_count_carries_the_callers_bearer_and_stainless_headers() {
    let recorder = Arc::new(Recorder::default());
    let state = state_with(Credential::Forwarded, &recorder);
    let req = post_to(
        "/v1/messages/count_tokens",
        &state,
        Inbound {
            seam: Seam::Matching,
            bearer: true,
            session: true,
            stainless: true,
        },
    );

    let (status, _) = send(app(state), req).await;

    assert_eq!(status, StatusCode::OK);
    let counts = recorder.counts.lock().expect("counts lock");
    let [seen] = counts.as_slice() else {
        panic!("exactly one count call, got {}", counts.len());
    };
    let carried = seen.bearer.as_ref().map(ForwardedBearer::expose);
    assert!(
        carried == Some(SYNTHETIC_TOKEN),
        "the count must carry the caller's bearer"
    );
    let expected: Vec<(String, String)> = STAINLESS
        .iter()
        .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
        .collect();
    assert_eq!(seen.stainless, expected);
}

/// An own-provider count with no seam header is admitted and dispatched with
/// neither carrier populated, even when the caller sends a bearer and
/// `x-stainless-*` headers.
#[tokio::test]
async fn an_own_provider_count_without_the_seam_header_captures_nothing() {
    let recorder = Arc::new(Recorder::default());
    let state = state_with(Credential::Own, &recorder);
    let req = post_to(
        "/v1/messages/count_tokens",
        &state,
        Inbound {
            seam: Seam::Absent,
            bearer: true,
            session: false,
            stainless: true,
        },
    );

    let (status, body) = send(app(state), req).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["input_tokens"], 7);
    let counts = recorder.counts.lock().expect("counts lock");
    let [seen] = counts.as_slice() else {
        panic!("exactly one count call, got {}", counts.len());
    };
    assert!(
        seen.bearer.is_none(),
        "own-provider count captures no bearer"
    );
    assert!(seen.stainless.is_empty());
}
