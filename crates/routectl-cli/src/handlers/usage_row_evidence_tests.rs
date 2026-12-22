//! What each request path leaves in the ledger about the credential that
//! served it: the seat, the client-credential marker, the operation, the
//! attempt count and whether any usage was recorded.
//!
//! Requests run through the real handlers over provider doubles and are read
//! back from a file the production writer closed, beside the credential source
//! the grouped usage query decides for each row.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::routing::post;
use futures::stream::{BoxStream, StreamExt};
use routectl_auth::SecretRef;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, Error, Provider, Result,
    TokenCount, Usage, UsageDelta,
};
use routectl_router::config::{Auth, PoolEntry};
use routectl_router::{AliasValue, Config, ProviderEntry, ResolvedModel, RetryPolicy, Router};
use routectl_usage::CredentialSource::{ClientProvided, ConfiguredCredential, ManagedLogin};
use routectl_usage::{
    CHANNEL_CAPACITY, CredentialSource, GroupDim, QuerySpec, RowCost, UsageHandle, UsageWriter,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::opening_rig;
use crate::ingress::MITM_PROXIED_HEADER;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const SEAT: &str = "anthropic#a";
const MESSAGES: &str = "/v1/messages";
const COUNT: &str = "/v1/messages/count_tokens";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Credential {
    Login,
    Key,
    Client,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Behavior {
    Serve,
    Fail(u16),
    /// Signal arrival, then never answer.
    Hang,
}

struct Double {
    behavior: Behavior,
    input_tokens: u32,
    arrived: Arc<tokio::sync::Notify>,
}

impl Double {
    async fn act(&self) -> Result<()> {
        match self.behavior {
            Behavior::Serve => Ok(()),
            Behavior::Fail(status) => Err(Error::upstream("double", status, "{}")),
            Behavior::Hang => {
                self.arrived.notify_one();
                std::future::pending().await
            }
        }
    }
}

#[async_trait::async_trait]
impl Provider for Double {
    fn id(&self) -> &'static str {
        "double"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("double", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.act().await?;
        Ok(ChatResponse {
            usage: Some(Usage {
                prompt_tokens: self.input_tokens,
                completion_tokens: 2,
                total_tokens: self.input_tokens + 2,
                ..Usage::default()
            }),
            ..ChatResponse::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.act().await?;
        let chunk = ChatChunk {
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta {
                    content: Some("ok".into()),
                    ..ChunkDelta::default()
                },
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
            }],
            usage: Some(UsageDelta {
                prompt_tokens: Some(self.input_tokens),
                completion_tokens: Some(2),
                ..UsageDelta::default()
            }),
            ..ChatChunk::default()
        };
        Ok(futures::stream::iter([Ok(chunk)]).boxed())
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        self.act().await?;
        Ok(TokenCount::default())
    }
}

/// A router whose alias `a` walks the legs of `case` in order; leg `i` is
/// provider `p<i>`.
fn router(case: &Case, arrived: &Arc<tokio::sync::Notify>) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let mut config = Config {
        retry,
        ..Config::default()
    };
    let mut models = BTreeMap::new();
    let mut chain = Vec::new();
    for (index, (credential, behavior)) in case.legs.iter().enumerate() {
        let (provider, nickname) = (format!("p{index}"), format!("m{index}"));
        let entry = match credential {
            Credential::Login => {
                ProviderEntry::anthropic_api(format!("oauth://{SEAT}")).with_auth(Auth::Bearer)
            }
            Credential::Key => ProviderEntry::anthropic_api("env://UNREAD_TEST_KEY"),
            Credential::Client => ProviderEntry::anthropic_api("forwarded").with_auth(Auth::Bearer),
        };
        let secret_ref = entry
            .api_key_ref()
            .map(|uri| SecretRef::parse(uri).expect("reference parses"));
        config.providers.insert(provider.clone(), entry);
        let double = Arc::new(Double {
            behavior: *behavior,
            input_tokens: case.input_tokens,
            arrived: Arc::clone(arrived),
        });
        let mut model = ResolvedModel::new(&nickname, &provider, double, format!("up{index}"));
        if let Some(secret_ref) = secret_ref {
            model = model.with_auth_secret_ref(secret_ref);
        }
        models.insert(nickname.clone(), Arc::new(model));
        chain.push(nickname);
    }
    config
        .aliases
        .insert("a".to_string(), AliasValue::Chain(chain));
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

/// One row's credential evidence.
#[derive(Debug, PartialEq, Eq, Clone)]
struct Evidence {
    operation: Option<String>,
    provider: Option<String>,
    seat: Option<String>,
    forwarded: bool,
    attempts: i64,
    has_usage: bool,
    upstream_is_requested: bool,
}

fn read_rows(path: &Path) -> Vec<Evidence> {
    let db = routectl_usage::open_readonly(path).expect("open ledger");
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT operation, provider, seat, \
             json_extract(extra, '$.credential_source') IS 'forwarded', attempt_count, \
             input_tokens IS NOT NULL OR output_tokens IS NOT NULL, \
             upstream IS requested_model FROM requests ORDER BY rowid",
        )
        .expect("prepare");
    stmt.query_map([], |row| {
        Ok(Evidence {
            operation: row.get(0)?,
            provider: row.get(1)?,
            seat: row.get(2)?,
            forwarded: row.get(3)?,
            attempts: row.get(4)?,
            has_usage: row.get(5)?,
            upstream_is_requested: row.get(6)?,
        })
    })
    .expect("query")
    .collect::<std::result::Result<_, _>>()
    .expect("rows")
}

/// The credential source the grouped query decides for each row it reads. It
/// never reads a token count.
fn read_sources(path: &Path) -> Vec<Option<CredentialSource>> {
    let mut db = routectl_usage::open_readonly(path).expect("open ledger");
    let spec = QuerySpec {
        from_ms: 0,
        to_ms: i64::MAX,
        group_by: GroupDim::Provider,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        bucket: None,
    };
    let sources = RefCell::new(Vec::new());
    routectl_usage::query(
        &mut db,
        &spec,
        |row| {
            sources.borrow_mut().push(row.key.source);
            RowCost::Unpriced(Vec::new())
        },
        Instant::now() + Duration::from_mins(1),
    )
    .expect("query");
    sources.into_inner()
}

/// How the client ends the exchange.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Client {
    Reads,
    /// Leaves once the provider has the request.
    Leaves,
}

struct Case {
    name: &'static str,
    path: &'static str,
    stream: bool,
    legs: &'static [(Credential, Behavior)],
    bearer: bool,
    client: Client,
    input_tokens: u32,
}

fn request(case: &Case, state: &AppState) -> Request<Body> {
    let body = json!({
        "model": "a",
        "max_tokens": 64,
        "stream": case.stream,
        "messages": [{"role": "user", "content": "hi"}],
    });
    let mut builder = Request::builder()
        .method("POST")
        .uri(case.path)
        // The ledger keeps one row per request id.
        .extension(RequestId(case.name.to_string()))
        .header("content-type", "application/json");
    if case.bearer {
        builder = builder
            .header(MITM_PROXIED_HEADER, state.mitm_seam_nonce.header_value())
            .header("authorization", "Bearer synthetic-client-token")
            .header("x-claude-code-session-id", "evidence-session");
    }
    builder.body(Body::from(body.to_string())).expect("request")
}

/// A ledger file the writer has closed.
pub struct Ledger {
    _dir: tempfile::TempDir,
    pub path: PathBuf,
}

async fn start_ledger() -> (Ledger, UsageHandle, UsageWriter) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.db");
    let schema = path.clone();
    tokio::task::spawn_blocking(move || routectl_usage::open(&schema).map(drop))
        .await
        .expect("schema task")
        .expect("create the schema before the writer starts");
    let (handle, writer) = UsageWriter::start(path.clone(), CHANNEL_CAPACITY, 0);
    (Ledger { _dir: dir, path }, handle, writer)
}

/// Send `case` through the real handlers of a daemon recording to `usage`.
async fn send(case: &Case, usage: UsageHandle) {
    let arrived = Arc::new(tokio::sync::Notify::new());
    let state = AppState::for_test_with_usage(
        Arc::new(ArcSwap::from_pointee(router(case, &arrived))),
        usage,
    );
    let app = axum::Router::new()
        .route(MESSAGES, post(crate::handlers::messages::messages))
        .route(
            COUNT,
            post(crate::handlers::messages_count_tokens::count_tokens),
        )
        .with_state(Arc::clone(&state));
    let exchange = app.oneshot(request(case, &state));
    match case.client {
        Client::Reads => {
            let response = exchange.await.expect("infallible");
            to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
        }
        Client::Leaves => {
            tokio::select! {
                biased;
                () = arrived.notified() => {}
                _ = exchange => panic!("{}: a hanging provider answered", case.name),
            }
        }
    }
}

/// The one row `case` leaves, and the sources the query reads from it.
async fn row_of(case: &Case) -> (Evidence, Vec<Option<CredentialSource>>) {
    let (ledger, usage, writer) = start_ledger().await;
    send(case, usage).await;
    drain_usage_writer_strict(writer).await;
    let mut rows = read_rows(&ledger.path);
    assert_eq!(rows.len(), 1, "{}: {rows:?}", case.name);
    (rows.remove(0), read_sources(&ledger.path))
}

/// Requests recorded while the entry `p0` named a login, then a key, then the
/// client's own credential, beside one the key entry `p1` answered. Each
/// request that recorded usage has its own power of two as its input tokens:
/// login 1, key 2, client 4, a key request as an older version recorded it 8,
/// and `p1` 16. A client-credential and a key request abandoned in flight
/// recorded none.
pub async fn ledger_of_a_switched_provider() -> Ledger {
    const AGED: u32 = 8;
    let (ledger, usage, writer) = start_ledger().await;
    let second_key: &[_] = &[
        (Credential::Key, Behavior::Fail(503)),
        (Credential::Key, Behavior::Serve),
    ];
    for (name, legs, input_tokens) in [
        ("login", LOGIN, 1),
        ("key", KEY, 2),
        ("client", CLIENT, 4),
        ("aged key", KEY, AGED),
        ("second key", second_key, 16),
    ] {
        let mut case = case(name, legs, Client::Reads);
        case.input_tokens = input_tokens;
        send(&case, usage.clone()).await;
    }
    for (name, legs) in [
        (
            "abandoned client",
            &[(Credential::Client, Behavior::Hang)] as &[_],
        ),
        ("abandoned key", &[(Credential::Key, Behavior::Hang)]),
    ] {
        send(&case(name, legs, Client::Leaves), usage.clone()).await;
    }
    drop(usage);
    drain_usage_writer_strict(writer).await;
    // The writer always records an operation, so the aged row takes the NULL
    // an older version left.
    let db = routectl_usage::open(&ledger.path).expect("open ledger");
    let aged = db
        .conn()
        .execute(
            "UPDATE requests SET operation = NULL WHERE input_tokens = ?1",
            [AGED],
        )
        .expect("age one row");
    assert_eq!(aged, 1);
    ledger
}

const fn case(name: &'static str, legs: &'static [(Credential, Behavior)], client: Client) -> Case {
    Case {
        name,
        path: MESSAGES,
        stream: false,
        legs,
        bearer: true,
        client,
        input_tokens: 5,
    }
}

fn evidence(
    operation: &str,
    provider: &str,
    seat: Option<&str>,
    forwarded: bool,
    attempts: i64,
    has_usage: bool,
) -> Evidence {
    Evidence {
        operation: Some(operation.to_string()),
        provider: Some(provider.to_string()),
        seat: seat.map(str::to_string),
        forwarded,
        attempts,
        has_usage,
        upstream_is_requested: forwarded,
    }
}

const LOGIN: &[(Credential, Behavior)] = &[(Credential::Login, Behavior::Serve)];
const KEY: &[(Credential, Behavior)] = &[(Credential::Key, Behavior::Serve)];
const CLIENT: &[(Credential, Behavior)] = &[(Credential::Client, Behavior::Serve)];

#[tokio::test]
async fn a_served_request_names_the_credential_that_served_it_on_every_surface() {
    // (legs, seat, forwarded, source of an inference row)
    let credentials = [
        (LOGIN, Some(SEAT), false, ManagedLogin),
        (KEY, None, false, ConfiguredCredential),
        (CLIENT, None, true, ClientProvided),
    ];
    let surfaces = [
        ("complete", MESSAGES, false, "inference"),
        ("stream", MESSAGES, true, "inference"),
        ("count", COUNT, false, "count_tokens"),
    ];

    for (legs, seat, forwarded, source) in credentials {
        for (surface, path, stream, operation) in surfaces {
            let mut case = case(surface, legs, Client::Reads);
            case.path = path;
            case.stream = stream;

            let (row, sources) = row_of(&case).await;

            let is_inference = operation == "inference";
            let name = format!("{surface} by {:?}", legs[0].0);
            let expected = evidence(operation, "p0", seat, forwarded, 1, is_inference);
            assert_eq!(row, expected, "{name}");
            let expected = if is_inference {
                vec![Some(source)]
            } else {
                Vec::new()
            };
            assert_eq!(sources, expected, "{name}");
        }
    }
}

#[tokio::test]
async fn an_abandoned_dispatch_loses_the_client_marker_and_has_no_source() {
    // Arrange: the client leaves while its own credential, a key or a login
    // is in flight.
    let client = case(
        "client credential",
        &[(Credential::Client, Behavior::Hang)],
        Client::Leaves,
    );
    let key = case("key", &[(Credential::Key, Behavior::Hang)], Client::Leaves);
    let login = case(
        "login",
        &[(Credential::Login, Behavior::Hang)],
        Client::Leaves,
    );

    // Act
    let (client, key, login) = (
        row_of(&client).await,
        row_of(&key).await,
        row_of(&login).await,
    );

    // Assert: no marker, no attempt and no usage, although the provider had
    // the request.
    let (client, client_sources) = client;
    let (key, key_sources) = key;
    let (login, login_sources) = login;
    assert!(!client.forwarded);
    assert_eq!((client.attempts, client.has_usage), (0, false));
    assert_eq!(client_sources, [None]);
    assert_eq!(key_sources, [None]);
    assert_eq!(login_sources, [None]);
    let ignoring_upstream = |row: &Evidence| Evidence {
        upstream_is_requested: false,
        ..row.clone()
    };
    assert_eq!(ignoring_upstream(&client), ignoring_upstream(&key));
    // Control: a seat survives the same exit.
    assert_eq!(login.seat.as_deref(), Some(SEAT));
}

#[tokio::test]
async fn a_stream_abandoned_after_its_head_was_sent_has_no_source_either() {
    let (ledger, usage, writer) = start_ledger().await;
    let arrived = Arc::new(tokio::sync::Notify::new());
    let mut case = case(
        "stream",
        &[(Credential::Client, Behavior::Hang)],
        Client::Leaves,
    );
    case.stream = true;
    let router = router(&case, &arrived);
    let state = AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), usage);
    let app = axum::Router::new()
        .route(MESSAGES, post(crate::handlers::messages::messages))
        .with_state(Arc::clone(&state));

    // Act: the handler commits the head once its grace expires, then the
    // client drops the body.
    let response = app
        .oneshot(request(&case, &state))
        .await
        .expect("infallible");
    assert!(response.status().is_success());
    drop(response);
    drop(state);
    drain_usage_writer_strict(writer).await;

    let rows = read_rows(&ledger.path);
    assert_eq!(
        rows,
        [Evidence {
            upstream_is_requested: true,
            ..evidence("inference", "p0", None, false, 0, false)
        }]
    );
    assert_eq!(read_sources(&ledger.path), [None]);
}

#[tokio::test]
async fn a_failed_walk_describes_its_last_target_and_never_carries_usage() {
    const FAIL: Behavior = Behavior::Fail(503);
    // (name, legs, client sends a credential, expected row, source)
    type Row = (
        &'static str,
        &'static [(Credential, Behavior)],
        bool,
        Evidence,
        Option<CredentialSource>,
    );
    let rows: [Row; 5] = [
        (
            "the client's credential is rejected",
            &[(Credential::Client, Behavior::Fail(401))],
            true,
            evidence("inference", "p0", None, true, 1, false),
            Some(ClientProvided),
        ),
        (
            "refused before any dispatch",
            &[(Credential::Client, Behavior::Serve)],
            false,
            evidence("inference", "p0", None, true, 0, false),
            None,
        ),
        (
            "a login fails, then a client target has no credential to use",
            &[
                (Credential::Login, FAIL),
                (Credential::Client, Behavior::Serve),
            ],
            false,
            evidence("inference", "p1", None, true, 1, false),
            Some(ClientProvided),
        ),
        (
            "a login fails, then a key fails",
            &[(Credential::Login, FAIL), (Credential::Key, FAIL)],
            true,
            evidence("inference", "p1", None, false, 2, false),
            Some(ConfiguredCredential),
        ),
        (
            "a key fails, then a login fails",
            &[(Credential::Key, FAIL), (Credential::Login, FAIL)],
            true,
            evidence("inference", "p1", Some(SEAT), false, 2, false),
            Some(ManagedLogin),
        ),
    ];

    for (name, legs, bearer, expected, source) in rows {
        let mut case = case(name, legs, Client::Reads);
        case.bearer = bearer;

        let (row, sources) = row_of(&case).await;

        assert_eq!(row, expected, "{name}");
        assert_eq!(sources, [source], "{name}");
    }
}

#[tokio::test]
async fn usage_after_a_fallback_belongs_to_the_credential_that_answered() {
    const FAIL: Behavior = Behavior::Fail(503);
    // (name, legs, seat, forwarded, source)
    type Row = (
        &'static str,
        &'static [(Credential, Behavior)],
        Option<&'static str>,
        bool,
        CredentialSource,
    );
    let rows: [Row; 3] = [
        (
            "client then key",
            &[
                (Credential::Client, FAIL),
                (Credential::Key, Behavior::Serve),
            ],
            None,
            false,
            ConfiguredCredential,
        ),
        (
            "key then client",
            &[
                (Credential::Key, FAIL),
                (Credential::Client, Behavior::Serve),
            ],
            None,
            true,
            ClientProvided,
        ),
        (
            "key then login",
            &[
                (Credential::Key, FAIL),
                (Credential::Login, Behavior::Serve),
            ],
            Some(SEAT),
            false,
            ManagedLogin,
        ),
    ];

    for (name, legs, seat, forwarded, source) in rows {
        let (row, sources) = row_of(&case(name, legs, Client::Reads)).await;

        let expected = evidence("inference", "p1", seat, forwarded, 2, true);
        assert_eq!(row, expected, "{name}");
        assert_eq!(sources, [Some(source)], "{name}");
    }
}

#[tokio::test]
async fn a_pooled_seat_that_answers_after_another_failed_is_the_one_recorded() {
    // Arrange: two login seats built by the real factory; the first fails.
    let upstream = opening_rig::Upstream::start().await;
    upstream.mount(
        "/seat-a/v1/messages",
        "",
        opening_rig::Script::error(503, &json!({"error": {"type": "api_error"}})),
    );
    let rest = opening_rig::InputUsage::plain(10);
    upstream.mount(
        "/seat-b/v1/messages",
        "",
        opening_rig::Script::sse(opening_rig::anthropic_stream(None, Some(rest))),
    );
    let seats = ["seat-a", "seat-b"];
    let providers = seats
        .iter()
        .map(|seat| {
            let entry = opening_rig::oauth_seat(upstream.base(), &format!("/{seat}"), seat);
            (*seat, entry)
        })
        .collect();
    let mut config = opening_rig::config(
        providers,
        &[("opus", "pool", "claude-opus-4-7")],
        &[("a", &["opus"])],
    );
    config.pools.insert(
        "pool".to_string(),
        PoolEntry::new(seats.map(str::to_string).to_vec())
            .with_seat_selection(routectl_router::config::SeatSelection::FillFirst),
    );
    let router = opening_rig::build(config).await;
    let (ledger, usage, writer) = start_ledger().await;
    let state = AppState::for_test_with_usage(Arc::new(ArcSwap::from_pointee(router)), usage);
    let mut case = case("pool", &[], Client::Reads);
    case.stream = true;
    case.bearer = false;
    let app = axum::Router::new()
        .route(MESSAGES, post(crate::handlers::messages::messages))
        .with_state(Arc::clone(&state));

    // Act
    let response = app
        .oneshot(request(&case, &state))
        .await
        .expect("infallible");
    to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    drop(state);
    drain_usage_writer_strict(writer).await;

    // Assert
    let rows = read_rows(&ledger.path);
    let expected = evidence(
        "inference",
        "seat-b",
        Some("pool-seat#seat-b"),
        false,
        2,
        true,
    );
    assert_eq!(rows, [expected]);
    assert_eq!(read_sources(&ledger.path), [Some(ManagedLogin)]);
}
