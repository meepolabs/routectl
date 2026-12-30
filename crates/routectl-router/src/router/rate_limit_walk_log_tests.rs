//! What the log shows of a 429 the fallback walk met, over the real
//! anthropic-api egress dialing mock origins: one INFO line per rate-limited
//! target when a later target serves, one WARN per refused attempt on every
//! other end, and nothing twice. Every row checks each line at INFO or above,
//! and the egress's own `upstream error` line at any level, with all its
//! fields and in order. A second test pins the reply, the calls, the dispatch
//! meta and the breakers of the same rows.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use routectl_core::schema::ForwardedBearer;
use routectl_core::{ChatRequest, Error, Provider, Result, TokenSource};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tracing::Level;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::super::probe_test_support::{RECHECK_PATH, lane, remote_router};
use super::super::{Router, RouterOptions};
use crate::config::{AliasValue, Auth, Config, PoolEntry, ProviderEntry};
use crate::field_verdict::FieldVerdictKey;
use crate::probe_scheduler::ProbeValidator;
use crate::resolved::ResolvedModel;
use crate::seat_pool::SeatTarget;

const ALIAS: &str = "chain";
/// How long the client stays once a later attempt is held.
const HELD_FOR: Duration = Duration::from_millis(50);
/// Upstream text that must never reach a line.
const PLANTED_KEY: &str = "sk-ant-api03-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// Request text that must never reach a line.
const CLIENT_TEXT: &str = "client-prompt-text";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    Complete,
    Stream,
    Count,
}

const MESSAGES: &[Surface] = &[Surface::Complete, Surface::Stream];

/// One upstream answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Serves,
    Fails(u16),
    /// A 429 naming a reset past the in-loop cap, which rests the target.
    LimitedFor(u64),
    Holds,
}

use Step::{Fails, Holds, LimitedFor, Serves};

/// What a chain entry is, besides its answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Plain,
    /// Two accounts behind one model entry.
    Pool,
    /// Sends the client's own credential.
    Forwarded,
    /// Its login refresh fails without the refresh token being refused.
    FailsRefresh,
    /// Its breaker is open before the request.
    Resting,
}

/// A chain entry and its answers in call order, the last one repeating.
#[derive(Clone, Copy, Debug)]
struct Leg {
    kind: Kind,
    script: &'static [Step],
}

const fn leg(script: &'static [Step]) -> Leg {
    Leg {
        kind: Kind::Plain,
        script,
    }
}

const fn leg_of(kind: Kind, script: &'static [Step]) -> Leg {
    Leg { kind, script }
}

const LIMITED: Leg = leg(&[Fails(429)]);
const SERVING: Leg = leg(&[Serves]);

/// Answers as its script says and announces each request.
struct Scripted {
    name: String,
    script: &'static [Step],
    calls: AtomicUsize,
    held: Arc<Notify>,
}

impl Respond for Scripted {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        match self.script[call.min(self.script.len() - 1)] {
            Serves => served(request),
            Fails(status) => self.failure(status),
            LimitedFor(secs) => self
                .failure(429)
                .insert_header("retry-after", secs.to_string().as_str()),
            Holds => {
                self.held.notify_one();
                ResponseTemplate::new(200).set_delay(Duration::from_mins(1))
            }
        }
    }
}

impl Scripted {
    fn failure(&self, status: u16) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_json(json!({
            "type": "error",
            "error": {
                "type": "synthetic_error",
                "message": format!("reason-{}-{status} {PLANTED_KEY}", self.name),
            }
        }))
    }
}

fn served(request: &Request) -> ResponseTemplate {
    let ok = ResponseTemplate::new(200);
    if request.url.path().ends_with("count_tokens") {
        return ok.set_body_json(json!({"input_tokens": 3}));
    }
    let body: Value = serde_json::from_slice(&request.body).expect("json body");
    if body["stream"] != json!(true) {
        return ok.set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}
        }));
    }
    let frames = [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ];
    let wire: String = frames
        .iter()
        .map(|f| {
            format!(
                "event: {}\ndata: {f}\n\n",
                f["type"].as_str().expect("type")
            )
        })
        .collect();
    ok.set_body_raw(wire, "text/event-stream")
}

/// A login whose refresh cannot be reached.
#[derive(Debug)]
struct RefreshUnreachable;

#[async_trait]
impl TokenSource for RefreshUnreachable {
    async fn token(&self) -> Result<String> {
        Ok("k".into())
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        Err(Error::StoredLogin("refresh endpoint unreachable".into()))
    }
}

fn provider(name: &str, base_url: &str, kind: Kind) -> Arc<dyn Provider> {
    let mut cfg = AnthropicApiConfig::new(name, "k");
    cfg.base_url = base_url.to_string();
    if kind == Kind::FailsRefresh {
        cfg.auth = Arc::new(RefreshUnreachable);
    }
    Arc::new(AnthropicApiProvider::new(cfg))
}

struct Walk {
    router: Router,
    /// One origin per dialed account, with its name.
    origins: Vec<(String, MockServer)>,
    /// Notified when a holding origin has the request.
    held: Arc<Notify>,
}

impl Walk {
    async fn origin(&mut self, name: &str, script: &'static [Step]) -> String {
        // Building and dropping many mock servers without waiting on IO
        // blocks their pool.
        tokio::task::yield_now().await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(Scripted {
                name: name.to_string(),
                script,
                calls: AtomicUsize::new(0),
                held: Arc::clone(&self.held),
            })
            .mount(&server)
            .await;
        let uri = server.uri();
        self.origins.push((name.to_string(), server));
        uri
    }

    /// Each target's breaker phase and last settled outcome, in chain order.
    fn breakers(&self) -> String {
        let states = self.origins.iter().map(|(name, _)| {
            let key = match name.split_once('-') {
                Some((model, _)) => format!("{model}#{name}"),
                None => name.clone(),
            };
            let gate = self.router.gate_status_for_tests(&key);
            let outcome = gate.last_outcome.map_or("none", |o| o.wire_token());
            format!("{key}:{:?}/{outcome}", gate.circuit)
        });
        states.collect::<Vec<_>>().join(" ")
    }

    async fn calls(&self) -> Vec<(String, usize)> {
        let mut calls = Vec::new();
        for (name, server) in &self.origins {
            let received = server.received_requests().await.map_or(0, |r| r.len());
            calls.push((name.clone(), received));
        }
        calls
    }
}

/// A chain over `legs`, each entry `tN` on its own origin and upstream id,
/// with `max_attempts` attempts per target.
async fn walk_over(legs: &[Leg], max_attempts: u32) -> Walk {
    let mut config = Config::default();
    config.retry.max_attempts = max_attempts;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    let mut walk = Walk {
        router: Router::new(Arc::new(Config::default())),
        origins: Vec::new(),
        held: Arc::new(Notify::new()),
    };
    let mut models = BTreeMap::new();
    for (idx, leg) in legs.iter().enumerate() {
        let name = format!("t{idx}");
        let upstream = format!("upstream-{idx}");
        let model = if leg.kind == Kind::Pool {
            let mut seats = Vec::new();
            let members = [format!("{name}-a"), format!("{name}-b")];
            for member in &members {
                let base = walk.origin(member, leg.script).await;
                seats.push(SeatTarget::new(
                    member.clone(),
                    provider(member, &base, leg.kind),
                    Some(routectl_auth::SecretRef::OAuth {
                        provider: member.clone(),
                        label: None,
                    }),
                    false,
                ));
                config.providers.insert(
                    member.clone(),
                    ProviderEntry::anthropic_api(format!("oauth://{member}")).with_base_url(base),
                );
            }
            let pool = format!("{name}-pool");
            config
                .pools
                .insert(pool.clone(), PoolEntry::new(members.to_vec()));
            let first = seats[0].provider.clone().expect("a built seat");
            ResolvedModel::new(&name, pool, first, upstream).with_seats(Arc::from(seats))
        } else {
            let base = walk.origin(&name, leg.script).await;
            let mut entry = ProviderEntry::anthropic_api("literal:k").with_base_url(&base);
            if leg.kind == Kind::Forwarded {
                entry = entry.with_credential("forwarded").with_auth(Auth::Bearer);
            }
            config.providers.insert(name.clone(), entry);
            ResolvedModel::new(&name, &name, provider(&name, &base, leg.kind), upstream)
        };
        models.insert(name, Arc::new(model));
    }
    let names = (0..legs.len()).map(|idx| format!("t{idx}")).collect();
    config
        .aliases
        .insert(ALIAS.into(), AliasValue::Chain(names));
    walk.router = Router::new(Arc::new(config));
    walk.router.install_resolved_models(models);
    for (idx, leg) in legs.iter().enumerate() {
        if leg.kind == Kind::Resting {
            assert!(
                walk.router
                    .force_open_breaker(&format!("t{idx}"), Duration::from_mins(5))
            );
        }
    }
    walk
}

fn request(row: &Row) -> ChatRequest {
    let mut messages = vec![json!({"role": "user", "content": CLIENT_TEXT})];
    if row.system_turn {
        messages.extend([
            json!({"role": "assistant", "content": "a"}),
            json!({"role": "user", "content": "b"}),
            json!({"role": "system", "content": "note"}),
        ]);
    }
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": ALIAS, "max_tokens": 64, "messages": messages,
    }))
    .expect("request json");
    if row.legs[0].kind == Kind::Forwarded {
        req.routectl_internal.forwarded_bearer = Some(ForwardedBearer::new("client-token".into()));
    }
    req
}

/// The reply as the caller reads it: `served`, the upstream status, or the
/// error's kind.
fn reply(result: std::result::Result<(), Error>) -> String {
    match result {
        Ok(()) => "served".into(),
        Err(Error::Upstream { status, .. }) => format!("upstream {status}"),
        Err(Error::StoredLogin(_)) => "stored login".into(),
        Err(other) => format!("{other:?}"),
    }
}

struct Dispatched {
    reply: String,
    /// `attempts/fallbacks served_provider`.
    meta: String,
    events: Vec<CapturedEvent>,
}

async fn dispatch(walk: &Walk, row: &Row, surface: Surface) -> Dispatched {
    let ((reply, meta), events) = with_capture(dispatch_uncaptured(walk, row, surface)).await;
    Dispatched {
        reply,
        meta,
        events,
    }
}

async fn dispatch_uncaptured(walk: &Walk, row: &Row, surface: Surface) -> (String, String) {
    let mut opts = RouterOptions::new();
    opts.disable_fallbacks = row.disable_fallbacks;
    let mut req = request(row);
    let (result, meta) = match surface {
        Surface::Complete => {
            let out = Box::pin(walk.router.complete_with_options(req, opts)).await;
            (out.result.map(drop), out.meta)
        }
        Surface::Stream => {
            req.stream = Some(true);
            let out = Box::pin(walk.router.stream_with_options(req, opts)).await;
            let result = match out.result {
                Ok(stream) => {
                    assert!(stream.collect::<Vec<_>>().await.iter().all(Result::is_ok));
                    Ok(())
                }
                Err(err) => Err(err),
            };
            (result, out.meta)
        }
        Surface::Count => {
            let counted = Box::pin(walk.router.count_tokens_with_meta(req)).await;
            (counted.result.map(drop), counted.meta)
        }
    };
    let meta = format!(
        "{}/{} {}",
        meta.attempt_count,
        meta.fallback_count,
        meta.served_provider.unwrap_or_default()
    );
    (reply(result), meta)
}

/// One field as a row spells it: the reason inside an error or an excerpt
/// stands for the whole value, and a duration for its being a number.
fn shown(name: &str, value: &str) -> String {
    if name == "refused_ms_ago" {
        value.parse::<u64>().expect("a number of milliseconds");
        return format!("{name}=N");
    }
    if matches!(name, "error" | "body_excerpt")
        && let Some(at) = value.find("reason-")
    {
        let reason: String = value[at..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        return format!("{name}~{reason}");
    }
    if name == "error" && value.starts_with("LocallyUnavailable") {
        return format!("{name}~local");
    }
    format!("{name}={value}")
}

fn is_read(event: &CapturedEvent) -> bool {
    event.level <= Level::INFO || event.message == "upstream error"
}

/// Every line at INFO or above, and the egress's own `upstream error` line at
/// any level, as `LEVEL message field=value ...`.
fn lines(events: &[CapturedEvent]) -> Vec<String> {
    events
        .iter()
        .filter(|e| is_read(e))
        .map(|e| {
            let mut line = format!("{} {}", e.level, e.message);
            for (name, value) in &e.fields {
                line.push(' ');
                line.push_str(&shown(name, value));
            }
            line
        })
        .collect()
}

fn assert_no_private_text(row: &str, events: &[CapturedEvent]) {
    for event in events.iter().filter(|e| is_read(e)) {
        for (name, value) in &event.fields {
            assert!(
                !value.contains(PLANTED_KEY) && !value.contains(CLIENT_TEXT),
                "{row}: {name} of {:?} carries private text: {value}",
                event.message
            );
        }
    }
}

/// The egress's own line for a 429 it answered on `call`.
fn egress(provider: &str, call: &str) -> String {
    format!(
        "DEBUG upstream error provider={provider} status=429 context={call} \
         body_excerpt~reason-{provider}-429"
    )
}

fn egress_warn(provider: &str, status: u16) -> String {
    format!(
        "WARN upstream error provider={provider} status={status} context=anthropic \
         body_excerpt~reason-{provider}-{status}"
    )
}

fn auth_failed(provider: &str) -> String {
    format!(
        "WARN upstream auth failed provider={provider} status=401 auth_kind=ApiKey \
         context=anthropic body_excerpt~reason-{provider}-401"
    )
}

fn rested(state_key: &str, cooldown_ms: u64) -> String {
    format!(
        "INFO circuit breaker parked for an upstream reset hint event=breaker_parked \
         state_key={state_key:?} cooldown_ms={cooldown_ms}"
    )
}

/// The walk's WARN for one refused attempt.
fn refused(target: &str) -> String {
    refused_on(target, target, target)
}

fn refused_on(provider: &str, model: &str, state_key: &str) -> String {
    format!(
        "WARN upstream error provider={provider} model={model} state_key={state_key} \
         status=429 error~reason-{provider}-429 refused_ms_ago=N"
    )
}

/// The walk's INFO line for a rate-limited target a later one stood in for.
fn stood_in(provider: &str, model: &str, state_key: &str, attempts: u32) -> String {
    format!(
        "INFO fallback to next provider={provider} model={model} state_key={state_key} \
         status=429 refused_attempts={attempts}"
    )
}

fn walked_on(target: &str, status: u16) -> String {
    format!(
        "WARN fallback to next provider={target} model={target} state_key={target} \
         error~reason-{target}-{status}"
    )
}

/// The exhausted-chain WARN for `target`, whose own error the request returns.
fn exhausted(target: &str, status: u16, class: &str) -> String {
    format!(
        "WARN chain exhausted; no fallback target available; request will fail \
         provider={target} model={target} state_key={target} error~reason-{target}-{status} \
         returned_class={class} returned_status=Some({status}) returned_from=this_attempt"
    )
}

fn summary(retries: u32, attempts: u32, surface: &str) -> String {
    format!(
        "INFO walk summary surface={surface} attempts={attempts} retries={retries} \
         request_caused=0 excluded_endpoint=0 excluded_model=0 excluded_target=0 \
         excluded_probe_run=0 recognizer=none"
    )
}

/// One walk: its chain, the surfaces it reads the same on, and what it shows.
struct Row {
    name: &'static str,
    surfaces: &'static [Surface],
    legs: Vec<Leg>,
    max_attempts: u32,
    disable_fallbacks: bool,
    /// The request carries a system turn inside its messages.
    system_turn: bool,
    reply: &'static str,
    /// `attempts/fallbacks served_provider`.
    meta: &'static str,
    lines: Vec<String>,
}

fn row(
    name: &'static str,
    legs: Vec<Leg>,
    reply: &'static str,
    meta: &'static str,
    lines: Vec<String>,
) -> Row {
    Row {
        name,
        surfaces: MESSAGES,
        legs,
        max_attempts: 1,
        disable_fallbacks: false,
        system_turn: false,
        reply,
        meta,
        lines,
    }
}

const MESSAGE_CALL: &str = "anthropic";
const COUNT_CALL: &str = "anthropic count_tokens";

fn served_rows() -> Vec<Row> {
    let own = |target| egress(target, MESSAGE_CALL);
    vec![
        row(
            "429 then served",
            vec![LIMITED, SERVING],
            "served",
            "2/1 t1",
            vec![own("t0"), stood_in("t0", "t0", "t0", 1)],
        ),
        Row {
            system_turn: true,
            ..row(
                "429 on a body with a system turn, then served",
                vec![LIMITED, SERVING],
                "served",
                "2/1 t1",
                vec![own("t0"), stood_in("t0", "t0", "t0", 1)],
            )
        },
        Row {
            system_turn: true,
            ..row(
                "404 on a body with a system turn, then served",
                vec![leg(&[Fails(404)]), SERVING],
                "served",
                "2/1 t1",
                vec![
                    egress_warn("t0", 404),
                    "WARN anthropic-api 4xx on a body carrying mid-conversation system turns: \
                     the wire role is position-gated (a system turn must precede an \
                     assistant turn or end the array) and model-gated upstream \
                     provider=t0 status=404 system_role_turn_count=1 \
                     has_mid_conversation_system_beta=false"
                        .into(),
                    walked_on("t0", 404),
                ],
            )
        },
        row(
            "two accounts at 429 then served",
            vec![leg_of(Kind::Pool, &[Fails(429)]), SERVING],
            "served",
            "3/2 t1",
            vec![
                own("t0-a"),
                own("t0-b"),
                stood_in("t0-a", "t0", "t0#t0-a", 1),
                stood_in("t0-b", "t0", "t0#t0-b", 1),
            ],
        ),
        row(
            "429 then 503 then served",
            vec![LIMITED, leg(&[Fails(503)]), SERVING],
            "served",
            "3/2 t2",
            vec![
                own("t0"),
                egress_warn("t1", 503),
                walked_on("t1", 503),
                stood_in("t0", "t0", "t0", 1),
            ],
        ),
        row(
            "503 then 429 then served",
            vec![leg(&[Fails(503)]), LIMITED, SERVING],
            "served",
            "3/2 t2",
            vec![
                egress_warn("t0", 503),
                walked_on("t0", 503),
                own("t1"),
                stood_in("t1", "t1", "t1", 1),
            ],
        ),
        row(
            "another error then served",
            vec![leg(&[Fails(503)]), SERVING],
            "served",
            "2/1 t1",
            vec![egress_warn("t0", 503), walked_on("t0", 503)],
        ),
        Row {
            surfaces: &[Surface::Complete],
            max_attempts: 2,
            ..row(
                "429 retried on the same target and served",
                vec![leg(&[Fails(429), Serves]), SERVING],
                "served",
                "2/0 t0",
                vec![own("t0"), refused("t0"), summary(1, 2, "complete")],
            )
        },
        Row {
            surfaces: &[Surface::Complete],
            max_attempts: 2,
            ..row(
                "429 twice on one target, then served by the next",
                vec![LIMITED, SERVING],
                "served",
                "3/1 t1",
                vec![
                    own("t0"),
                    own("t0"),
                    stood_in("t0", "t0", "t0", 2),
                    summary(1, 3, "complete"),
                ],
            )
        },
        Row {
            surfaces: &[Surface::Complete],
            max_attempts: 2,
            ..row(
                "a target stood in for by one that served on its own retry",
                vec![leg(&[LimitedFor(60)]), leg(&[Fails(429), Serves])],
                "served",
                "3/1 t1",
                vec![
                    own("t0"),
                    rested("t0", 60_000),
                    own("t1"),
                    stood_in("t0", "t0", "t0", 1),
                    refused("t1"),
                    summary(1, 3, "complete"),
                ],
            )
        },
        row(
            "a 401 whose refreshed retry drew the 429, then served",
            vec![leg(&[Fails(401), Fails(429)]), SERVING],
            "served",
            "3/1 t1",
            vec![auth_failed("t0"), own("t0"), stood_in("t0", "t0", "t0", 1)],
        ),
    ]
}

fn failed_rows() -> Vec<Row> {
    let own = |target| egress(target, MESSAGE_CALL);
    let terminal = "WARN forwarded-token upstream auth failure surfaced verbatim; bypassing \
                    on_auth_failure refresh and provider fallback status=429 \
                    credential_source=forwarded has_client_session_id=false";
    vec![
        row(
            "429 on every target",
            vec![LIMITED, LIMITED],
            "upstream 429",
            "2/1 t1",
            vec![
                own("t0"),
                own("t1"),
                refused("t0"),
                refused("t1"),
                exhausted("t1", 429, "rate_limited"),
            ],
        ),
        row(
            "429 then a gate refusal ends the walk",
            vec![LIMITED, leg_of(Kind::Resting, &[Serves])],
            "upstream 429",
            "1/1 t1",
            vec![
                own("t0"),
                "WARN gate blocked provider=t1 model=t1 gate_kind=circuit_breaker error~local"
                    .into(),
                refused("t0"),
            ],
        ),
        row(
            "429 then a refresh failure",
            vec![LIMITED, leg_of(Kind::FailsRefresh, &[Fails(401)])],
            "stored login",
            "2/1 t1",
            vec![
                own("t0"),
                auth_failed("t1"),
                refused("t0"),
                "WARN chain exhausted; no fallback target available; request will fail \
                 provider=t1 model=t1 state_key=t1 \
                 error=StoredLogin(\"refresh endpoint unreachable\") \
                 returned_class=auth returned_status=None returned_from=this_attempt"
                    .into(),
            ],
        ),
        row(
            "429 then another error to the client",
            vec![LIMITED, leg(&[Fails(503)])],
            "upstream 503",
            "2/1 t1",
            vec![
                own("t0"),
                egress_warn("t1", 503),
                refused("t0"),
                exhausted("t1", 503, "server_error"),
            ],
        ),
        Row {
            disable_fallbacks: true,
            ..row(
                "disable_fallbacks",
                vec![LIMITED, SERVING],
                "upstream 429",
                "1/0 t0",
                vec![own("t0"), refused("t0")],
            )
        },
        row(
            "a forwarded credential",
            vec![leg_of(Kind::Forwarded, &[Fails(429)]), SERVING],
            "upstream 429",
            "1/0 t0",
            vec![own("t0"), terminal.into(), refused("t0")],
        ),
        Row {
            surfaces: &[Surface::Count],
            ..row(
                "a token count, which does not walk",
                vec![LIMITED, SERVING],
                "upstream 429",
                "1/0 t0",
                vec![egress("t0", COUNT_CALL), refused("t0")],
            )
        },
    ]
}

#[tokio::test]
async fn a_429_is_one_info_line_when_a_later_target_serves_and_a_warn_otherwise() {
    for row in served_rows().iter().chain(&failed_rows()) {
        for &surface in row.surfaces {
            let name = format!("{} ({surface:?})", row.name);
            let walk = walk_over(&row.legs, row.max_attempts).await;

            let out = dispatch(&walk, row, surface).await;

            assert_eq!(lines(&out.events), row.lines, "{name}");
            assert_no_private_text(&name, &out.events);
        }
    }
}

#[tokio::test]
async fn the_reply_the_calls_and_the_breakers_do_not_depend_on_the_log() {
    for row in served_rows().iter().chain(&failed_rows()) {
        for &surface in row.surfaces {
            let name = format!("{} ({surface:?})", row.name);
            let walk = walk_over(&row.legs, row.max_attempts).await;

            let out = dispatch(&walk, row, surface).await;

            assert_eq!(out.reply, row.reply, "{name}");
            assert_eq!(out.meta, row.meta, "{name}");
            let dialed: usize = walk.calls().await.iter().map(|(_, calls)| calls).sum();
            let attempts = row.meta.split('/').next().expect("attempts");
            assert_eq!(dialed.to_string(), attempts, "{name}: upstream calls");
            assert_eq!(walk.breakers(), breakers_after(row.name), "{name}");
        }
    }
}

/// The client leaves while the second target still holds its request: the
/// refused attempt behind it is shown, once, by the walk being dropped.
#[tokio::test]
async fn a_client_gone_during_a_later_attempt_leaves_a_warn_for_the_429() {
    for &surface in MESSAGES {
        let row = row(
            "client gone",
            vec![LIMITED, leg(&[Holds]), SERVING],
            "",
            "",
            vec![],
        );
        let walk = walk_over(&row.legs, row.max_attempts).await;

        let (left, events) = with_capture(async {
            tokio::select! {
                _ = dispatch_uncaptured(&walk, &row, surface) => false,
                () = async {
                    walk.held.notified().await;
                    tokio::time::sleep(HELD_FOR).await;
                } => true,
            }
        })
        .await;

        assert!(left, "{surface:?}: the walk ended before the client left");
        assert_eq!(
            lines(&events),
            [egress("t0", MESSAGE_CALL), refused("t0")],
            "{surface:?}"
        );
        let ago = events.iter().find_map(|e| e.field("refused_ms_ago"));
        let ago: u128 = ago.expect("the field").parse().expect("a number");
        assert!(ago >= HELD_FOR.as_millis(), "{surface:?}: {ago}");
    }
}

/// The background re-check calls the provider without a walk, so the
/// provider's own line is the only one its 429 gets.
#[tokio::test]
async fn a_429_on_the_background_recheck_is_the_providers_warn() {
    let mut walk = walk_over(&[], 1).await;
    let base = walk.origin("p1", &[Fails(429)]).await;
    let router = remote_router(provider("p1", &base, Kind::Plain));
    let key = FieldVerdictKey::new(&lane("m1"), RECHECK_PATH, "anthropic-api").expect("identity");
    router.activate_probe_lane(&key, ProbeValidator::CountTokens);

    let (ran, events) = with_capture(router.run_due_probes()).await;

    assert_eq!(ran, 1);
    assert_eq!(
        lines(&events),
        [
            "WARN upstream error provider=p1 status=429 context=anthropic count_tokens \
          body_excerpt~reason-p1-429"
        ]
    );
}

/// The breakers each row leaves behind, the same on every surface.
fn breakers_after(row: &str) -> &'static str {
    match row {
        "429 then served"
        | "429 on a body with a system turn, then served"
        | "429 twice on one target, then served by the next"
        | "a 401 whose refreshed retry drew the 429, then served" => {
            "t0:Closed/rate_limited t1:Closed/ok"
        }
        "404 on a body with a system turn, then served" => "t0:Closed/none t1:Closed/ok",
        "two accounts at 429 then served" => {
            "t0#t0-a:Closed/rate_limited t0#t0-b:Closed/rate_limited t1:Closed/ok"
        }
        "429 then 503 then served" => "t0:Closed/rate_limited t1:Closed/http_5xx t2:Closed/ok",
        "503 then 429 then served" => "t0:Closed/http_5xx t1:Closed/rate_limited t2:Closed/ok",
        "another error then served" => "t0:Closed/http_5xx t1:Closed/ok",
        "429 retried on the same target and served" => "t0:Closed/ok t1:Closed/none",
        "a target stood in for by one that served on its own retry" => "t0:Open/none t1:Closed/ok",
        "429 on every target" => "t0:Closed/rate_limited t1:Closed/rate_limited",
        "429 then a gate refusal ends the walk" => "t0:Closed/rate_limited t1:Open/none",
        "429 then a refresh failure"
        | "disable_fallbacks"
        | "a token count, which does not walk" => "t0:Closed/rate_limited t1:Closed/none",
        "429 then another error to the client" => "t0:Closed/rate_limited t1:Closed/http_5xx",
        "a forwarded credential" => "t0:Closed/none t1:Closed/none",
        other => panic!("no breakers for {other}"),
    }
}
