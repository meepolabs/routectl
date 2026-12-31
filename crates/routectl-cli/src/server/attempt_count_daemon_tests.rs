//! Which provider calls a request's row counts, end to end: a real daemon,
//! real HTTP into its ingresses, real egresses of every provider format, and
//! loopback stubs that record whether they were contacted. A call counts when
//! routectl sent it or tried to; a request for which nothing was sent is
//! `gate_blocked` with a count of 0, on the ledger row and on its
//! `request finished` line alike.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use routectl_core::{Error, Provider, Result, TokenSource};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_router::{CURRENT_CONFIG_VERSION, ResolvedModel, Router, parse_config};
use routectl_testkit::with_capture;
use routectl_usage::{GroupDim, QueryMetrics, QuerySpec, RowCost};
use serde_json::{Value, json};
use wiremock::matchers::{header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::login_walk_on_tests::{hold_clock, pause};
use super::malformed_success_reply_daemon_tests::Lane;
use super::observation_reconcile_daemon_tests::Daemon;
use super::test_support::isolate_usage_db;

const ALIAS: &str = "chain";
const REQUEST_ID: &str = "attempt-count";
const REQUEST_FINISHED: &str = "request finished";
/// A discard-port address nothing listens on.
const CLOSED_PORT: &str = "http://127.0.0.1:9";
const OLD_TOKEN: &str = "synthetic-old";
const NEW_TOKEN: &str = "synthetic-new";
const LONG: Duration = Duration::from_mins(1);
/// The attempt deadline of a target that lets it pass, see [`outwait`].
const DEADLINE: Duration = Duration::from_millis(300);

/// What happens once the walk reaches a target whose format can carry the
/// request.
#[derive(Clone, Copy, Debug)]
enum Does {
    Serves,
    Fails(u16),
    /// Answers 401 to the first token and serves the one a refresh gives.
    ServesAfterRefresh,
    /// Answers 401, and the login behind the token cannot be renewed.
    RejectsLogin,
    /// Accepts the request and does not answer before the deadline.
    Hangs,
    /// Refuses the connection.
    IsDown,
    /// Its credential cannot be read.
    HasNoCredential,
    /// Its credential does not arrive before the deadline.
    WaitsForCredential,
}

type Target = (Lane, Does);

#[derive(Debug)]
struct NoCredential;

#[async_trait::async_trait]
impl TokenSource for NoCredential {
    async fn token(&self) -> Result<String> {
        Err(Error::Auth("the stored login cannot be read".into()))
    }
}

#[derive(Debug)]
struct UnrenewableLogin;

#[async_trait::async_trait]
impl TokenSource for UnrenewableLogin {
    async fn token(&self) -> Result<String> {
        Ok(OLD_TOKEN.into())
    }

    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        Err(Error::StoredLogin("renewal outage".into()))
    }
}

#[derive(Debug, Default)]
struct LateCredential {
    is_asked: AtomicBool,
}

#[async_trait::async_trait]
impl TokenSource for LateCredential {
    async fn token(&self) -> Result<String> {
        self.is_asked.store(true, Ordering::SeqCst);
        tokio::time::sleep(LONG).await;
        Ok(NEW_TOKEN.into())
    }
}

#[derive(Debug, Default)]
struct RefreshingCredential {
    refreshed: AtomicBool,
}

#[async_trait::async_trait]
impl TokenSource for RefreshingCredential {
    async fn token(&self) -> Result<String> {
        let is_new = self.refreshed.load(Ordering::SeqCst);
        Ok(if is_new { NEW_TOKEN } else { OLD_TOKEN }.into())
    }

    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        self.refreshed.store(true, Ordering::SeqCst);
        Ok(routectl_core::AuthRecovery::Renewed)
    }
}

/// `lane`'s provider reading its token from `auth`.
fn provider_reading(
    lane: Lane,
    id: &str,
    origin: &str,
    auth: Arc<dyn TokenSource>,
) -> Arc<dyn Provider> {
    match lane {
        Lane::Chat => Arc::new(OpenAiCompatProvider::new(
            OpenAiCompatConfig::new_with_auth(id, origin, auth),
        )),
        Lane::Anthropic => Arc::new(AnthropicApiProvider::new(AnthropicApiConfig {
            auth,
            base_url: origin.into(),
            ..AnthropicApiConfig::new(id, "unused")
        })),
        other => unreachable!("no case gives {other:?} its own token source"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    Whole,
    Streamed,
    TokenCount,
}

fn good_reply(lane: Lane, surface: Surface) -> ResponseTemplate {
    let body = match surface {
        Surface::Whole => lane.intact_reply("ok"),
        Surface::TokenCount => lane.intact_count(),
        Surface::Streamed => {
            assert_eq!(lane, Lane::Chat, "only a Chat target serves a stream here");
            let chunk = json!({
                "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
                "choices": [{"index": 0, "finish_reason": "stop",
                             "delta": {"role": "assistant", "content": "ok"}}]});
            format!("data: {chunk}\n\ndata: [DONE]\n\n")
        }
    };
    ResponseTemplate::new(200).set_body_raw(body, "application/json")
}

async fn stub((lane, does): Target, surface: Surface) -> MockServer {
    let server = MockServer::start().await;
    let post = || Mock::given(method("POST"));
    match does {
        Does::Fails(status) => {
            let body = json!({"error": {"type": "api_error", "message": "refused"}});
            let answer = ResponseTemplate::new(status).set_body_json(body);
            post().respond_with(answer).mount(&server).await;
        }
        Does::RejectsLogin => {
            let body = json!({"error": {"message": "expired"}});
            let answer = ResponseTemplate::new(401).set_body_json(body);
            post().respond_with(answer).mount(&server).await;
        }
        Does::ServesAfterRefresh => {
            let bearer = |token: &str| header("authorization", format!("Bearer {token}").as_str());
            let expired = json!({"error": {"message": "expired"}});
            post()
                .and(bearer(OLD_TOKEN))
                .respond_with(ResponseTemplate::new(401).set_body_json(expired))
                .mount(&server)
                .await;
            post()
                .and(bearer(NEW_TOKEN))
                .respond_with(good_reply(lane, surface))
                .mount(&server)
                .await;
        }
        Does::Hangs => {
            let answer = good_reply(lane, surface).set_delay(LONG);
            post().respond_with(answer).mount(&server).await;
        }
        Does::Serves | Does::IsDown | Does::HasNoCredential | Does::WaitsForCredential => {
            let answer = good_reply(lane, surface);
            post().respond_with(answer).mount(&server).await;
        }
    }
    server
}

/// What one request left behind.
#[derive(Debug, PartialEq, Eq)]
struct Counted {
    attempts: i64,
    outcome: String,
    /// Requests each target's stub received, in chain order.
    contacts: Vec<usize>,
}

fn counted(attempts: i64, outcome: &str, contacts: &[usize]) -> Counted {
    Counted {
        attempts,
        outcome: outcome.into(),
        contacts: contacts.to_vec(),
    }
}

/// The request a row describes and what the row and the ledger's figures say.
struct Seen {
    counted: Counted,
    status: u16,
    error_class: Option<String>,
    resolved_class: Option<String>,
    fallbacks: i64,
    /// What the usage reports count the request as; `None` when they leave it
    /// out.
    counts_as: Option<&'static str>,
    /// Requests with a known credential, as the usage reports sum them.
    with_credential: usize,
}

/// The status of the daemon's answer to `body`, once it is read whole.
async fn post(daemon: &Daemon, route: &str, body: &Value) -> u16 {
    let answer = async {
        let resp = reqwest::Client::new()
            .post(format!("{}{route}", daemon.base_url))
            .header("anthropic-version", "2023-06-01")
            .header("x-request-id", REQUEST_ID)
            .json(body)
            .send()
            .await
            .expect("the daemon answers");
        let status = resp.status().as_u16();
        resp.bytes().await.expect("a whole answer");
        status
    };
    tokio::time::timeout(LONG, answer)
        .await
        .expect("the request ends")
}

/// The answer to `request`, which waits for `stub` or for `credential` until
/// its deadline. Tokio's clock stands still until the request waits there, so
/// a slow machine does not use the deadline up on the way.
async fn outwait<T>(
    request: impl Future<Output = T>,
    stub: &MockServer,
    credential: &LateCredential,
) -> T {
    tokio::time::pause();
    let held = hold_clock();
    let deadline = async {
        let end = Instant::now() + LONG;
        while !credential.is_asked.load(Ordering::SeqCst) && contacts(stub).await == 0 {
            assert!(Instant::now() < end, "the request never got to its target");
            pause().await;
        }
        // Tokio's timers fire on whole milliseconds, rounded up.
        tokio::time::advance(DEADLINE + Duration::from_millis(1)).await;
    };
    let (answer, ()) = tokio::join!(request, deadline);
    tokio::time::resume();
    drop(held);
    answer
}

/// How many requests `stub` received.
async fn contacts(stub: &MockServer) -> usize {
    let received = stub.received_requests().await;
    received.expect("recording is on").len()
}

/// Send `body` to `route` of a daemon whose alias walks `chain`, with
/// `max_attempts` calls allowed on one target.
async fn send(
    chain: &[Target],
    max_attempts: u32,
    surface: Surface,
    (route, body): (&str, &Value),
) -> Seen {
    // A refused request never waits on IO, so a long table would spend the
    // task's cooperative budget, and a stub's drop then blocks forever.
    tokio::task::yield_now().await;
    let mut text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n[retry]\nmax_attempts = {max_attempts}\n\
         initial_backoff_ms = 0\njitter_ms = 0\n\n"
    );
    let (mut names, mut stubs, mut models) = (Vec::new(), Vec::new(), BTreeMap::new());
    let late = Arc::new(LateCredential::default());
    let mut waits_at = None;
    for (i, target) in chain.iter().enumerate() {
        let (lane, does) = *target;
        let server = stub(*target, surface).await;
        let name = format!("t{i}");
        let origin = if matches!(does, Does::IsDown) {
            CLOSED_PORT.to_string()
        } else {
            server.uri()
        };
        let auth: Option<Arc<dyn TokenSource>> = match does {
            Does::HasNoCredential => Some(Arc::new(NoCredential)),
            Does::RejectsLogin => Some(Arc::new(UnrenewableLogin)),
            Does::WaitsForCredential => Some(late.clone()),
            Does::ServesAfterRefresh => Some(Arc::new(RefreshingCredential::default())),
            _ => None,
        };
        let provider = match auth {
            Some(auth) => provider_reading(lane, &name, &origin, auth),
            None => lane.provider(&name, &origin).await,
        };
        let deadline = if matches!(does, Does::Hangs | Does::WaitsForCredential) {
            waits_at = Some(i);
            let ms = DEADLINE.as_millis();
            format!("request_timeout_ms = {ms}\nstream_first_byte_timeout_ms = {ms}\n")
        } else {
            String::new()
        };
        text.push_str(&format!(
            "[providers.{name}]\n{}{deadline}\n[models.{name}]\nprovider = \"{name}\"\n\
             upstream = \"us.anthropic.claude-sonnet-4-5\"\n\n",
            lane.provider_toml(),
        ));
        let upstream = "us.anthropic.claude-sonnet-4-5";
        let model = ResolvedModel::new(&name, &name, provider, upstream);
        models.insert(name.clone(), Arc::new(model));
        names.push(name);
        stubs.push(server);
    }
    text.push_str(&format!("[aliases]\n{ALIAS} = {names:?}\n"));
    let mut config = parse_config(&text).expect("a valid chain");
    let _usage_dir = isolate_usage_db(&mut config);
    let mut router = Router::new(Arc::new(config.clone()));
    router.install_resolved_models(models);

    let ((status, usage_db, daemon), events) = with_capture(async {
        let daemon = Daemon::spawn(config, router).await;
        let request = post(&daemon, route, body);
        let status = match waits_at {
            Some(i) => outwait(request, &stubs[i], &late).await,
            None => request.await,
        };
        daemon.await_row(REQUEST_ID).await;
        (status, daemon.usage_db.clone(), daemon)
    })
    .await;

    let mut received = Vec::new();
    for server in &stubs {
        received.push(contacts(server).await);
    }
    let seen = read_row(&usage_db, status, received);
    let lines: Vec<_> = events
        .iter()
        .filter(|e| e.message == REQUEST_FINISHED)
        .collect();
    assert_eq!(lines.len(), 1, "one line for the one request");
    assert_eq!(
        (lines[0].field("attempt_count"), lines[0].field("outcome")),
        (
            Some(seen.counted.attempts.to_string().as_str()),
            Some(seen.counted.outcome.as_str())
        ),
        "the finished line says what the row says"
    );
    daemon.shutdown().await;
    seen
}

fn read_row(usage_db: &std::path::Path, status: u16, contacts: Vec<usize>) -> Seen {
    let mut db = routectl_usage::open_readonly(usage_db).expect("read-only open");
    let (counted, error_class, resolved_class, fallbacks, operation) = db
        .conn()
        .query_row(
            "SELECT attempt_count, outcome, error_class, resolved_class, fallback_count, \
             operation FROM requests WHERE request_id = ?1",
            [REQUEST_ID],
            |r| {
                let counted = Counted {
                    attempts: r.get(0)?,
                    outcome: r.get(1)?,
                    contacts,
                };
                Ok((
                    counted,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .expect("the request's row");
    let spec = QuerySpec {
        from_ms: 0,
        to_ms: i64::MAX,
        group_by: GroupDim::Model,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        bucket: None,
    };
    let deadline = Instant::now() + LONG;
    let figures =
        routectl_usage::query(&mut db, &spec, |_| RowCost::Unpriced(Vec::new()), deadline)
            .expect("the usage figures")
            .totals;
    let is_reported = operation == "inference";
    assert_eq!(figures.requests, i64::from(is_reported), "{operation}");
    Seen {
        counted,
        status,
        error_class,
        resolved_class,
        fallbacks,
        counts_as: counted_as(&figures),
        with_credential: figures.credential_sources.len(),
    }
}

/// The one count of `figures` that holds their single request.
fn counted_as(figures: &QueryMetrics) -> Option<&'static str> {
    let counts = [
        ("success", figures.ok),
        ("error", figures.errors),
        ("not sent", figures.not_sent_total),
        ("disconnected", figures.client_disconnect_total),
        ("cancelled", figures.cancelled_total),
    ];
    let held: Vec<_> = counts.into_iter().filter(|(_, n)| *n > 0).collect();
    assert!(held.len() <= 1, "one request, one count: {held:?}");
    assert_eq!(
        figures.errors_by_class.values().sum::<i64>(),
        figures.errors,
        "the classes are the errors"
    );
    held.first().map(|(name, _)| *name)
}

/// A conversation in which the assistant called a freeform tool. Only the Chat
/// format can carry that call; every other one refuses the request.
fn freeform_history(is_streamed: bool) -> Value {
    json!({"model": ALIAS, "max_tokens": 64, "stream": is_streamed, "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_1", "type": "custom",
             "custom": {"name": "run_query", "input": "select 1"}}]},
        {"role": "tool", "tool_call_id": "call_1", "content": "3 rows"},
        {"role": "user", "content": "next"}]})
}

/// An image named by an uploaded file's id, which only the Responses format
/// can carry.
fn image_by_file_id(is_streamed: bool) -> Value {
    json!({"model": ALIAS, "stream": is_streamed, "input": [
        {"type": "message", "role": "user", "content": [
            {"type": "input_image", "file_id": "file-synthetic-1", "detail": "high"}]}]})
}

fn plain(is_streamed: bool) -> Value {
    json!({"model": ALIAS, "max_tokens": 64, "stream": is_streamed,
           "messages": [{"role": "user", "content": "hi"}]})
}

const CHAT: &str = "/v1/chat/completions";
const RESPONSES: &str = "/v1/responses";
const COUNT: &str = "/v1/messages/count_tokens";

const REFUSES: Target = (Lane::Anthropic, Does::Fails(400));
const REFUSES_TOO: Target = (Lane::Gemini, Does::Fails(400));
const GATE_BLOCKED: &str = "gate_blocked";
const UPSTREAM_ERROR: &str = "upstream_error";

#[tokio::test]
async fn a_request_its_only_target_refuses_was_sent_nowhere_in_every_provider_format() {
    let (mut got_rows, mut expected_rows) = (Vec::new(), Vec::new());
    for lane in Lane::EVERY {
        for surface in [Surface::Whole, Surface::Streamed] {
            let is_streamed = surface == Surface::Streamed;
            let refused = if lane == Lane::Chat {
                (RESPONSES, image_by_file_id(is_streamed))
            } else {
                (CHAT, freeform_history(is_streamed))
            };
            let chain = [(lane, Does::Fails(400))];

            let got = send(&chain, 1, surface, (refused.0, &refused.1)).await;
            let control = send(&chain, 1, surface, (CHAT, &plain(is_streamed))).await;

            let case = format!("{lane:?} {surface:?}");
            got_rows.push((case.clone(), got.counted, control.counted));
            expected_rows.push((
                case,
                counted(0, GATE_BLOCKED, &[0]),
                counted(1, UPSTREAM_ERROR, &[1]),
            ));
        }
    }
    assert_eq!(got_rows, expected_rows, "refused, then a sendable control");
}

/// The row still names what refused the request, and the usage reports count it
/// as not sent, not as an error; no credential was used for it.
#[tokio::test]
async fn a_request_every_target_refuses_keeps_its_cause_and_counts_as_not_sent() {
    for surface in [Surface::Whole, Surface::Streamed] {
        let body = freeform_history(surface == Surface::Streamed);

        let got = send(&[REFUSES, REFUSES_TOO], 1, surface, (CHAT, &body)).await;

        assert_eq!(
            got.counted,
            counted(0, GATE_BLOCKED, &[0, 0]),
            "{surface:?}"
        );
        assert_eq!(
            (got.error_class.as_deref(), got.resolved_class.as_deref()),
            (Some("local_refusal"), Some("bad-request")),
            "{surface:?}"
        );
        assert_eq!(got.fallbacks, 1, "{surface:?}");
        assert_eq!(
            (got.counts_as, got.with_credential),
            (Some("not sent"), 0),
            "{surface:?}"
        );
        assert_eq!(got.status, 400, "{surface:?}");
    }
}

struct Row {
    name: &'static str,
    chain: &'static [Target],
    max_attempts: u32,
    whole: (i64, &'static str, &'static [usize]),
    streamed: (i64, &'static str, &'static [usize]),
}

impl Row {
    /// A row that ends the same way whole and streamed, one call per target.
    const fn alike(
        name: &'static str,
        chain: &'static [Target],
        expected: (i64, &'static str, &'static [usize]),
    ) -> Self {
        Self {
            name,
            chain,
            max_attempts: 1,
            whole: expected,
            streamed: expected,
        }
    }
}

/// The usage reports follow the row: a request that was sent or tried and then
/// failed is an error, also when a target before or after it was not dialed.
#[tokio::test]
async fn a_row_counts_the_calls_that_were_sent_or_tried() {
    let rows = [
        Row::alike(
            "refused, then answered",
            &[REFUSES, (Lane::Chat, Does::Serves)],
            (1, "ok", &[0, 1]),
        ),
        Row::alike(
            "two refused, then an upstream error",
            &[REFUSES, REFUSES_TOO, (Lane::Chat, Does::Fails(500))],
            (1, UPSTREAM_ERROR, &[0, 0, 1]),
        ),
        Row::alike(
            "an upstream error, then refused",
            &[(Lane::Chat, Does::Fails(500)), REFUSES],
            (1, UPSTREAM_ERROR, &[1, 0]),
        ),
        Row {
            name: "refused, then an upstream error that is retried",
            chain: &[REFUSES, (Lane::Chat, Does::Fails(500))],
            max_attempts: 3,
            whole: (3, UPSTREAM_ERROR, &[0, 3]),
            streamed: (1, UPSTREAM_ERROR, &[0, 1]),
        },
        Row::alike(
            "a failed connection",
            &[(Lane::Chat, Does::IsDown)],
            (1, UPSTREAM_ERROR, &[0]),
        ),
        Row::alike(
            "a timeout",
            &[(Lane::Chat, Does::Hangs)],
            (1, UPSTREAM_ERROR, &[1]),
        ),
        Row::alike(
            "a timeout while the credential is read",
            &[(Lane::Chat, Does::WaitsForCredential)],
            (1, UPSTREAM_ERROR, &[0]),
        ),
        Row::alike(
            "a rejected token, refreshed and sent again",
            &[(Lane::Chat, Does::ServesAfterRefresh)],
            (2, "ok", &[2]),
        ),
        Row::alike(
            "a rejected login that cannot be renewed",
            &[(Lane::Chat, Does::RejectsLogin)],
            (1, UPSTREAM_ERROR, &[1]),
        ),
        Row::alike(
            "a rejected login that cannot be renewed, then answered",
            &[(Lane::Chat, Does::RejectsLogin), (Lane::Chat, Does::Serves)],
            (2, "ok", &[1, 1]),
        ),
        Row::alike(
            "a credential that cannot be read",
            &[(Lane::Chat, Does::HasNoCredential)],
            (0, GATE_BLOCKED, &[0]),
        ),
        Row::alike(
            "a credential that cannot be read, then answered",
            &[
                (Lane::Chat, Does::HasNoCredential),
                (Lane::Chat, Does::Serves),
            ],
            (1, "ok", &[0, 1]),
        ),
    ];
    let (mut got_rows, mut expected_rows) = (Vec::new(), Vec::new());
    for row in rows {
        for surface in [Surface::Whole, Surface::Streamed] {
            let is_streamed = surface == Surface::Streamed;
            let (attempts, outcome, contacts) = if is_streamed { row.streamed } else { row.whole };
            let body = freeform_history(is_streamed);

            let got = send(row.chain, row.max_attempts, surface, (CHAT, &body)).await;

            let case = format!("{}, {surface:?}", row.name);
            let counts_as = match outcome {
                "ok" => "success",
                GATE_BLOCKED => "not sent",
                _ => "error",
            };
            expected_rows.push((
                case.clone(),
                counted(attempts, outcome, contacts),
                Some(counts_as),
            ));
            got_rows.push((case, got.counted, got.counts_as));
        }
    }
    assert_eq!(got_rows, expected_rows);
}

/// The row of a rejected login that could not be renewed names the login's
/// failure, with the status the client got.
#[tokio::test]
async fn a_rejected_login_that_cannot_be_renewed_is_an_auth_error_of_the_request() {
    for surface in [Surface::Whole, Surface::Streamed] {
        let body = plain(surface == Surface::Streamed);

        let got = send(
            &[(Lane::Chat, Does::RejectsLogin)],
            1,
            surface,
            (CHAT, &body),
        )
        .await;

        assert_eq!(got.counted, counted(1, UPSTREAM_ERROR, &[1]), "{surface:?}");
        assert_eq!(
            (got.error_class.as_deref(), got.resolved_class.as_deref()),
            (Some("auth"), Some("auth")),
            "{surface:?}: an upstream's own 401 reads `upstream`"
        );
        assert_eq!(got.status, 503, "{surface:?}");
    }
}

#[tokio::test]
async fn a_token_count_counts_the_calls_that_were_sent_or_tried() {
    let (refused, sendable) = (freeform_history(false), plain(false));
    let anthropic = |does| (Lane::Anthropic, does);
    let rows: [(&str, Vec<Target>, &Value, Counted); 8] = [
        (
            "refused by anthropic-api",
            vec![anthropic(Does::Serves)],
            &refused,
            counted(0, GATE_BLOCKED, &[0]),
        ),
        (
            "refused by bedrock invoke",
            vec![(Lane::Invoke, Does::Serves)],
            &refused,
            counted(0, GATE_BLOCKED, &[0]),
        ),
        (
            "refused by bedrock converse",
            vec![(Lane::Converse, Does::Serves)],
            &refused,
            counted(0, GATE_BLOCKED, &[0]),
        ),
        (
            "ended by the first of two refusing targets",
            vec![anthropic(Does::Serves), (Lane::Invoke, Does::Serves)],
            &refused,
            counted(0, GATE_BLOCKED, &[0, 0]),
        ),
        (
            "answered",
            vec![anthropic(Does::Serves)],
            &sendable,
            counted(1, "ok", &[1]),
        ),
        (
            "cannot count, then a credential that cannot be read",
            vec![
                anthropic(Does::Fails(501)),
                anthropic(Does::HasNoCredential),
            ],
            &sendable,
            counted(1, UPSTREAM_ERROR, &[1, 0]),
        ),
        (
            "a failed connection",
            vec![anthropic(Does::IsDown)],
            &sendable,
            counted(1, UPSTREAM_ERROR, &[0]),
        ),
        (
            "a timeout",
            vec![anthropic(Does::Hangs)],
            &sendable,
            counted(1, UPSTREAM_ERROR, &[1]),
        ),
    ];
    let (mut got_rows, mut expected_rows) = (Vec::new(), Vec::new());
    for (name, chain, body, expected) in rows {
        let got = send(&chain, 1, Surface::TokenCount, (COUNT, body)).await;

        got_rows.push((name, got.counted));
        expected_rows.push((name, expected));
    }
    assert_eq!(got_rows, expected_rows);
}
