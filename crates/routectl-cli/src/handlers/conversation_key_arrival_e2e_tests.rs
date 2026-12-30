//! The conversation key a request gets at arrival, through the real
//! `ingress_handle` on all three API formats: a client id passes through
//! untouched, a request with none is keyed by its opening (the same key on
//! every turn of one conversation, marked derived in the ledger), and the
//! requests kept keyless by design stay keyless. Upstreams are in-process
//! doubles or loopback mocks behind a TLS front; no test leaves the host.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent, Provider, Result,
    Role, TokenCount,
};
use routectl_router::{AliasValue, Config, ProviderEntry, ResolvedModel, RetryPolicy, Router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ingress_handle;
use crate::ingress::ConversationKeySalt;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::conversation_key::load_conversation_key_salt_in;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use routectl_usage::test_support::start_writer;

const ALIAS: &str = "a";
const NICK: &str = "m";
const SYSTEM: &str = "You are a terse assistant.";
const OPENING: &str = "Plan the migration of the billing tables.";
const OTHER_OPENING: &str = "Draft release notes for the parser.";
const REPLY: &str = "First, list the tables.";
const FOLLOW_UP: &str = "Which one goes first?";
const DERIVED_MARK: &str = "derived-v1";

// ------------------------------------------------------------------ formats

#[derive(Clone, Copy, Debug)]
enum Format {
    Messages,
    Chat,
    Responses,
}

const FORMATS: [Format; 3] = [Format::Messages, Format::Chat, Format::Responses];

impl Format {
    /// A non-streamed body over `opening`, with one prior exchange and a
    /// follow-up appended when `second_turn` is set.
    fn body(self, opening: &str, second_turn: bool) -> Value {
        let mut turns = vec![("user", opening)];
        if second_turn {
            turns.extend([("assistant", REPLY), ("user", FOLLOW_UP)]);
        }
        match self {
            Self::Messages => json!({
                "model": ALIAS, "max_tokens": 256, "system": SYSTEM,
                "messages": turns.iter()
                    .map(|(role, text)| json!({"role": role, "content": text}))
                    .collect::<Vec<_>>(),
            }),
            Self::Chat => {
                let mut messages = vec![json!({"role": "system", "content": SYSTEM})];
                messages.extend(
                    turns
                        .iter()
                        .map(|(role, text)| json!({"role": role, "content": text})),
                );
                json!({"model": ALIAS, "max_tokens": 256, "messages": messages})
            }
            Self::Responses => json!({
                "model": ALIAS, "max_output_tokens": 256, "instructions": SYSTEM,
                "input": turns.iter().map(|(role, text)| {
                    let part = if *role == "user" { "input_text" } else { "output_text" };
                    json!({"type": "message", "role": role,
                           "content": [{"type": part, "text": text}]})
                }).collect::<Vec<_>>(),
            }),
        }
    }

    /// Drive one request through the handler and drain its response.
    async fn send(
        self,
        state: &Arc<AppState>,
        headers: HeaderMap,
        body: &Value,
        request_id: &str,
    ) -> (StatusCode, String) {
        let bytes = Bytes::from(serde_json::to_vec(body).expect("body serializes"));
        let id = Some(RequestId(request_id.to_owned()));
        let state = Arc::clone(state);
        let resp = match self {
            Self::Messages => ingress_handle(state, headers, id, Ok(bytes), AnthropicIngress).await,
            Self::Chat => ingress_handle(state, headers, id, Ok(bytes), OpenAiIngress).await,
            Self::Responses => {
                ingress_handle(state, headers, id, Ok(bytes), ResponsesIngress).await
            }
        };
        let status = resp.status();
        let text = to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("response drains");
        (status, String::from_utf8_lossy(&text).into_owned())
    }
}

fn json_headers(extra: &[(&str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    for (name, value) in extra {
        headers.insert(
            HeaderName::from_bytes(name.as_bytes()).expect("header name"),
            HeaderValue::from_str(value).expect("header value"),
        );
    }
    headers
}

// ------------------------------------------------------------- the provider

/// What the provider saw of one request's conversation key.
type Seen = Arc<Mutex<Vec<(Option<String>, bool)>>>;

/// Serves every request and records its conversation key and derived mark.
struct RecordingProvider {
    seen: Seen,
}

impl RecordingProvider {
    fn record(&self, req: &ChatRequest) {
        let internal = &req.routectl_internal;
        self.seen.lock().push((
            internal.inbound_session_key.clone(),
            internal.inbound_session_key_derived,
        ));
    }
}

#[async_trait::async_trait]
impl Provider for RecordingProvider {
    fn id(&self) -> &'static str {
        "recording"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("recording", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.record(&req);
        Ok(ok_response(req.model))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::normalize_response("recording", "unused"))
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.record(&req);
        Ok(TokenCount {
            input_tokens: 7,
            extras: Default::default(),
        })
    }
}

fn ok_response(model: String) -> ChatResponse {
    ChatResponse {
        id: "ok".into(),
        model,
        created: 0,
        choices: vec![Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        usage: Some(routectl_core::Usage::default()),
        routectl_provider: None,
        extras: Default::default(),
        upstream_meta: None,
    }
}

/// One attempt per request, the default probe bound of 1, and `ALIAS`
/// served by `provider` under the config `entry`.
fn router_over(entry: ProviderEntry, provider: Arc<dyn Provider>) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([("p".to_owned(), entry)]),
        aliases: BTreeMap::from([(ALIAS.to_owned(), AliasValue::Single(NICK.to_owned()))]),
        retry,
        ..Config::default()
    };
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        NICK.to_owned(),
        Arc::new(ResolvedModel::new(NICK, "p", provider, "upstream")),
    )]));
    router
}

// ---------------------------------------------------------------- the rig

/// A daemon state over a router, a persisting ledger and an optional salt
/// minted into a temp folder (never the live config folder).
struct Rig {
    state: Arc<AppState>,
    usage: routectl_usage::UsageHandle,
    _writer: Mutex<routectl_usage::UsageWriter>,
    ledger: std::path::PathBuf,
    _dirs: [tempfile::TempDir; 2],
}

fn temp_salt() -> (Arc<ConversationKeySalt>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("salt dir");
    let salt = load_conversation_key_salt_in(dir.path()).expect("a salt is minted");
    (Arc::new(salt), dir)
}

impl Rig {
    fn new(router: Router, salted: bool) -> Self {
        router.publish_probe_incarnation();
        let ledger_dir = tempfile::tempdir().expect("ledger dir");
        let ledger = ledger_dir.path().join("usage.db");
        let (usage, writer) = start_writer(ledger.clone(), routectl_usage::CHANNEL_CAPACITY, 0);
        let (salt, salt_dir) = temp_salt();
        let state = AppState::for_test_with_salt(
            Arc::new(ArcSwap::from_pointee(router)),
            usage.clone(),
            salted.then_some(salt),
        );
        Self {
            state,
            usage,
            _writer: Mutex::new(writer),
            ledger,
            _dirs: [ledger_dir, salt_dir],
        }
    }

    /// A salted rig over a recording provider, and what that provider saw.
    fn recording(salted: bool) -> (Self, Seen) {
        let seen = Seen::default();
        let provider = Arc::new(RecordingProvider {
            seen: Arc::clone(&seen),
        });
        let entry = ProviderEntry::anthropic_api("literal:k");
        (Self::new(router_over(entry, provider), salted), seen)
    }

    async fn send(&self, format: Format, headers: HeaderMap, body: &Value, request_id: &str) {
        let (status, text) = format.send(&self.state, headers, body, request_id).await;
        assert_eq!(status, StatusCode::OK, "{format:?} {request_id}: {text}");
    }

    /// Every persisted row once `n` have landed, as
    /// `(request_id, session_id, extra)`.
    async fn rows(&self, n: u64) -> Vec<(String, Option<String>, Value)> {
        let deadline = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
        while self.usage.counters().persisted() < n {
            assert!(Instant::now() < deadline, "{n} usage rows never landed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let db = routectl_usage::open_readonly(&self.ledger).expect("open ledger");
        let mut stmt = db
            .conn()
            .prepare("SELECT request_id, session_id, extra FROM requests ORDER BY rowid")
            .expect("prepare");
        stmt.query_map([], |r| {
            let extra: Option<String> = r.get(2)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                extra.map_or(Value::Null, |t| serde_json::from_str(&t).expect("json")),
            ))
        })
        .expect("query")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("rows")
    }

    /// Every column of every row, rendered as text.
    fn all_columns(&self) -> Vec<String> {
        let db = routectl_usage::open_readonly(&self.ledger).expect("open ledger");
        let mut stmt = db
            .conn()
            .prepare("SELECT * FROM requests")
            .expect("prepare");
        let width = stmt.column_count();
        stmt.query_map([], |r| {
            (0..width)
                .map(|i| {
                    let value: rusqlite::types::Value = r.get(i)?;
                    Ok(format!("{value:?}"))
                })
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .expect("query")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("rows")
        .concat()
    }
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn mark(extra: &Value) -> Option<&str> {
    extra.get("conversation_key_source").and_then(Value::as_str)
}

// ------------------------------------------------------ derived at arrival

#[tokio::test]
async fn two_turns_of_one_conversation_share_a_derived_ledger_session() {
    for format in FORMATS {
        // Arrange
        let (rig, _) = Rig::recording(true);

        // Act
        rig.send(
            format,
            json_headers(&[]),
            &format.body(OPENING, false),
            "t1",
        )
        .await;
        rig.send(format, json_headers(&[]), &format.body(OPENING, true), "t2")
            .await;
        rig.send(
            format,
            json_headers(&[]),
            &format.body(OTHER_OPENING, false),
            "other",
        )
        .await;

        // Assert
        let rows = rig.rows(3).await;
        let session = |i: usize| rows[i].1.clone().expect("a derived session");
        assert!(is_lower_hex_64(&session(0)), "{format:?}: {rows:?}");
        assert_eq!(session(0), session(1), "{format:?}: one conversation");
        assert_ne!(session(0), session(2), "{format:?}: another opening");
        for (request_id, _, extra) in &rows {
            assert_eq!(mark(extra), Some(DERIVED_MARK), "{format:?} {request_id}");
        }
    }
}

/// Real client conversation-id shapes: each passes through exactly, unmarked.
#[tokio::test]
async fn a_client_conversation_id_is_used_as_sent_and_never_marked() {
    let with_metadata = {
        let mut body = Format::Messages.body(OPENING, false);
        body["metadata"] = json!({"session_id": "anthropic-meta-1"});
        body
    };
    let with_cache_key = |format: Format| {
        let mut body = format.body(OPENING, false);
        body["prompt_cache_key"] = json!("cache-key-1");
        body
    };
    let cases = [
        (
            "Claude Code header",
            Format::Messages,
            vec![("x-claude-code-session-id", "cc-session-1")],
            Format::Messages.body(OPENING, false),
            "cc-session-1",
        ),
        (
            "Anthropic metadata.session_id",
            Format::Messages,
            vec![],
            with_metadata,
            "anthropic-meta-1",
        ),
        (
            "x-session-id on chat",
            Format::Chat,
            vec![("x-session-id", "crush-session-1")],
            Format::Chat.body(OPENING, false),
            "crush-session-1",
        ),
        (
            "Codex session-id on Responses",
            Format::Responses,
            vec![("session-id", "codex-session-1")],
            Format::Responses.body(OPENING, false),
            "codex-session-1",
        ),
        (
            "prompt_cache_key on chat",
            Format::Chat,
            vec![],
            with_cache_key(Format::Chat),
            "cache-key-1",
        ),
        (
            "prompt_cache_key on Responses",
            Format::Responses,
            vec![],
            with_cache_key(Format::Responses),
            "cache-key-1",
        ),
    ];
    for (name, format, headers, body, expected) in cases {
        // Arrange
        let (rig, seen) = Rig::recording(true);

        // Act
        rig.send(format, json_headers(&headers), &body, "client")
            .await;

        // Assert
        let rows = rig.rows(1).await;
        assert_eq!(rows[0].1.as_deref(), Some(expected), "{name}");
        assert_eq!(mark(&rows[0].2), None, "{name}: {:?}", rows[0].2);
        assert_eq!(
            seen.lock().as_slice(),
            [(Some(expected.to_owned()), false)],
            "{name}"
        );
    }
}

// ---------------------------------------------------------------- keyless

/// The key and mark the provider saw for `body`, under a salted or
/// unsalted daemon.
async fn seen_for(format: Format, body: &Value, salted: bool) -> (Option<String>, bool) {
    let (rig, seen) = Rig::recording(salted);
    rig.send(format, json_headers(&[]), body, "one").await;
    let seen = seen.lock();
    assert_eq!(seen.len(), 1, "one request reached the provider");
    seen[0].clone()
}

#[tokio::test]
async fn an_availability_probe_stays_keyless() {
    // Arrange: the default probe bound is 1.
    let at_bound = {
        let mut body = Format::Messages.body(OPENING, false);
        body["max_tokens"] = json!(1);
        body
    };
    let above_bound = {
        let mut body = Format::Messages.body(OPENING, false);
        body["max_tokens"] = json!(2);
        body
    };

    // Act
    let probe = seen_for(Format::Messages, &at_bound, true).await;
    let control = seen_for(Format::Messages, &above_bound, true).await;

    // Assert
    assert_eq!(probe, (None, false));
    assert!(control.0.is_some() && control.1, "{control:?}");
}

#[tokio::test]
async fn a_body_with_no_user_message_stays_keyless() {
    // Arrange
    let system_only = json!({"model": ALIAS, "max_tokens": 256,
                             "messages": [{"role": "system", "content": SYSTEM}]});
    let with_user = Format::Chat.body(OPENING, false);

    // Act
    let keyless = seen_for(Format::Chat, &system_only, true).await;
    let control = seen_for(Format::Chat, &with_user, true).await;

    // Assert
    assert_eq!(keyless, (None, false));
    assert!(control.0.is_some() && control.1, "{control:?}");
}

#[tokio::test]
async fn no_key_is_derived_without_a_salt() {
    // Arrange
    let body = Format::Messages.body(OPENING, false);

    // Act
    let unsalted = seen_for(Format::Messages, &body, false).await;
    let control = seen_for(Format::Messages, &body, true).await;

    // Assert
    assert_eq!(unsalted, (None, false));
    assert!(control.0.is_some() && control.1, "{control:?}");
}

#[tokio::test]
async fn a_token_count_is_never_keyed() {
    // Arrange
    let (rig, seen) = Rig::recording(true);
    let body = Format::Messages.body(OPENING, false);
    let app = axum::Router::new()
        .route(
            "/v1/messages/count_tokens",
            axum::routing::post(crate::handlers::messages_count_tokens::count_tokens),
        )
        .with_state(Arc::clone(&rig.state));
    let count = Request::builder()
        .method("POST")
        .uri("/v1/messages/count_tokens")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request builds");

    // Act
    let resp = app.oneshot(count).await.expect("infallible");
    assert_eq!(resp.status(), StatusCode::OK);
    rig.send(Format::Messages, json_headers(&[]), &body, "inference")
        .await;

    // Assert
    let seen = seen.lock();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0], (None, false), "the count");
    assert!(
        seen[1].0.is_some() && seen[1].1,
        "the inference: {:?}",
        seen[1]
    );
}

// ----------------------------------------------------------------- egress

const OPENCODE: &str = "https://opencode.ai/zen/go/v1";
const OPENROUTER: &str = "https://openrouter.ai/api/v1";
const OPENAI_API: &str = "https://api.openai.com/v1";
const CODEX: &str = "https://chatgpt.com/backend-api/codex";

/// Where an egress row puts the conversation id.
#[derive(Clone, Copy, Debug)]
enum Place {
    Header(&'static str),
    Body(&'static str),
}

/// One upstream with a conversation-identity row, reached through a TLS
/// front for its exact host.
#[derive(Clone, Copy, Debug)]
struct Egress {
    name: &'static str,
    base_url: &'static str,
    place: Place,
}

const OPENCODE_ROW: Egress = Egress {
    name: "opencode",
    base_url: OPENCODE,
    place: Place::Header("x-opencode-session"),
};

const EGRESS_ROWS: [Egress; 4] = [
    OPENCODE_ROW,
    Egress {
        name: "openrouter",
        base_url: OPENROUTER,
        place: Place::Body("session_id"),
    },
    Egress {
        name: "api.openai.com chat",
        base_url: OPENAI_API,
        place: Place::Body("prompt_cache_key"),
    },
    Egress {
        name: "codex responses",
        base_url: CODEX,
        place: Place::Body("prompt_cache_key"),
    },
];

impl Egress {
    const fn is_responses(self) -> bool {
        matches!(
            self.base_url.as_bytes(),
            b"https://chatgpt.com/backend-api/codex"
        )
    }

    const fn format(self) -> Format {
        if self.is_responses() {
            Format::Responses
        } else {
            Format::Chat
        }
    }

    fn host(self) -> String {
        reqwest::Url::parse(self.base_url)
            .expect("base url")
            .host_str()
            .expect("host")
            .to_owned()
    }

    fn sent(self, received: &wiremock::Request) -> Option<String> {
        match self.place {
            Place::Header(name) => received
                .headers
                .get(name)
                .map(|v| v.to_str().expect("ascii").to_owned()),
            Place::Body(field) => serde_json::from_slice::<Value>(&received.body)
                .expect("json body")
                .get(field)
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }
}

fn chat_completion() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "model": "m", "created": 1,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
}

fn responses_completed() -> ResponseTemplate {
    let response = json!({
        "id": "resp_1", "object": "response", "status": "completed", "model": "m",
        "output": [{"type": "message", "id": "m1", "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(format!(
            "data: {}\n\n",
            json!({"type": "response.completed", "response": response})
        ))
}

/// A mock upstream, its TLS front, and a salted rig whose `ALIAS` is served
/// by a real egress provider for `row`'s exact `https` base URL.
struct EgressRig {
    rig: Rig,
    server: MockServer,
    _front: routectl_testkit::tls_front::TlsFront,
    _cookies: tempfile::TempDir,
}

impl EgressRig {
    async fn start(row: Egress) -> Self {
        let server = MockServer::start().await;
        let (path, answer) = if row.is_responses() {
            ("/responses$", responses_completed())
        } else {
            ("/chat/completions$", chat_completion())
        };
        Mock::given(method("POST"))
            .and(path_regex(path))
            .respond_with(answer)
            .mount(&server)
            .await;
        let front =
            routectl_testkit::tls_front::TlsFront::start(&row.host(), *server.address()).await;
        let cookies = tempfile::tempdir().expect("cookie scratch");
        let (entry, provider) = egress_provider(row, &front, &cookies.path().join("chatgpt.json"));
        Self {
            rig: Rig::new(router_over(entry, provider), true),
            server,
            _front: front,
            _cookies: cookies,
        }
    }

    async fn send(&self, row: Egress, body: &Value, request_id: &str) {
        self.rig
            .send(row.format(), json_headers(&[]), body, request_id)
            .await;
    }

    async fn sent(&self, row: Egress) -> Vec<Option<String>> {
        self.server
            .received_requests()
            .await
            .expect("recording on")
            .iter()
            .map(|r| row.sent(r))
            .collect()
    }
}

fn egress_provider(
    row: Egress,
    front: &routectl_testkit::tls_front::TlsFront,
    cookie_jar: &std::path::Path,
) -> (ProviderEntry, Arc<dyn Provider>) {
    use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    if row.is_responses() {
        let mut cfg = OpenAiResponsesConfig::new("p", "test-key");
        cfg.base_url = row.base_url.to_owned();
        cfg.auth_kind = AuthKind::ChatgptOauth;
        cfg.account_id = Some("acct".into());
        cfg.persist_cookie_jar = false;
        let provider =
            OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, cookie_jar.to_path_buf())
                .with_host_resolved_to_and_root_ca_for_tests(front.addr, &front.ca_pem);
        let entry = ProviderEntry::openai_responses("literal:k")
            .with_openai_responses_base_url(row.base_url);
        (entry, Arc::new(provider))
    } else {
        let provider =
            OpenAiCompatProvider::new(OpenAiCompatConfig::new("p", row.base_url, "test-key"))
                .with_host_resolved_to_and_root_ca_for_tests(front.addr, &front.ca_pem);
        let entry = ProviderEntry::openai_compat(row.base_url, "literal:k");
        (entry, Arc::new(provider))
    }
}

fn sha256_hex(input: &str) -> String {
    Sha256::digest(input.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn every_identity_row_receives_the_hashed_derived_key_on_both_turns() {
    for row in EGRESS_ROWS {
        // Arrange
        let egress = EgressRig::start(row).await;
        let format = row.format();

        // Act
        egress.send(row, &format.body(OPENING, false), "t1").await;
        egress.send(row, &format.body(OPENING, true), "t2").await;

        // Assert
        let rows = egress.rig.rows(2).await;
        let session = rows[0].1.clone().expect("a derived session");
        assert_eq!(rows[1].1.as_ref(), Some(&session), "{}", row.name);
        let expected = Some(sha256_hex(&session));
        assert_eq!(
            egress.sent(row).await,
            vec![expected.clone(), expected],
            "{}",
            row.name
        );
    }
}

#[tokio::test]
async fn a_keyless_probe_to_opencode_carries_a_fresh_id_per_call() {
    // Arrange
    let egress = EgressRig::start(OPENCODE_ROW).await;
    let mut probe = Format::Chat.body(OPENING, false);
    probe["max_tokens"] = json!(1);

    // Act
    egress.send(OPENCODE_ROW, &probe, "p1").await;
    egress.send(OPENCODE_ROW, &probe, "p2").await;

    // Assert
    let rows = egress.rig.rows(2).await;
    assert!(
        rows.iter().all(|r| r.1.is_none()),
        "probes stay keyless: {rows:?}"
    );
    let sent = egress.sent(OPENCODE_ROW).await;
    let ids: Vec<&str> = sent.iter().map(|v| v.as_deref().expect("an id")).collect();
    assert!(ids.iter().all(|id| is_lower_hex_64(id)), "{ids:?}");
    assert_ne!(ids[0], ids[1], "one id per call");
}

// --------------------------------------------------------------- raw text

const SENTINEL: &str = "SENTINEL-opening-text-5d2a91";

/// Target of the operator's opt-in TRACE body log, which records the whole
/// prompt by design; every other event must not.
const OPT_IN_BODY_TRACE: &str = "routectl_core::log_safe";

#[tokio::test]
async fn the_opening_text_reaches_no_header_added_field_log_event_or_ledger_column() {
    // Arrange: openrouter and Codex Responses add a body field, opencode a
    // header.
    let opening = format!("{OPENING} {SENTINEL}");
    for row in [EGRESS_ROWS[1], EGRESS_ROWS[3], OPENCODE_ROW] {
        let egress = EgressRig::start(row).await;
        let body = row.format().body(&opening, false);

        // Act
        let ((), events) = Box::pin(routectl_testkit::with_capture(
            egress.send(row, &body, "raw"),
        ))
        .await;

        // Assert
        let rows = egress.rig.rows(1).await;
        let received = egress.server.received_requests().await.expect("recording");
        let mut wire: Value = serde_json::from_slice(&received[0].body).expect("json");
        let prompt_field = if row.is_responses() {
            "input"
        } else {
            "messages"
        };
        let prompt = wire
            .as_object_mut()
            .and_then(|o| o.remove(prompt_field))
            .expect("the prompt reached the upstream");
        assert!(prompt.to_string().contains(SENTINEL), "control: {prompt}");
        assert!(
            row.sent(&received[0]).is_some(),
            "control: the id was added"
        );
        assert!(!wire.to_string().contains(SENTINEL), "{}: {wire}", row.name);
        for (name, value) in &received[0].headers {
            let value = value.to_str().unwrap_or_default();
            assert!(!value.contains(SENTINEL), "{}: header {name}", row.name);
        }
        let (body_traces, events): (Vec<_>, Vec<_>) =
            events.iter().partition(|e| e.target == OPT_IN_BODY_TRACE);
        assert!(
            body_traces
                .iter()
                .any(|e| format!("{e:?}").contains(SENTINEL)),
            "control: the capture sees the prompt where it is logged on purpose"
        );
        assert!(!events.is_empty(), "control: other events were captured");
        for event in &events {
            assert!(!format!("{event:?}").contains(SENTINEL), "{event:?}");
        }
        assert!(rows[0].1.is_some(), "control: the row has a session");
        let columns = egress.rig.all_columns();
        assert!(
            columns.iter().all(|c| !c.contains(SENTINEL)),
            "{}: {columns:?}",
            row.name
        );
    }
}

#[path = "conversation_key_reader_e2e_tests.rs"]
mod readers;
