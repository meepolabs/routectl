//! Usage figures from the request to the reader: requests through
//! `ingress_handle` against a loopback upstream, written by the usage writer
//! and read back through the grouped query and the `routectl usage` renderer.

use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use axum::body::{Bytes, to_bytes};
use routectl_router::{Config, ProviderEntry, ProviderRuntimePolicy};
use routectl_usage::test_support::start_writer;
use routectl_usage::{
    CHANNEL_CAPACITY, GroupDim, QuerySpec, RowCost, UsageDb, UsageHandle, UsageWriter,
    open_readonly,
};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ingress_handle;
use super::opening_rig::{build, compat_provider, config, oauth_seat, session_headers};
use crate::commands::pricing::PriceSnapshot;
use crate::commands::usage::{UsageArgs, WindowFlag, build_output};
use crate::ingress::openai::OpenAiIngress;
use crate::local_time::LocalZone;
use crate::server::AppState;
use crate::server::request_id::RequestId;
use crate::server::test_support::drain_usage_writer_strict;

const PROBE: &str = "probe";
const LANDING_BUDGET: Duration = Duration::from_secs(10);

/// A daemon state over `config` with a persisting ledger.
struct Rig {
    state: Arc<AppState>,
    usage: UsageHandle,
    /// Held so the writer keeps running; behind a lock only so futures
    /// borrowing the rig stay `Send`.
    _writer: parking_lot::Mutex<UsageWriter>,
    dir: tempfile::TempDir,
}

impl Rig {
    async fn new(config: Config) -> Self {
        let dir = tempfile::tempdir().expect("ledger dir");
        let (usage, writer) = start_writer(dir.path().join("usage.db"), CHANNEL_CAPACITY, 0);
        let router = Arc::new(ArcSwap::from_pointee(build(config).await));
        Self {
            state: AppState::for_test_with_usage(router, usage.clone()),
            usage,
            _writer: parking_lot::Mutex::new(writer),
            dir,
        }
    }

    async fn respond(&self, request_id: &str) -> axum::response::Response {
        self.respond_as(request_id, false).await
    }

    async fn respond_as(&self, request_id: &str, stream: bool) -> axum::response::Response {
        let body = json!({"model": "a", "stream": stream,
                          "messages": [{"role": "user", "content": "q"}]});
        ingress_handle(
            Arc::clone(&self.state),
            session_headers(None),
            Some(RequestId(request_id.to_string())),
            Ok(Bytes::from(body.to_string())),
            OpenAiIngress,
        )
        .await
    }

    async fn send(&self, request_id: &str) {
        let resp = self.respond(request_id).await;
        to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body drains");
    }

    /// The ledger once `rows` rows have landed.
    async fn ledger(&self, rows: u64) -> UsageDb {
        let deadline = Instant::now() + LANDING_BUDGET;
        while self.usage.counters().persisted() < rows {
            assert!(Instant::now() < deadline, "{rows} rows never landed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        open_readonly(self.dir.path().join("usage.db")).expect("open ledger")
    }

    /// The ledger file once the writer has closed it.
    async fn closed_ledger(self) -> (tempfile::TempDir, UsageDb) {
        let Self {
            state,
            usage,
            _writer: writer,
            dir,
        } = self;
        drop((state, usage));
        drain_usage_writer_strict(writer.into_inner()).await;
        let db = open_readonly(dir.path().join("usage.db")).expect("open ledger");
        (dir, db)
    }
}

/// How one target of the chain behaves.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Serves,
    /// Fails its first call and serves the next.
    FailsOnce,
    Fails,
    /// Over its request limit when the probe arrives, so never dialed by it.
    Gated,
    /// A context window no request fits, so dropped before the walk.
    TooSmall,
    /// Accepts the call and answers long after the client has gone.
    Hangs,
}

#[derive(Clone, Copy)]
enum Client {
    Reads,
    /// Leaves with the response built and unread.
    DropsBody,
    /// Leaves while the last target is being dialed.
    LeavesMidDispatch,
}

/// What the ledger recorded of the probe, and what the query counts for it.
#[derive(Debug, PartialEq)]
struct Recorded {
    outcome: String,
    provider: String,
    attempts: i64,
    fallback_count: i64,
    fallback_served: i64,
}

fn served(last: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64, "model": last,
        "choices": [{"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}))
}

async fn mount(upstream: &MockServer, name: &str, target: Target) {
    let on = |template: ResponseTemplate| {
        Mock::given(method("POST"))
            .and(path(format!("/{name}/v1/chat/completions")))
            .respond_with(template)
    };
    let failed = || ResponseTemplate::new(503);
    match target {
        Target::Fails => on(failed()).mount(upstream).await,
        Target::Hangs => {
            on(served(name).set_delay(Duration::from_mins(1)))
                .mount(upstream)
                .await;
        }
        Target::FailsOnce => {
            on(failed()).up_to_n_times(1).mount(upstream).await;
            on(served(name)).mount(upstream).await;
        }
        Target::Serves | Target::Gated | Target::TooSmall => {
            on(served(name)).mount(upstream).await;
        }
    }
}

const NAMES: [&str; 3] = ["p0", "p1", "p2"];
const MODELS: [&str; 3] = ["m0", "m1", "m2"];

fn chain_config(base: &str, targets: &[Target]) -> Config {
    let providers = targets
        .iter()
        .zip(NAMES)
        .map(|(target, name)| {
            let mut runtime = ProviderRuntimePolicy::default();
            runtime.rpm_limit = (*target == Target::Gated).then_some(1);
            let entry = compat_provider(base, &format!("/{name}")).with_runtime(runtime);
            (name, entry)
        })
        .collect();
    let models: Vec<_> = (0..targets.len())
        .map(|i| (MODELS[i], NAMES[i], "upstream"))
        .collect();
    let mut config = config(providers, &models, &[("a", &MODELS[..targets.len()])]);
    for (target, model) in targets.iter().zip(MODELS) {
        if *target == Target::TooSmall {
            config.models.get_mut(model).expect("model").context_window = Some(1);
        }
    }
    config.window_gate.enabled = true;
    config.retry.max_attempts = if targets.contains(&Target::FailsOnce) {
        2
    } else {
        1
    };
    config.retry.initial_backoff_ms = 1;
    config
}

async fn probe(targets: &[Target], client: Client) -> Recorded {
    let upstream = MockServer::start().await;
    for (target, name) in targets.iter().zip(NAMES) {
        mount(&upstream, name, *target).await;
    }
    let rig = Rig::new(chain_config(&upstream.uri(), targets)).await;
    // Each priming request spends the one token of the next gated target.
    let gated = targets.iter().filter(|t| **t == Target::Gated).count();
    for i in 0..gated {
        rig.send(&format!("prime-{i}")).await;
    }
    match client {
        Client::Reads => rig.send(PROBE).await,
        Client::DropsBody => drop(rig.respond(PROBE).await),
        Client::LeavesMidDispatch => {
            let last = format!("/{}/v1/chat/completions", NAMES[targets.len() - 1]);
            tokio::select! {
                _ = rig.respond(PROBE) => panic!("the last target answered"),
                () = dialed(&upstream, &last) => {}
            }
        }
    }
    let mut db = rig.ledger(gated as u64 + 1).await;
    recorded(&mut db)
}

async fn dialed(upstream: &MockServer, wanted: &str) {
    let deadline = Instant::now() + LANDING_BUDGET;
    loop {
        let requests = upstream.received_requests().await.expect("recording");
        if requests.iter().any(|r| r.url.path() == wanted) {
            return;
        }
        assert!(Instant::now() < deadline, "{wanted} was never dialed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn recorded(db: &mut UsageDb) -> Recorded {
    let (outcome, provider, model, attempts, fallback_count) = db
        .conn()
        .query_row(
            "SELECT outcome, provider, model, attempt_count, fallback_count \
             FROM requests WHERE request_id = ?1",
            [PROBE],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, String>(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            },
        )
        .expect("the probe row");
    let spec = QuerySpec {
        from_ms: 0,
        to_ms: i64::MAX,
        group_by: GroupDim::Model,
        alias_filter: None,
        provider_filter: None,
        model_filter: Some(model),
        bucket: None,
    };
    let result = routectl_usage::query(
        db,
        &spec,
        |_| RowCost::Unpriced(Vec::new()),
        Instant::now() + Duration::from_mins(1),
    )
    .expect("query");
    assert_eq!(result.totals.requests, 1, "only the probe ended there");
    Recorded {
        outcome,
        provider,
        attempts,
        fallback_count,
        fallback_served: result.totals.fallback_served,
    }
}

/// `fallback_count` is the position of the last target reached in the chain
/// the walk was given, and the query counts a request that succeeded past the
/// first. The position is not a number of dials or of failures: a gated
/// target is passed without a dial and still moves it, a target dropped before
/// the walk does not, and a request abandoned mid-dispatch records 0 beside
/// its second target.
#[tokio::test]
async fn only_a_success_past_the_first_position_counts_as_served_by_fallback() {
    use Client::{DropsBody, LeavesMidDispatch, Reads};
    use Target::{Fails, FailsOnce, Gated, Hangs, Serves, TooSmall};
    type Row = (
        &'static str,
        &'static [Target],
        Client,
        (&'static str, &'static str, i64, i64, i64),
    );
    // Expected: outcome, provider, attempt_count, fallback_count, fallback_served.
    let rows: [Row; 9] = [
        (
            "first target serves",
            &[Serves, Serves],
            Reads,
            ("ok", "p0", 1, 0, 0),
        ),
        (
            "same target retried",
            &[FailsOnce, Serves],
            Reads,
            ("ok", "p0", 2, 0, 0),
        ),
        (
            "second serves",
            &[Fails, Serves],
            Reads,
            ("ok", "p1", 2, 1, 1),
        ),
        (
            "two gated, third serves",
            &[Gated, Gated, Serves],
            Reads,
            ("ok", "p2", 1, 2, 1),
        ),
        (
            "first dropped by its window",
            &[TooSmall, Serves],
            Reads,
            ("ok", "p1", 1, 0, 0),
        ),
        (
            "both fail",
            &[Fails, Fails],
            Reads,
            ("upstream_error", "p1", 2, 1, 0),
        ),
        (
            "unread second answer",
            &[Fails, Serves],
            DropsBody,
            ("client_disconnect", "p1", 2, 1, 0),
        ),
        (
            "unread first answer",
            &[Serves, Serves],
            DropsBody,
            ("client_disconnect", "p0", 1, 0, 0),
        ),
        (
            "left during the second dial",
            &[Fails, Hangs],
            LeavesMidDispatch,
            ("cancelled", "p1", 0, 0, 0),
        ),
    ];
    for (name, targets, client, expected) in rows {
        let got = probe(targets, client).await;

        let (outcome, provider, attempts, fallback_count, fallback_served) = expected;
        assert_eq!(
            got,
            Recorded {
                outcome: outcome.to_string(),
                provider: provider.to_string(),
                attempts,
                fallback_count,
                fallback_served,
            },
            "{name}"
        );
    }
}

/// 2027-01-15 08:00, 09:00 and 10:00 UTC.
const GENERAL_RESET: &str = "1800000000";
const FIVE_HOUR_RESET: &str = "1800003600";
const SEVEN_DAY_RESET: &str = "1800007200";

const FRESH: time::Duration = time::Duration::seconds(30);
const LONG_PAST: time::Duration = time::Duration::days(300);

/// One request through `entry`, whose upstream answers `body` with `headers`:
/// the quota lines `routectl usage` prints from that ledger at each age of the
/// reading. With `login`, the row is given that seat and the report is read
/// under that entry: a managed login whose host is fixed cannot be pointed at
/// a loopback upstream.
async fn quota_lines_at(
    ages: &[time::Duration],
    entry: impl Fn(&str) -> ProviderEntry + Send,
    login: Option<(&str, ProviderEntry)>,
    body: ResponseTemplate,
    headers: &[(&str, &str)],
) -> Vec<Vec<String>> {
    let upstream = MockServer::start().await;
    let answer = headers.iter().fold(body, |template, (name, value)| {
        template.insert_header(*name, *value)
    });
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&upstream)
        .await;
    let base = upstream.uri();
    let configured = |entry| {
        config(
            vec![("login", entry)],
            &[("m", "login", "upstream")],
            &[("a", &["m"])],
        )
    };
    let rig = Rig::new(configured(entry(&base))).await;
    rig.send(PROBE).await;
    let mut db = rig.ledger(1).await;
    let (outcome, ts_start): (String, i64) = db
        .conn()
        .query_row("SELECT outcome, ts_start FROM requests", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("the row");
    assert_eq!(outcome, "ok");
    let reported = match login {
        None => entry(&base),
        Some((seat, entry)) => {
            routectl_usage::open(rig.dir.path().join("usage.db"))
                .expect("open ledger to write")
                .conn()
                .execute("UPDATE requests SET seat = ?1", [seat])
                .expect("set the seat");
            entry
        }
    };
    let config = configured(reported);
    let read_at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ts_start) * 1_000_000)
        .expect("request time");
    ages.iter()
        .map(|age| quota_lines(&mut db, &config, read_at + *age))
        .collect()
}

fn quota_lines(db: &mut UsageDb, config: &Config, now: time::OffsetDateTime) -> Vec<String> {
    let args = UsageArgs {
        window: WindowFlag::All,
        since: None,
        until: None,
        by: None,
        detail: false,
        db: None,
    };
    build_output(
        db,
        config,
        &PriceSnapshot::default(),
        &args,
        &LocalZone::utc(),
        now,
    )
    .expect("usage output")
    .lines()
    .filter(|l| l.starts_with("quota["))
    .map(str::to_string)
    .collect()
}

/// The five-hour percentage prints beside the five-hour reset, never the
/// general or seven-day one, and an answer without the five-hour reset prints
/// none.
#[tokio::test]
async fn a_unified_quota_line_pairs_the_five_hour_use_with_its_own_reset() {
    let common = [
        ("anthropic-ratelimit-unified-status", "allowed"),
        (
            "anthropic-ratelimit-unified-representative-claim",
            "seven_day",
        ),
        ("anthropic-ratelimit-unified-overage-status", "rejected"),
        ("anthropic-ratelimit-unified-reset", GENERAL_RESET),
        ("anthropic-ratelimit-unified-5h-utilization", "0.64"),
        ("anthropic-ratelimit-unified-7d-utilization", "0.47"),
        ("anthropic-ratelimit-unified-7d-reset", SEVEN_DAY_RESET),
    ];
    let own = ("anthropic-ratelimit-unified-5h-reset", FIVE_HOUR_RESET);
    for (own_reset, printed) in [(Some(own), "2027-01-15 09:00"), (None, "-")] {
        // Arrange
        let body = ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}}));
        let headers: Vec<_> = common.into_iter().chain(own_reset).collect();

        // Act
        let lines = quota_lines_at(
            &[FRESH, LONG_PAST],
            |base| oauth_seat(base, "/seat", "one"),
            None,
            body,
            &headers,
        )
        .await;

        // Assert
        let line = |age: &str| {
            vec![format!(
                "quota[test-loopback#one]: status=allowed utilization=64% overage_status=rejected \
                 reset={printed} read={age} ago"
            )]
        };
        assert_eq!(lines, [line("under 1 min"), line("300 days")]);
    }
}

/// The slot-named family pairs the primary percentage with the primary reset.
/// The primary slot's length varies by plan, so the line names no length and
/// reads the same for a five-hour primary and a weekly one.
#[tokio::test]
async fn a_slot_quota_line_pairs_the_primary_use_with_the_primary_reset() {
    for primary_minutes in ["300", "10080"] {
        // Arrange
        let completed = json!({"type": "response.completed", "response": {
            "id": "resp_1", "object": "response", "status": "completed", "model": "upstream",
            "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                        "content": [{"type": "output_text", "text": "ok"}]}],
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}});
        let body = ResponseTemplate::new(200)
            .set_body_raw(format!("data: {completed}\n\n"), "text/event-stream");
        let headers = [
            ("x-codex-active-limit", "premium"),
            ("x-codex-primary-used-percent", "16"),
            ("x-codex-primary-window-minutes", primary_minutes),
            ("x-codex-primary-reset-at", FIVE_HOUR_RESET),
            ("x-codex-secondary-used-percent", "80"),
            ("x-codex-secondary-window-minutes", "10080"),
            ("x-codex-secondary-reset-at", SEVEN_DAY_RESET),
        ];

        // Act
        let lines = quota_lines_at(
            &[FRESH],
            |base| {
                ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
                    .with_base_url(base)
            },
            Some((
                "codex#one",
                ProviderEntry::openai_responses("oauth://codex#one"),
            )),
            body,
            &headers,
        )
        .await;

        // Assert
        assert_eq!(
            lines,
            [[
                "quota[codex#one]: status=unknown utilization=16% overage_status=- \
               reset=2027-01-15 09:00 read=under 1 min ago"
            ]],
            "{primary_minutes}"
        );
    }
}

/// A Chat stream may stop after its `finish_reason`, in a line it never
/// finishes. The reply is whole; token counts that did not arrive before that
/// line are stored as not reported.
#[tokio::test]
async fn a_stream_that_stops_before_its_usage_stores_no_token_counts() {
    let chunk = |delta: serde_json::Value, finish: Option<&str>| {
        json!({"id": "c1", "model": "upstream", "created": 1,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let reply = [
        chunk(json!({"role": "assistant", "content": "ok"}), None),
        chunk(json!({}), Some("stop")),
    ];
    let usage = json!({"id": "c1", "model": "upstream", "created": 1, "choices": [],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}});
    let rows = [
        ("no usage", reply.to_vec(), (None, None)),
        ("usage", [&reply[..], &[usage]].concat(), (Some(3), Some(2))),
    ];
    for (name, events, expected) in rows {
        // Arrange
        let mut body: Vec<u8> = events
            .iter()
            .flat_map(|event| format!("data: {event}\n\n").into_bytes())
            .collect();
        body.extend(b"data: {");
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&upstream)
            .await;
        let rig = Rig::new(chain_config(&upstream.uri(), &[Target::Serves])).await;

        // Act
        let resp = rig.respond_as(PROBE, true).await;
        to_bytes(resp.into_body(), usize::MAX)
            .await
            .expect("body drains");

        // Assert
        let (_dir, db) = rig.closed_ledger().await;
        let stored: (String, Option<i64>, Option<i64>) = db
            .conn()
            .query_row(
                "SELECT outcome, input_tokens, output_tokens FROM requests",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("one row");
        let (input, output) = expected;
        assert_eq!(stored, ("ok".to_owned(), input, output), "{name}");
    }
}
