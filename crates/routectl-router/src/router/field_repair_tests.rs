//! Behavioral coverage of the reactive L0 field repair through all three
//! dispatch walks: the drop, the shared per-request ceiling, the two-phase
//! settlement, the persistence rows, and every path that must learn nothing.
//!
//! # Why most of the fixture injects a resolution
//!
//! The one grounded row's captured rejection refuses a VALUE, which repairs
//! the attempt and learns nothing. The arms these tests pin -- the commit,
//! the clear, the persistence rows -- need a refused FIELD on that row, so
//! they inject the resolution the way the capability tests plant learned
//! negatives: the arm under test is everything DOWNSTREAM of the parser. The
//! live parser's own path through every walk is pinned without an injection
//! in the included parser fragment.
//!
//! # Why count_tokens is covered here and not by source guards
//!
//! The replay repair could not reach the token-count walk -- its capable
//! seats and the replay classifier's fixture-backed kinds are disjoint -- so
//! that walk's share of the ceiling was pinned by guards over its source.
//! The field repair closes that gap: it acts on the `anthropic-api` lane,
//! which is exactly the lane `seat_can_count_tokens` admits unconditionally,
//! so a repair genuinely fires in the token-count walk and every wiring
//! claim those guards made is now measurable. The N-seat ceiling test below
//! is what makes deleting the arm, or giving each seat its own budget, go
//! RED.

use super::super::PurgeOutcome;
use super::super::Router;
use super::super::repair_budget::REPAIRS_PER_REQUEST;
use super::{ANTHROPIC_API_KIND, OPENAI_UNSUPPORTED_CODE, provisional};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::stream::{self, BoxStream, StreamExt};
use parking_lot::Mutex;
use routectl_core::failure_class::FailureClass;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, ChunkChoice, ChunkDelta, Error, Message,
    MessageContent, Provider, ReasoningConfig, Result, Role, TokenCount,
};
use serde_json::json;

use crate::config::{AliasValue, Config};
use crate::resolved::ResolvedModel;
use crate::router::RouterOptions;
use crate::wire_check_state::WireCheckParams;

/// The qualified dotted path the captured rejection envelope named. The one
/// grounded row in the closed repair table, so it is what a repair can act
/// on; the fixture injects it as the provisional resolution.
pub(super) const REJECTED_PATH: &str = "thinking.enabled.display";

/// The field capability key the grounded path mints.
///
/// MINTED through the namespace owner rather than spelled out: the prefix is
/// permanent and has exactly one compiled spelling, which a lexer-backed scan
/// enforces across every source file -- a literal here would be the second
/// spelling that scan exists to forbid. The PATH half is still spelled
/// literally in `REJECTED_PATH`, so what these tests pin is that the
/// qualified path survives into the key byte for byte; the prefix's own bytes
/// are pinned independently by the namespace owner's tests.
pub(super) fn rejected_key() -> String {
    crate::field_capability::field_capability_key(REJECTED_PATH)
        .expect("the grounded path is a well-formed qualified path")
}

/// The committed anthropic-api display rejection fixture.
const DISPLAY_REJECTION_FIXTURE: &str =
    include_str!("../../tests/fixtures/rejections/anthropic-api/thinking-display-enum.json");

/// The captured display rejection body, read from the committed fixture so
/// the live parser is driven by the bytes the upstream actually sent. Under an
/// injection the injection decides the resolution; without one the parser
/// names the display row and a refused value.
pub(super) fn field_reject_body() -> &'static str {
    static BODY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        let fixture: serde_json::Value =
            serde_json::from_str(DISPLAY_REJECTION_FIXTURE).expect("the fixture is JSON");
        fixture["body"]
            .as_str()
            .expect("the fixture carries its body")
            .to_string()
    });
    &BODY
}

/// Chain length, strictly greater than the ceiling so a per-target budget
/// and the shared per-request budget give DIFFERENT repair counts on one
/// fixture: per-target would permit one repair per leg, the shared ceiling
/// permits `REPAIRS_PER_REQUEST`. At least two above the ceiling: the
/// token-count walk repairs on the first `REPAIRS_PER_REQUEST` seats, stops
/// on the next, and must leave the last seat unvisited.
const CHAIN_TARGETS: usize = 7;

/// The alias every fixture dispatches through. Deliberately NOT a model
/// name: an alias whose own name is also a chain member re-resolves through
/// itself and the walk dies on recursion depth before any repair can fire.
pub(super) const ALIAS: &str = "field-repair-alias";

/// What one mock seat observed. `dispatched` keeps each attempt's request so
/// an assertion reads the BYTES that went upstream rather than inferring the
/// repair from a count.
#[derive(Default)]
struct Observed {
    calls: AtomicUsize,
    repairs: AtomicUsize,
    dispatched: Mutex<Vec<ChatRequest>>,
}

impl Observed {
    /// Record one dispatch, returning whether the attempt carried the field.
    fn record(&self, req: &ChatRequest) -> bool {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let carried = carries_field(req);
        if !carried {
            self.repairs.fetch_add(1, Ordering::SeqCst);
        }
        self.dispatched.lock().push(req.clone());
        carried
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn repairs(&self) -> usize {
        self.repairs.load(Ordering::SeqCst)
    }

    /// Per attempt, in order: whether it still carried the rejected field.
    fn carried_per_attempt(&self) -> Vec<bool> {
        self.dispatched.lock().iter().map(carries_field).collect()
    }

    /// The request of the `idx`-th attempt.
    fn attempt(&self, idx: usize) -> ChatRequest {
        self.dispatched.lock()[idx].clone()
    }
}

/// Whether a request still emits the rejected wire field through EITHER
/// canonical carrier. Both are checked because clearing only one leaves the
/// egress emitting the field from the other -- the drop's whole contract.
pub(super) fn carries_field(req: &ChatRequest) -> bool {
    req.routectl_internal.anthropic_thinking_display.is_some()
        || req.reasoning.as_ref().is_some_and(|r| r.exclude.is_some())
}

/// How a mock answers an attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// Reject every attempt with the field rejection, repaired or not: the
    /// repair count is then bounded by the budget and by nothing else.
    AlwaysRejectField,
    /// Reject the carried variant and SERVE the repaired one -- the shape
    /// that proves the repaired body is the one dispatched, and the only one
    /// that can reach a commit.
    ServeRepaired,
    /// Reject with a status no field rejection can carry, so the repair arm
    /// must decline.
    UnrelatedError,
    /// Reject with a caller-shaped 400 that names no field path, so the
    /// parser localizes nothing from it.
    UnlocalizedBadRequest,
    /// Serve the FIRST attempt outright: the field is accepted, which is the
    /// clear path.
    ServeImmediately,
    /// Reject the carried variant with the field rejection, then answer the
    /// REPAIRED attempt with a capability error.
    ///
    /// This is the only shape that makes the token-count walk visit several
    /// seats while each one attempts a repair: that walk advances on a
    /// CAPABILITY error alone, so a seat whose repaired attempt still 400s
    /// settles the whole walk at seat one and an N-seat ceiling assertion
    /// would be vacuous. Each seat here spends one repair and then hands the
    /// walk on, which is exactly the shape the shared ceiling has to bound.
    RejectThenWalk,
    /// Reject the carried variant with the field rejection, then answer the
    /// REPAIRED attempt with a 503, so the walk falls back having repaired.
    RejectThenUnavailable,
}

struct MockSeat {
    answer: Answer,
    observed: Arc<Observed>,
}

impl MockSeat {
    const fn new(answer: Answer, observed: Arc<Observed>) -> Self {
        Self { answer, observed }
    }

    /// Record the attempt and produce the mock's answer for it.
    fn answer_for(&self, req: &ChatRequest) -> Result<()> {
        let carried = self.observed.record(req);
        match self.answer {
            Answer::AlwaysRejectField => {
                Err(Error::upstream("field-mock", 400, field_reject_body()))
            }
            Answer::RejectThenWalk if carried => {
                Err(Error::upstream("field-mock", 400, field_reject_body()))
            }
            Answer::RejectThenWalk => Err(Error::upstream("field-mock", 501, "cannot count")),
            Answer::RejectThenUnavailable if carried => {
                Err(Error::upstream("field-mock", 400, field_reject_body()))
            }
            Answer::ServeRepaired if carried => {
                Err(Error::upstream("field-mock", 400, field_reject_body()))
            }
            Answer::ServeRepaired | Answer::ServeImmediately => Ok(()),
            Answer::UnrelatedError | Answer::RejectThenUnavailable => Err(Error::upstream(
                "field-mock",
                503,
                r#"{"error":{"type":"api_error","message":"upstream unavailable"}}"#,
            )),
            Answer::UnlocalizedBadRequest => Err(Error::upstream(
                "field-mock",
                400,
                r#"{"error":{"type":"invalid_request_error","message":"malformed request"}}"#,
            )),
        }
    }
}

#[async_trait::async_trait]
impl Provider for MockSeat {
    fn id(&self) -> &'static str {
        "field-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("field-mock", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.answer_for(&req).map(|()| success_response())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.answer_for(&req).map(|()| {
            stream::iter(vec![Ok(content_chunk())]).boxed() as BoxStream<'static, Result<ChatChunk>>
        })
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        // The answer passes through VERBATIM: the repair arm reads THIS
        // error, so a mock that rewrote a field rejection into something
        // else would hide the very rejection under test. Whether the walk
        // advances past this seat is the `Answer`'s business (see
        // `RejectThenWalk`), not this method's.
        self.answer_for(&req).map(|()| TokenCount {
            input_tokens: 7,
            ..Default::default()
        })
    }
}

/// A CONTENT-BEARING chunk. The streaming walk commits on first content, not
/// on stream-open, so a content-free chunk reads as "closed before any
/// content" and the fixture would report a repair failure that is really a
/// mock defect.
fn content_chunk() -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                content: Some("ok".into()),
                ..Default::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..Default::default()
    }
}

pub(super) fn success_response() -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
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
        ..Default::default()
    }
}

/// A request carrying the rejected field through BOTH canonical carriers,
/// plus an active thinking request so the drop can be shown to remove the
/// field WITHOUT disabling the feature. The native carrier names between_tools
/// thinking, which no row rewrites, so the display row is the only grounded row
/// it carries.
pub(super) fn req_on(alias: &str) -> ChatRequest {
    let mut req = ChatRequest {
        model: alias.into(),
        messages: vec![Message {
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        reasoning: Some(ReasoningConfig {
            effort: None,
            max_tokens: Some(2048),
            exclude: Some(true),
            enabled: Some(true),
        }),
        ..Default::default()
    };
    req.routectl_internal.anthropic_thinking_display = Some("updates".into());
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(
        routectl_core::ThinkingObject::from_client(json!({"type": "between_tools"}))
            .expect("an object builds a carrier"),
    );
    req
}

/// Config text for an N-leg `anthropic-api` chain -- the lane this stage
/// acts on AND the lane the token-count walk admits -- each leg on its own
/// provider entry so per-seat gates, breakers and verdict keys are
/// independent. Each leg also has its own non-loopback origin: a rejection
/// no repair takes excludes its whole endpoint for the rest of the request,
/// so legs sharing one origin would end the walk at the first. A loopback
/// base is repaired but never mints (its own tests below, not the default).
pub(super) fn chain_config(alias: &str, seats: usize) -> Config {
    let mut toml_text = String::new();
    let mut chain: Vec<String> = Vec::with_capacity(seats);
    for idx in 0..seats {
        toml_text.push_str(&format!(
            "\n[providers.p{idx}]\nformat = \"anthropic-messages\"\n\
             base_url = \"https://seat{idx}.example.test\"\ncredential = \"literal:k\"\nauth = \"x-api-key\"\n"
        ));
        chain.push(format!("m{idx}"));
    }
    let mut config: Config = toml::from_str(&toml_text).expect("valid test toml");
    // Pinned so the attempt counts these tests assert do not follow the shipped default:
    // no same-target retry of a transient failure, so every extra attempt is a repair.
    config.retry.max_attempts = 1;
    config
        .aliases
        .insert(alias.to_string(), AliasValue::Chain(chain));
    config
}

/// Install `seats` mocks answering `answer` onto `config`'s resolved models.
/// Returns the router plus each seat's observation record and its mock, in
/// chain order.
fn install(
    config: Config,
    seats: usize,
    answer: Answer,
) -> (Router, Vec<Arc<Observed>>, Vec<Arc<MockSeat>>) {
    let mut router = Router::new(Arc::new(config));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    let mut observed: Vec<Arc<Observed>> = Vec::with_capacity(seats);
    let mut mocks: Vec<Arc<MockSeat>> = Vec::with_capacity(seats);
    for idx in 0..seats {
        let seen = Arc::new(Observed::default());
        observed.push(seen.clone());
        let mock = Arc::new(MockSeat::new(answer, seen));
        mocks.push(mock.clone());
        models.insert(
            format!("m{idx}"),
            Arc::new(ResolvedModel::new(
                format!("m{idx}"),
                format!("p{idx}"),
                mock as Arc<dyn Provider>,
                format!("wire-{idx}"),
            )),
        );
    }
    router.install_resolved_models(models);
    (router, observed, mocks)
}

fn chain_of(alias: &str, seats: usize, answer: Answer) -> (Router, Vec<Arc<Observed>>) {
    let (router, observed, _mocks) = install(chain_config(alias, seats), seats, answer);
    (router, observed)
}

/// A one-seat chain, for the settlement and no-learn cases where the
/// interesting property is what ONE target's outcome persists.
fn single_seat(alias: &str, answer: Answer) -> (Router, Arc<Observed>) {
    let (router, mut observed) = chain_of(alias, 1, answer);
    (router, observed.remove(0))
}

/// A grounded Drop row no free token count validates, for the clear tests: a
/// count-validated row's negative is owned by the count re-check and does not
/// lapse at its deadline, so it is never the lapsed verdict a request clears.
const CLEARABLE_PATH: &str = "temperature";

fn clearable_key() -> String {
    crate::field_capability::field_capability_key(CLEARABLE_PATH)
        .expect("the clearable path is a well-formed qualified path")
}

/// [`req_on`], also carrying the clearable row's field.
fn clearable_req_on(alias: &str) -> ChatRequest {
    let mut req = req_on(alias);
    req.temperature = Some(0.5);
    req
}

/// Plant a resident but LAPSED field verdict on the clearable row for
/// `state_key`, through the registry's own carry-over import seam -- never by
/// parsing a rejection envelope, and never by reaching into the verdict
/// lifecycle.
///
/// Lapsed rather than acting on purpose: an ACTING verdict hands out no repair
/// guard (that is the single-flight contract), so the state in which a request
/// re-verifies a field, and can therefore clear it, is exactly the lapsed one.
/// `expires_at` is stamped in the past so the entry is lapsed the instant the
/// dispatch reads it, with no dependence on wall-clock or on the configured
/// decay window.
fn plant_lapsed_verdict(router: &Router, state_key: &str) {
    // Stamped at NOW, which is already lapsed by the time the dispatch reads
    // it: the expiry test is `now >= expires_at`, so an entry whose expiry is
    // the planting instant is lapsed for every later instant. No clock
    // arithmetic, so nothing here depends on how long the process has been up
    // or on the configured decay window.
    let stamped = std::time::Instant::now();
    router
        .learned_capabilities
        .import_entries(vec![crate::learned_capability::ExportedEntry {
            provider_kind: router
                .provider_kind_for_state_key(
                    crate::router::probe_test_support::seat_chain_lane(state_key).as_lane_key(),
                )
                .to_string(),
            state_key: crate::router::probe_test_support::seat_chain_lane(state_key)
                .as_lane_key()
                .to_string(),
            feature_key: clearable_key(),
            verdict: crate::learned_capability::EntryVerdict::Negative,
            signal: routectl_core::capability::SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: stamped,
            last_seen: stamped,
            expires_at: stamped,
            phase: routectl_core::capability::FailurePhase::F1,
            source: routectl_core::capability::EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
            evidence_class: None,
        }]);
}

/// Whether a verdict for `state_key` is resident in the shared registry, read
/// through the registry's own snapshot rather than through the lifecycle -- so
/// "mutated resident state" is a fact about the STORE, not about one key's
/// acting status.
pub(super) fn verdict_resident(router: &Router, state_key: &str) -> bool {
    key_resident(router, state_key, &rejected_key())
}

/// [`verdict_resident`] for the clearable row's key.
fn clearable_resident(router: &Router, state_key: &str) -> bool {
    key_resident(router, state_key, &clearable_key())
}

fn key_resident(router: &Router, state_key: &str, key: &str) -> bool {
    router
        .learned_capability_snapshot()
        .into_iter()
        .any(|entry| {
            entry.state_key
                == crate::router::probe_test_support::seat_chain_lane(state_key).as_lane_key()
                && entry.feature_key == key
        })
}

/// A one-seat `anthropic-api` chain whose provider entry authenticates with a
/// FORWARDED client credential, plus a request carrying a client bearer (a
/// forwarded target with no bearer fails terminally before dispatch).
fn forwarded_seat(answer: Answer) -> (Router, Arc<Observed>, ChatRequest) {
    forwarded_seat_on(chain_config(ALIAS, 1), answer)
}

/// [`forwarded_seat`] answering `ServeRepaired`, with the learned-capability
/// switch at `enabled`.
fn forwarded_seat_learning(enabled: bool) -> (Router, Arc<Observed>, ChatRequest) {
    let mut config = chain_config(ALIAS, 1);
    config.capability.enabled = enabled;
    forwarded_seat_on(config, Answer::ServeRepaired)
}

fn forwarded_seat_on(mut config: Config, answer: Answer) -> (Router, Arc<Observed>, ChatRequest) {
    let entry = config
        .providers
        .remove("p0")
        .expect("the fixture entry exists")
        .with_credential("forwarded")
        .with_auth(crate::config::Auth::Bearer);
    config.providers.insert("p0".to_string(), entry);
    let (router, mut observed, _mocks) = install(config, 1, answer);
    let mut req = req_on(ALIAS);
    req.routectl_internal.forwarded_bearer = Some(routectl_core::ForwardedBearer::new(
        "sk-ant-oat01-FWD".into(),
    ));
    (router, observed.remove(0), req)
}

const LOOPBACK_BASE: &str = "http://127.0.0.1:18080";

/// A one-seat `anthropic-api` chain on a LOOPBACK base URL -- a local hop,
/// whose rejection is repaired for the request at hand and never learned.
fn loopback_seat(answer: Answer) -> (Router, Arc<Observed>) {
    let (router, observed, _) = local_seat_on(LOOPBACK_BASE, true, answer);
    (router, observed)
}

/// [`loopback_seat`] answering `ServeRepaired`, with the learned-capability
/// switch at `enabled`, and the request it is sent.
fn loopback_seat_learning(enabled: bool) -> (Router, Arc<Observed>, ChatRequest) {
    local_seat_on(LOOPBACK_BASE, enabled, Answer::ServeRepaired)
}

fn local_seat_on(
    base_url: &str,
    enabled: bool,
    answer: Answer,
) -> (Router, Arc<Observed>, ChatRequest) {
    let mut config: Config = toml::from_str(&format!(
        "\n[providers.p0]\nformat = \"anthropic-messages\"\nbase_url = \"{base_url}\"\ncredential = \"literal:k\"\nauth = \"x-api-key\"\n",
    ))
    .expect("valid test toml");
    config
        .aliases
        .insert(ALIAS.to_string(), AliasValue::Chain(vec!["m0".to_string()]));
    config.capability.enabled = enabled;
    let (router, mut observed, _mocks) = install(config, 1, answer);
    (router, observed.remove(0), req_on(ALIAS))
}

/// A one-seat `anthropic-api` chain on the BEDROCK MANTLE sub-lane.
///
/// The entry rides the AWS cloud and sets no `base_url`: the factory derives
/// the real endpoint from the region, so the effective egress is Bedrock
/// although the format is the Anthropic one.
#[cfg(feature = "bedrock")]
fn mantle_seat(answer: Answer) -> (Router, Arc<Observed>) {
    let toml_text = r#"
[providers.p0]
format = "anthropic-messages"
cloud = { name = "aws", region = "us-west-2" }
credential = "env://AWS_BEARER_TOKEN_BEDROCK"
auth = "bearer"
"#;
    let mut config: Config = toml::from_str(toml_text).expect("valid test toml");
    config
        .aliases
        .insert(ALIAS.to_string(), AliasValue::Chain(vec!["m0".to_string()]));
    let (router, mut observed, _mocks) = install(config, 1, answer);
    (router, observed.remove(0))
}

fn repairs_observed(observed: &[Arc<Observed>]) -> usize {
    observed.iter().map(|o| o.repairs()).sum()
}

fn calls_observed(observed: &[Arc<Observed>]) -> usize {
    observed.iter().map(|o| o.calls()).sum()
}

/// The fixture's own premise: every leg was actually dispatched, so a
/// ceiling assertion cannot pass vacuously on a walk that stopped early.
fn assert_every_seat_dispatched(observed: &[Arc<Observed>], surface: &str) {
    assert!(
        CHAIN_TARGETS >= usize::from(REPAIRS_PER_REQUEST) + 2,
        "the fixture must offer at least two more repair-eligible seats than the ceiling \
         permits, or a per-seat budget would produce the same count as the shared one",
    );
    for (idx, seen) in observed.iter().enumerate() {
        assert!(
            seen.calls() > 0,
            "{surface}: seat {idx} was never dispatched, so the repair ceiling is not what \
             bounded this walk",
        );
    }
}

// ---------------------------------------------------------------------------
// The repair fires, in all three walks, and the repaired body is dispatched
// ---------------------------------------------------------------------------

#[tokio::test]
async fn complete_drops_the_field_and_serves_the_repaired_request() {
    // Arrange
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    // Act
    let served = router.complete(req_on(ALIAS)).await;

    // Assert -- the repaired attempt is what served, in exactly two touches.
    assert!(
        served.is_ok(),
        "the repaired request must serve: {served:?}"
    );
    assert_eq!(seen.calls(), 2, "one carried attempt plus one repair");
    assert_eq!(
        seen.carried_per_attempt(),
        vec![true, false],
        "the first attempt carried the field and the retry did not: the REPAIRED body is the \
         one dispatched upstream",
    );
}

#[tokio::test]
async fn stream_pre_content_drops_the_field_and_serves_the_repaired_request() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let served = router.stream(req_on(ALIAS)).await;

    assert!(
        served.is_ok(),
        "the repaired stream must open: {:?}\ncarried={:?}",
        served.as_ref().err(),
        seen.carried_per_attempt()
    );
    assert_eq!(seen.calls(), 2, "one carried attempt plus one repair");
    assert_eq!(
        seen.carried_per_attempt(),
        vec![true, false],
        "the repaired body is the one dispatched on the streaming walk too",
    );
}

#[tokio::test]
async fn count_tokens_drops_the_field_and_counts_the_repaired_request() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let counted = router.count_tokens(req_on(ALIAS)).await;

    assert!(
        counted.is_ok(),
        "the repaired count must serve: {counted:?}"
    );
    assert_eq!(seen.calls(), 2, "one carried attempt plus one repair");
    assert_eq!(
        seen.carried_per_attempt(),
        vec![true, false],
        "the repaired body is the one whose COUNT is returned -- a count of the unrepaired \
         body would be a number for a request that was never sent",
    );
}

#[tokio::test]
async fn the_repair_drops_the_rejected_field_only() {
    // The drop's SCOPE, read off the dispatched bytes rather than asserted
    // about the surface: the retried request lost both carriers of the
    // rejected field and KEPT the thinking request itself plus the prompt. A
    // drop that took the whole reasoning block, or rebuilt the messages,
    // would look identical at every call count.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let served = router.complete(req_on(ALIAS)).await;
    assert!(served.is_ok(), "premise: the repair served");

    let carried = seen.attempt(0);
    let repaired = seen.attempt(1);
    assert!(
        carries_field(&carried),
        "premise: the first attempt carried the field, so the comparison below is not vacuous",
    );
    assert!(
        repaired
            .routectl_internal
            .anthropic_thinking_display
            .is_none(),
        "the verbatim carrier is gone from the dispatched body",
    );
    assert_eq!(
        repaired.reasoning.as_ref().and_then(|r| r.exclude),
        None,
        "and so is the canonical boolean the egress would otherwise derive it from",
    );
    assert_eq!(
        repaired.reasoning.as_ref().and_then(|r| r.enabled),
        Some(true),
        "whether thinking was REQUESTED is a different field and must survive, or the repair \
         silently disables the feature it was repairing",
    );
    assert_eq!(
        repaired.reasoning.as_ref().and_then(|r| r.max_tokens),
        Some(2048),
        "the thinking budget survives too",
    );
    assert_eq!(
        serde_json::to_string(&repaired.messages).expect("serializable"),
        serde_json::to_string(&carried.messages).expect("serializable"),
        "the messages are untouched byte for byte: a rebuilt prefix would cost upstream \
         prompt-cache affinity on every repair",
    );
}

// ---------------------------------------------------------------------------
// The shared per-request ceiling, in all three walks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn complete_spends_at_most_the_request_ceiling_across_an_n_target_chain() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, observed) = chain_of(ALIAS, CHAIN_TARGETS, Answer::AlwaysRejectField);

    let result = router.complete(req_on(ALIAS)).await;

    assert!(result.is_err(), "no target serves the repaired variant");
    assert_every_seat_dispatched(&observed, "complete");
    assert_eq!(
        repairs_observed(&observed),
        usize::from(REPAIRS_PER_REQUEST),
        "complete must spend the shared per-request ceiling, not one repair per target",
    );
    assert_eq!(
        calls_observed(&observed),
        CHAIN_TARGETS + usize::from(REPAIRS_PER_REQUEST),
        "one carried attempt per target plus exactly the shared repair allowance",
    );
}

#[tokio::test]
async fn stream_pre_content_spends_at_most_the_request_ceiling_across_an_n_target_chain() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, observed) = chain_of(ALIAS, CHAIN_TARGETS, Answer::AlwaysRejectField);

    let result = router.stream(req_on(ALIAS)).await;

    assert!(result.is_err(), "no target serves the repaired variant");
    assert_every_seat_dispatched(&observed, "stream");
    assert_eq!(
        repairs_observed(&observed),
        usize::from(REPAIRS_PER_REQUEST),
        "stream pre-content must spend the shared per-request ceiling",
    );
}

#[tokio::test]
async fn count_tokens_spends_at_most_the_request_ceiling_across_an_n_seat_walk() {
    // THE test the temporary source guards existed in place of. A repair now
    // genuinely fires in this walk, so deleting its arm reds the repair count
    // and giving each seat its own budget reds the ceiling.
    //
    // `RejectThenWalk`: each seat rejects the carried variant and answers the
    // repaired one with a capability error, which is the ONLY error class this
    // walk advances on. That is what lets several seats each attempt a repair.
    //
    // The two budget shapes are distinguishable here, and the assertions below
    // name both numbers rather than only the repair count:
    //
    // - SHARED (correct): the first `REPAIRS_PER_REQUEST` seats repair and hand
    //   the walk on; the next seat's carried rejection finds the budget spent,
    //   so its 400 is a terminal caller-shaped error and the walk stops there.
    //   One seat more than the ceiling is visited, and the ceiling's worth of
    //   repairs is paid.
    // - PER-SEAT (the defect): every seat repairs and hands the walk on, so
    //   all `CHAIN_TARGETS` are visited and each pays one repair for one
    //   logical count.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, observed) = chain_of(ALIAS, CHAIN_TARGETS, Answer::RejectThenWalk);

    let result = router.count_tokens(req_on(ALIAS)).await;

    assert!(result.is_err(), "no seat serves the count");
    // Premise: the walk really did reach past the ceiling's worth of seats, so
    // the repair count below is bounded by the BUDGET and not by the walk
    // stopping early for some unrelated reason.
    let visited = observed.iter().filter(|seen| seen.calls() > 0).count();
    assert!(
        visited > usize::from(REPAIRS_PER_REQUEST),
        "the walk must visit more seats than the ceiling permits repairs, or the ceiling is \
         not what bounded it; visited {visited}",
    );
    assert_eq!(
        repairs_observed(&observed),
        usize::from(REPAIRS_PER_REQUEST),
        "the token-count walk must draw the SHARED per-request ceiling: a fresh budget per \
         seat would let this {CHAIN_TARGETS}-seat walk pay one repair per seat for one \
         logical count, and deleting the arm would pay none",
    );
    assert_eq!(
        observed[CHAIN_TARGETS - 1].calls(),
        0,
        "the last seat is never reached: once the shared allowance is spent, an unrepaired \
         field rejection is a terminal caller-shaped error. A per-seat budget would repair on \
         every seat and walk all the way here",
    );
}

#[tokio::test]
async fn all_three_walks_agree_on_one_ceiling() {
    // A fresh chain per walk: the ceiling is per REQUEST, so each walk gets
    // the full allowance and the three counts must come out identical. A
    // walk that kept a per-seat budget, or lost its repair position, reads as
    // a different number here -- and one site asserting them together is
    // what keeps a later edit to one walk from silently desyncing the others.
    let _injection = provisional::inject(REJECTED_PATH);
    let (complete_router, complete_seen) =
        chain_of(ALIAS, CHAIN_TARGETS, Answer::AlwaysRejectField);
    let (stream_router, stream_seen) = chain_of(ALIAS, CHAIN_TARGETS, Answer::AlwaysRejectField);
    // count_tokens needs the walking answer to reach past its first seat (see
    // the N-seat test); the ceiling it draws is the same either way.
    let (count_router, count_seen) = chain_of(ALIAS, CHAIN_TARGETS, Answer::RejectThenWalk);

    let _ = complete_router.complete(req_on(ALIAS)).await;
    let _ = stream_router.stream(req_on(ALIAS)).await;
    let _ = count_router.count_tokens(req_on(ALIAS)).await;

    assert_eq!(
        [
            repairs_observed(&complete_seen),
            repairs_observed(&stream_seen),
            repairs_observed(&count_seen),
        ],
        [usize::from(REPAIRS_PER_REQUEST); 3],
        "complete, stream pre-content and count_tokens must share ONE per-request ceiling",
    );
}

// ---------------------------------------------------------------------------
// Settlement: what learns, what clears, and what must learn nothing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_successful_repaired_retry_commits_one_learned_verdict() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, _seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    assert!(dispatched.result.is_ok(), "premise: the repair served");
    assert_eq!(
        dispatched.meta.learned_capabilities.len(),
        1,
        "a confirmed repair persists exactly one verdict",
    );
    let event = &dispatched.meta.learned_capabilities[0];
    assert_eq!(
        event.capability_key,
        rejected_key(),
        "the learned row is keyed on the qualified dotted path, byte for byte",
    );
    assert_eq!(event.value, None, "a drop verdict carries no value");
    assert_eq!(
        event.state_key,
        crate::router::probe_test_support::seat_chain_lane("m0").as_lane_key(),
        "keyed on the repaired target's lane"
    );
    assert!(
        dispatched.meta.cleared_capabilities.is_empty(),
        "a repaired retry commits; it does not also clear",
    );
}

#[tokio::test]
async fn count_tokens_settlements_reach_the_capability_event_sink() {
    // The gap the token-count walk carried: its settlement had no ledger
    // sink, so it deliberately learned nothing. The walk now returns its
    // meta, so a committed verdict rides out as an event row the same way the
    // messages walks' rows do -- a registry mutation whose row went nowhere
    // is exactly the state a warm rebuild resurrects a verdict from.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let counted = router.count_tokens_with_meta(req_on(ALIAS)).await;

    assert!(counted.result.is_ok(), "premise: the repaired count served");
    assert_eq!(seen.calls(), 2, "premise: the walk repaired");
    assert_eq!(
        counted.meta.learned_capabilities.len(),
        1,
        "the token-count walk's committed verdict must ride out as an event row",
    );
    assert_eq!(
        counted.meta.learned_capabilities[0].capability_key,
        rejected_key(),
        "under the same key the messages walks would emit",
    );
}

#[tokio::test]
async fn an_accepted_field_clears_a_resident_verdict_through_the_event_sink() {
    // The other half of the two-phase lifecycle. A resident verdict is
    // PLANTED through the registry's own carry-over import seam -- the way
    // every other capability test plants one -- rather than by minting it
    // through a first dispatch, because a verdict that is still ACTING
    // correctly refuses the repair slot: what a later request re-verifies is a
    // LAPSED verdict, so that is what the fixture has to present.
    //
    // The ROW is the property, not just the in-memory state: a clear that
    // mutated the registry without emitting an event row would leave the
    // ledger holding only the `broken` row, and a warm rebuild would
    // resurrect the verdict this request disproved.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeImmediately);
    plant_lapsed_verdict(&router, "m0");

    let dispatched = router
        .complete_with_options(clearable_req_on(ALIAS), RouterOptions::new())
        .await;

    assert!(dispatched.result.is_ok(), "the accepted request serves");
    assert_eq!(seen.calls(), 1, "the field is accepted, so nothing repairs");
    assert_eq!(
        dispatched.meta.cleared_capabilities.len(),
        1,
        "an accepted field clears the resident verdict and rides the clear out as an event \
         row, so a warm rebuild cannot resurrect it",
    );
    assert_eq!(
        dispatched.meta.cleared_capabilities[0].capability_key,
        clearable_key(),
        "the cleared row names the same key a commit would have written, or the rebuild would \
         remove a different entry than the one that was cleared",
    );
    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "an accepted field learns nothing",
    );
}

#[tokio::test]
async fn count_tokens_clears_a_resident_verdict_through_the_event_sink() {
    // The same clear, on the walk whose settlement previously had no sink at
    // all. Without the returned meta this clear would mutate the shared
    // registry and drop its row, which is precisely the warm-rebuild
    // resurrection this pins against.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeImmediately);
    plant_lapsed_verdict(&router, "m0");

    let counted = router.count_tokens_with_meta(clearable_req_on(ALIAS)).await;

    assert!(counted.result.is_ok(), "the accepted count serves");
    assert_eq!(seen.calls(), 1, "nothing repairs");
    assert_eq!(
        counted.meta.cleared_capabilities.len(),
        1,
        "the token-count walk's clear must reach the capability-event sink",
    );
    assert_eq!(
        counted.meta.cleared_capabilities[0].capability_key,
        clearable_key(),
        "under the same key the messages walks emit",
    );
}

#[tokio::test]
async fn a_repeat_rejection_learns_nothing_and_strands_no_slot() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::AlwaysRejectField);

    let first = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    assert!(
        first.result.is_err(),
        "the repaired variant is rejected too"
    );
    assert_eq!(seen.calls(), 2, "one carried attempt plus one repair");
    assert!(
        first.meta.learned_capabilities.is_empty(),
        "an unconfirmed rejection must persist nothing: a repair that did not fix it is not \
         evidence the field is the problem",
    );

    // The slot must be free: a second request repairs again rather than being
    // refused by a slot the first never released.
    let second = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;
    assert_eq!(
        seen.calls(),
        4,
        "the second request repaired too, so the first settled its single-flight slot",
    );
    assert!(
        second.meta.learned_capabilities.is_empty(),
        "still nothing learned",
    );
}

#[tokio::test]
async fn an_unrelated_error_neither_repairs_nor_learns() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::UnrelatedError);

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    assert!(dispatched.result.is_err(), "the error propagates");
    assert_eq!(
        seen.repairs(),
        0,
        "a class that cannot name a field must not trigger a field drop",
    );
    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "an unrelated fault learns nothing",
    );
    assert!(
        dispatched.meta.field_repairs.is_empty(),
        "and reports no repair",
    );
}

#[tokio::test]
async fn a_request_that_does_not_carry_the_field_performs_no_repair() {
    // The drop's precondition. A rejection naming a field the attempt never
    // sent is not repairable by dropping it, and a request that mutates
    // nothing must not spend budget, claim a slot, or learn.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::AlwaysRejectField);
    let mut bare = req_on(ALIAS);
    bare.routectl_internal.anthropic_thinking_display = None;
    bare.reasoning = Some(ReasoningConfig {
        effort: None,
        max_tokens: Some(2048),
        exclude: None,
        enabled: Some(true),
    });
    assert!(
        !carries_field(&bare),
        "premise: the fixture request really does not carry the field",
    );

    let dispatched = router
        .complete_with_options(bare, RouterOptions::new())
        .await;

    assert!(dispatched.result.is_err());
    assert_eq!(seen.calls(), 1, "one attempt, no repair re-dispatch");
    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "a no-op drop learns nothing",
    );
    assert!(
        dispatched.meta.field_repairs.is_empty(),
        "and claims no repair in the summary",
    );
}

#[tokio::test]
async fn an_unknown_field_path_repairs_nothing_and_learns_nothing() {
    // The closed table's refusal, end to end: a resolution outside the table
    // reaches the arm and the arm declines. The injected path is the LEAF
    // spelling of the grounded row on purpose -- a table matched on a suffix
    // or a leaf name rather than the whole qualified path would accept it.
    let _injection = provisional::inject("thinking.display");
    let (router, seen) = single_seat(ALIAS, Answer::AlwaysRejectField);

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    assert!(dispatched.result.is_err());
    assert_eq!(
        seen.calls(),
        1,
        "a path with no row in the closed table performs no repair",
    );
    assert!(
        dispatched.meta.learned_capabilities.is_empty(),
        "and mints nothing -- an ungrounded path must not create a permanent token",
    );
}

/// The display row with the learned-capability switch at `enabled`: the same
/// seat, request and rejection, so the enabled row proves the disabled row
/// reached the same repair.
async fn display_repair_with_learning(
    enabled: bool,
) -> (Router, Arc<Observed>, crate::router::Dispatched) {
    let mut config = chain_config(ALIAS, 1);
    config.capability.enabled = enabled;
    let (router, mut observed, _mocks) = install(config, 1, Answer::ServeRepaired);
    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;
    (router, observed.remove(0), dispatched)
}

#[tokio::test]
async fn with_learning_on_a_refused_display_is_dropped_served_and_learned() {
    let _injection = provisional::inject(REJECTED_PATH);

    let (router, seen, dispatched) = display_repair_with_learning(true).await;

    assert!(dispatched.result.is_ok(), "the repaired retry serves");
    assert_eq!(seen.carried_per_attempt(), vec![true, false]);
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    assert!(verdict_resident(&router, "m0"));
}

/// Mutation check: restore the early `None` for a disabled switch in
/// `plan_field_carry` -> red (one attempt, the rejection stands).
#[tokio::test]
async fn with_learning_off_a_refused_display_is_dropped_and_served_without_learning() {
    let _injection = provisional::inject(REJECTED_PATH);

    let (router, seen, dispatched) = display_repair_with_learning(false).await;

    assert!(dispatched.result.is_ok(), "the repaired retry serves");
    assert_eq!(
        seen.carried_per_attempt(),
        vec![true, false],
        "sent as asked, then repaired once on the same target",
    );
    let [repair] = dispatched.meta.field_repairs.as_slice() else {
        panic!("exactly one repair record");
    };
    assert!(repair.repair_attempted && repair.repair_succeeded);
    assert!(!repair.learned, "the record claims no learning");
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(dispatched.meta.cleared_capabilities.is_empty());
    assert!(!verdict_resident(&router, "m0"));
    assert!(router.learned_capability_snapshot().is_empty());
}

/// The forwarded-credential refusal holds with learning off: the request is
/// sent once, unmodified, and the rejection stands.
#[tokio::test]
async fn with_learning_off_a_forwarded_target_still_performs_no_field_repair() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen, req) = forwarded_seat_learning(false);

    let dispatched = router
        .complete_with_options(req, RouterOptions::new())
        .await;

    assert_eq!(seen.calls(), 1, "dispatched once, never repaired");
    assert!(carries_field(&seen.attempt(0)), "untouched");
    assert!(dispatched.meta.field_repairs.is_empty());
    assert!(dispatched.result.is_err(), "the rejection stands");
}

/// Send two requests to a local seat and require each to be refused as sent,
/// repaired once and served, with nothing remembered in between or after.
async fn assert_repaired_and_forgotten(
    name: &str,
    (router, seen, req): (Router, Arc<Observed>, ChatRequest),
) {
    for request in 1..=2 {
        let (dispatched, events) = routectl_testkit::with_capture(Box::pin(
            router.complete_with_options(req.clone(), RouterOptions::new()),
        ))
        .await;

        assert!(
            dispatched.result.is_ok(),
            "{name}: request {request} serves"
        );
        assert_eq!(
            seen.carried_per_attempt(),
            [true, false].repeat(request),
            "{name}: request {request} is sent as asked, then repaired once",
        );
        let [repair] = dispatched.meta.field_repairs.as_slice() else {
            panic!("{name}: exactly one repair record");
        };
        assert!(repair.repair_attempted && repair.repair_succeeded, "{name}");
        assert!(!repair.learned, "{name}: the record claims no learning");
        assert!(dispatched.meta.learned_capabilities.is_empty(), "{name}");
        assert!(dispatched.meta.cleared_capabilities.is_empty(), "{name}");
        assert!(
            dispatched.meta.field_preflight.iter().all(|row| !row.acted),
            "{name}: nothing is dropped before sending",
        );
        assert!(router.learned_capability_snapshot().is_empty(), "{name}");
        let warned: Vec<_> = events
            .iter()
            .filter(|event| event.message == "envelope_field_repaired")
            .map(|event| event.field("learned"))
            .collect();
        assert_eq!(warned, [Some("false")], "{name}: one WARN, nothing learned");
        assert!(
            events
                .iter()
                .all(|event| !event.message.starts_with("field_verdict_commit")),
            "{name}: no line reports a verdict",
        );
    }
    let counters = router.field_repair_counters();
    assert_eq!(
        (counters.repair_attempted, counters.repair_succeeded),
        (2, 2),
        "{name}",
    );
    assert_eq!(counters.verdicts_learned, 0, "{name}");
}

/// Every base URL classified as local gets the repair and mints nothing: the
/// loopback spellings, an unspecified address, and a stock hosts-file name.
/// The last two are URLs no provider can be built from; they reach a send only
/// because this fixture installs its seat past the factory.
///
/// Mutation checks: read the lane through `attributable_field_lane` in
/// `plan_field_carry` -> red (one attempt); keep the caller's mode for a local
/// lane there and drop the loopback check in `admit_provisional_as` -> red
/// (the first request learns).
#[tokio::test]
async fn a_local_target_is_repaired_on_every_request_and_mints_nothing() {
    let _injection = provisional::inject(REJECTED_PATH);
    for base_url in [
        LOOPBACK_BASE,
        "http://localhost:18080",
        "http://[::1]:18080",
        "https://0.0.0.0:18080",
        "https://ip6-localhost:18080",
        "https://model.localhost:18080",
        "ftp://model.example.test",
        "not a url",
    ] {
        assert_repaired_and_forgotten(
            base_url,
            local_seat_on(base_url, true, Answer::ServeRepaired),
        )
        .await;
    }
}

#[tokio::test]
async fn with_learning_off_a_loopback_target_is_repaired_and_learns_nothing() {
    let _injection = provisional::inject(REJECTED_PATH);
    assert_repaired_and_forgotten("learning off", loopback_seat_learning(false)).await;
}

/// A loopback target that refuses the repaired request too gets no second
/// repair of the field, and the rejection stands.
#[tokio::test]
async fn a_loopback_target_that_refuses_again_is_retried_once() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = loopback_seat(Answer::AlwaysRejectField);

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    assert_eq!(seen.carried_per_attempt(), vec![true, false]);
    assert!(
        matches!(dispatched.result, Err(Error::Upstream { status: 400, .. })),
        "the rejection stands: {:?}",
        dispatched.result.as_ref().err(),
    );
    let [repair] = dispatched.meta.field_repairs.as_slice() else {
        panic!("exactly one repair record");
    };
    assert!(!repair.repair_succeeded && !repair.learned);
    assert!(router.learned_capability_snapshot().is_empty());
}

/// A one-seat chain on a single provider entry spelled by `provider_toml`
/// (the body of `[providers.p0]`).
fn seat_on(provider_toml: &str, answer: Answer) -> (Router, Arc<Observed>) {
    let mut config: Config =
        toml::from_str(&format!("\n[providers.p0]\n{provider_toml}")).expect("valid test toml");
    config
        .aliases
        .insert(ALIAS.to_string(), AliasValue::Chain(vec!["m0".to_string()]));
    let (router, mut observed, _mocks) = install(config, 1, answer);
    (router, observed.remove(0))
}

/// A seat on a widened kind that answers the carried attempt with that kind's
/// own structured rejection of the grounded field, built as its provider
/// builds one, and serves the repaired retry.
struct WidenedSeat {
    rejection: fn() -> Error,
    observed: Arc<Observed>,
}

impl WidenedSeat {
    fn answer_for(&self, req: &ChatRequest) -> Result<()> {
        if self.observed.record(req) {
            return Err((self.rejection)());
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Provider for WidenedSeat {
    fn id(&self) -> &'static str {
        "widened-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("widened-mock", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.answer_for(&req).map(|()| success_response())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.answer_for(&req).map(|()| {
            stream::iter(vec![Ok(content_chunk())]).boxed() as BoxStream<'static, Result<ChatChunk>>
        })
    }
}

/// A bedrock-runtime `ValidationException` refusing the grounded field: the
/// flat `{"message":...}` body with the lifted discriminator, in the
/// request-validation location-prefix shape the captured canaries carry.
#[cfg(feature = "bedrock")]
fn bedrock_field_rejection() -> Error {
    Error::upstream_with_body(
        "widened-mock",
        400,
        routectl_core::UpstreamBody::new(
            json!({ "message": format!("{REJECTED_PATH}: Extra inputs are not permitted") })
                .to_string(),
        ),
        None,
        Some("ValidationException".to_string()),
        None,
    )
}

/// An openai-compat `{"error":{...}}` envelope refusing the grounded field, as
/// the provider builds one: the unsupported-parameter template naming the same
/// `param`, with the `unsupported_parameter` code the upstream sends and the
/// provider lifts beside `error.type`. That code lifts the class to
/// feature-unsupported, which the repair arm admits on this kind.
fn openai_compat_field_rejection() -> Error {
    openai_compat_rejection(Some(OPENAI_UNSUPPORTED_CODE))
}

/// The same refusal with no `error.code`: the exact template alone localizes
/// the field, and the class stays `BadRequest`.
fn openai_compat_templated_field_rejection() -> Error {
    openai_compat_rejection(None)
}

fn openai_compat_rejection(code: Option<&str>) -> Error {
    let mut error = json!({
        "message": format!(
            "Unsupported parameter: '{REJECTED_PATH}' is not supported with this model."
        ),
        "type": "invalid_request_error",
        "param": REJECTED_PATH,
    });
    if let Some(code) = code {
        error["code"] = json!(code);
    }
    Error::upstream_with_body(
        "widened-mock",
        400,
        routectl_core::UpstreamBody::new(json!({ "error": error }).to_string()),
        None,
        Some("invalid_request_error".to_string()),
        code.map(str::to_string),
    )
}

/// A widened kind, its `[providers.p0]` body, and its own structured rejection
/// of the grounded field.
type WidenedLane = (&'static str, &'static str, fn() -> Error);

const OPENAI_COMPAT_TOML: &str = "format = \"openai-chat\"\nbase_url = \"https://example.test/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n";

/// Each non-anthropic kind field repair acts on, openai-compat in both of the
/// shapes its upstreams refuse a parameter in (coded and template-only).
fn widened_lanes() -> Vec<WidenedLane> {
    #[cfg_attr(not(feature = "bedrock"), allow(unused_mut))]
    let mut lanes: Vec<WidenedLane> = vec![
        (
            "openai-compat",
            OPENAI_COMPAT_TOML,
            openai_compat_field_rejection,
        ),
        (
            "openai-compat",
            OPENAI_COMPAT_TOML,
            openai_compat_templated_field_rejection,
        ),
    ];
    #[cfg(feature = "bedrock")]
    lanes.push((
        "bedrock",
        "format = \"bedrock-invoke\"\ncloud = { name = \"aws\", region = \"us-west-2\" }\ncredential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        bedrock_field_rejection,
    ));
    lanes
}

/// A one-seat chain on `provider_toml` whose seat is a [`WidenedSeat`].
fn widened_seat_on(provider_toml: &str, rejection: fn() -> Error) -> (Router, Arc<Observed>) {
    let mut config: Config =
        toml::from_str(&format!("\n[providers.p0]\n{provider_toml}")).expect("valid test toml");
    config
        .aliases
        .insert(ALIAS.to_string(), AliasValue::Chain(vec!["m0".to_string()]));
    let mut router = Router::new(Arc::new(config));
    let observed = Arc::new(Observed::default());
    let seat: Arc<dyn Provider> = Arc::new(WidenedSeat {
        rejection,
        observed: Arc::clone(&observed),
    });
    router.install_resolved_models(BTreeMap::from([(
        "m0".to_string(),
        Arc::new(ResolvedModel::new("m0", "p0", seat, "wire-0")),
    )]));
    (router, observed)
}

/// No injection: each widened kind's own rejection reaches the live parser
/// through status extraction and that kind's dialect.
///
/// Mutation checks: map either kind to `None` in `Dialect::of_kind` -> that
/// kind's rows red (one attempt, nothing learned); reduce the field-repair
/// class gate to `BadRequest` alone -> the coded openai-compat row reds.
#[tokio::test]
async fn a_widened_lane_repairs_and_learns_the_field_verdict() {
    for (kind, provider_toml, rejection) in widened_lanes() {
        // Arrange
        let (router, seen) = widened_seat_on(provider_toml, rejection);

        // Act
        let dispatched = router
            .complete_with_options(req_on(ALIAS), RouterOptions::new())
            .await;

        // Assert
        assert!(
            dispatched.result.is_ok(),
            "{kind}: the repaired retry serves: {:?}",
            dispatched.result.err()
        );
        assert_eq!(seen.repairs(), 1, "{kind}: exactly one repair");
        assert_eq!(
            seen.carried_per_attempt(),
            vec![true, false],
            "{kind}: the retry went upstream without the field",
        );
        assert_eq!(
            dispatched.meta.learned_capabilities.len(),
            1,
            "{kind}: the confirmed repair persists one verdict",
        );
        let event = &dispatched.meta.learned_capabilities[0];
        assert_eq!(
            event.capability_key,
            rejected_key(),
            "{kind}: the learned key is the qualified path, unreduced",
        );
        assert_eq!(
            event.provider_kind, kind,
            "{kind}: keyed on the lane's kind"
        );
        assert!(
            verdict_resident(&router, "m0"),
            "{kind}: resident after commit"
        );
    }
}

/// Gemini is outside the repair kinds; openai-responses is inside them, but
/// its lane view carries only the effort rows and the output limit row, so a
/// request carrying any other row admits no candidate there either.
#[tokio::test]
async fn a_lane_that_cannot_carry_the_row_performs_no_field_repair() {
    let mut refused: Vec<&str> = Vec::new();
    if cfg!(feature = "openai-responses") {
        refused.push(
            "format = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n",
        );
    }
    if cfg!(feature = "gemini") {
        refused.push("format = \"gemini\"\nbase_url = \"https://generativelanguage.googleapis.com/v1beta\"\ncredential = \"literal:k\"\nauth = \"x-goog-api-key\"\n");
    }
    for provider_toml in refused {
        // Arrange
        let _injection = provisional::inject(REJECTED_PATH);
        let (router, seen) = seat_on(provider_toml, Answer::ServeRepaired);

        // Act
        let dispatched = router
            .complete_with_options(req_on(ALIAS), RouterOptions::new())
            .await;

        // Assert
        assert_eq!(seen.calls(), 1, "{provider_toml}: no repaired retry");
        assert!(
            dispatched.meta.learned_capabilities.is_empty(),
            "{provider_toml}: and no field verdict",
        );
        assert!(
            dispatched.result.is_err(),
            "{provider_toml}: the rejection stands"
        );
    }
}

// ---------------------------------------------------------------------------
// Result-only count_tokens is NON-SETTLING
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_result_only_count_tokens_cannot_mutate_resident_state() {
    // The result-only signature keeps no `DispatchMeta`, so a settlement's
    // event row would be produced and dropped -- a persisted verdict with no
    // ledger record, which is what a warm rebuild resurrects from. It must
    // therefore not settle AT ALL, and this asserts on the STORE rather than on
    // a returned row: with no meta there is no row to inspect, so the registry
    // snapshot is the only place the violation would show.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let counted = router.count_tokens(req_on(ALIAS)).await;

    assert!(counted.is_ok(), "the count still serves");
    assert!(
        !verdict_resident(&router, "m0"),
        "a result-only call must leave the shared learned registry untouched: a verdict \
         persisted here would have no ledger row, and a warm rebuild would never learn it was \
         cleared",
    );
    // It DOES still repair -- the count it returns must describe a body the
    // upstream would accept -- so the inertness above is about SETTLEMENT
    // rather than about the walk doing nothing. That distinction is the whole
    // point: a walk that simply skipped the repair would satisfy the registry
    // assertion while returning a count for a request that was rejected.
    assert_eq!(
        seen.repairs(),
        1,
        "the result-only walk still repairs for the answer it returns",
    );
    assert_eq!(
        seen.carried_per_attempt(),
        vec![true, false],
        "and the repaired body is the one whose count came back",
    );
}

#[tokio::test]
async fn the_result_only_count_tokens_cannot_clear_a_resident_verdict() {
    // The other settlement direction, which is the dangerous one: a clear that
    // removed a resident verdict WITHOUT emitting a cleared row would leave the
    // ledger holding only the `broken` row, so the next warm rebuild would
    // resurrect a verdict this process had already dropped.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, _seen) = single_seat(ALIAS, Answer::ServeImmediately);
    plant_lapsed_verdict(&router, "m0");
    assert!(
        clearable_resident(&router, "m0"),
        "premise: a resident verdict exists to be wrongly cleared",
    );

    let counted = router.count_tokens(clearable_req_on(ALIAS)).await;

    assert!(counted.is_ok(), "the accepted count serves");
    assert!(
        clearable_resident(&router, "m0"),
        "a result-only call must NOT clear a resident verdict: the removal would be invisible \
         to the ledger and the next rebuild would resurrect it",
    );
}

#[tokio::test]
async fn the_with_meta_count_tokens_still_settles_both_directions() {
    // The positive control for the two tests above: the SAME fixtures through
    // the settling entry point do mutate resident state and do produce a
    // rebuild-visible row. Without this, making the walk inert everywhere would
    // satisfy them.
    let _injection = provisional::inject(REJECTED_PATH);

    // Commit direction.
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);
    let counted = router.count_tokens_with_meta(req_on(ALIAS)).await;
    assert!(counted.result.is_ok(), "the repaired count serves");
    assert_eq!(seen.repairs(), 1, "the settling walk does repair");
    assert!(
        verdict_resident(&router, "m0"),
        "and persists the verdict in the shared registry",
    );
    assert_eq!(
        counted.meta.learned_capabilities.len(),
        1,
        "and hands the caller a rebuild-visible learned row",
    );

    // Clear direction.
    let (clearing, _clear_seen) = single_seat(ALIAS, Answer::ServeImmediately);
    plant_lapsed_verdict(&clearing, "m0");
    let cleared = clearing
        .count_tokens_with_meta(clearable_req_on(ALIAS))
        .await;
    assert!(cleared.result.is_ok(), "the accepted count serves");
    assert!(
        !clearable_resident(&clearing, "m0"),
        "the settling walk drops the resident verdict",
    );
    assert_eq!(
        cleared.meta.cleared_capabilities.len(),
        1,
        "and hands the caller a rebuild-visible cleared row, so the two always agree",
    );
}

// ---------------------------------------------------------------------------
// Forwarded-credential targets never repair and never mint
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_forwarded_credential_target_performs_no_field_repair() {
    // A forwarded target authenticates with the CLIENT's own bearer: routectl
    // owns no credential there, and one client's rejection would mint a
    // permanent verdict that steers every other client through that entry.
    // Refused before the body is read, the budget is drawn, or a guard is
    // claimed -- so the request dispatches exactly once, unmodified.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen, req) = forwarded_seat(Answer::ServeRepaired);

    let dispatched = router
        .complete_with_options(req, RouterOptions::new())
        .await;

    assert_eq!(
        seen.calls(),
        1,
        "a forwarded target is dispatched once and never repaired",
    );
    assert!(
        carries_field(&seen.attempt(0)),
        "and its request is untouched: the field is still on the attempt that went upstream",
    );
    assert!(
        !verdict_resident(&router, "m0"),
        "and no verdict is minted for a credential routectl does not own",
    );
    assert!(
        dispatched.meta.field_repairs.is_empty(),
        "and the summary claims no repair",
    );
    assert!(dispatched.result.is_err(), "so the rejection stands");
}

#[tokio::test]
async fn an_own_credential_target_on_the_same_lane_still_repairs() {
    // The positive control that makes the refusal above about the FORWARDED
    // flag rather than about the fixture: the same lane, the same body, the
    // same injected resolution, with routectl's own credential -- and it
    // repairs.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let served = router.complete(req_on(ALIAS)).await;

    assert!(
        served.is_ok(),
        "an own-credential target repairs and serves"
    );
    assert_eq!(seen.repairs(), 1, "exactly one repair");
}

#[tokio::test]
async fn a_loopback_target_is_repaired_and_mints_nothing_on_every_walk() {
    let _injection = provisional::inject(REJECTED_PATH);
    for surface in [
        "complete",
        "stream",
        "count_tokens",
        "count_tokens_result_only",
    ] {
        let (router, seen) = loopback_seat(Answer::ServeRepaired);
        match surface {
            "complete" => {
                let _ = router.complete(req_on(ALIAS)).await;
            }
            "stream" => {
                let _ = router.stream(req_on(ALIAS)).await;
            }
            "count_tokens" => {
                let _ = router.count_tokens_with_meta(req_on(ALIAS)).await;
            }
            _ => {
                let _ = router.count_tokens(req_on(ALIAS)).await;
            }
        }
        assert_eq!(
            seen.carried_per_attempt(),
            vec![true, false],
            "{surface}: sent as asked, then repaired once",
        );
        assert!(
            router.learned_capability_snapshot().is_empty(),
            "{surface}: and nothing may be minted for a local hop",
        );
    }
}

#[tokio::test]
async fn a_remote_target_on_the_same_lane_repairs_on_every_walk() {
    // The remote side of the test above, per walk: the SAME fixture on a REMOTE
    // base URL repairs everywhere, and mints on every walk that can settle.
    let _injection = provisional::inject(REJECTED_PATH);
    for surface in [
        "complete",
        "stream",
        "count_tokens",
        "count_tokens_result_only",
    ] {
        let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);
        match surface {
            "complete" => {
                let _ = router.complete(req_on(ALIAS)).await;
            }
            "stream" => {
                let _ = router.stream(req_on(ALIAS)).await;
            }
            "count_tokens" => {
                let _ = router.count_tokens_with_meta(req_on(ALIAS)).await;
            }
            _ => {
                let _ = router.count_tokens(req_on(ALIAS)).await;
            }
        }
        assert_eq!(seen.repairs(), 1, "{surface}: a remote target repairs");
        assert_eq!(
            verdict_resident(&router, "m0"),
            surface != "count_tokens_result_only",
            "{surface}: a remote target mints unless the walk discards its rows, so the \
             empty registry of a loopback target is about the base URL",
        );
    }
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn a_bedrock_mantle_target_never_repairs_a_row_its_lane_view_omits() {
    // A mantle entry is `kind = "anthropic-api"` and is attributable through
    // the Mantle endpoint its region derives, but its lane view holds only the
    // rows a refusal captured on Mantle grounds, and the direct sibling's rows
    // are not borrowed. The display row is not admitted there, so the reactive
    // plan admits no candidate for it, even an injected rejection naming it
    // has nothing to repair, and nothing is minted.
    let _injection = provisional::inject(REJECTED_PATH);
    for surface in [
        "complete",
        "stream",
        "count_tokens",
        "count_tokens_result_only",
    ] {
        let (router, seen) = mantle_seat(Answer::ServeRepaired);
        match surface {
            "complete" => {
                let _ = router.complete(req_on(ALIAS)).await;
            }
            "stream" => {
                let _ = router.stream(req_on(ALIAS)).await;
            }
            "count_tokens" => {
                let _ = router.count_tokens_with_meta(req_on(ALIAS)).await;
            }
            _ => {
                let _ = router.count_tokens(req_on(ALIAS)).await;
            }
        }
        assert_eq!(
            seen.calls(),
            1,
            "{surface}: a mantle target must be dispatched once and never repaired",
        );
        assert!(
            carries_field(&seen.attempt(0)),
            "{surface}: and its body must be untouched -- the field is still on the attempt \
             that went upstream",
        );
        assert!(
            !verdict_resident(&router, "m0"),
            "{surface}: and nothing may be minted for a row the lane view omits",
        );
    }
}

// ---------------------------------------------------------------------------
// A no-op apply consumes nothing
// ---------------------------------------------------------------------------

#[test]
fn an_apply_that_removes_nothing_charges_no_budget_and_reports_no_repair() {
    // The ordering property: the budget draw lives INSIDE the successful apply
    // branch, so a drop that removes nothing leaves the allowance intact. A
    // draw in the caller's condition chain would charge a request that then
    // fell through to the ordinary error path -- a charge nothing observable
    // can see, which is why it is pinned here on the budget directly.
    //
    // Driven through the real plan: a request that does NOT carry the field is
    // exactly the state where the drop is a no-op. The injection is in scope so
    // the rejection genuinely NAMES the admitted row -- without it `apply_named` would
    // refuse on candidate selection instead, and this test would pass for the
    // wrong reason.
    let _injection = provisional::inject(REJECTED_PATH);
    let router = {
        let (r, _seen) = single_seat(ALIAS, Answer::ServeRepaired);
        r
    };
    let mut bare = req_on(ALIAS);
    bare.routectl_internal.anthropic_thinking_display = None;
    bare.reasoning = None;
    assert!(
        !carries_field(&bare),
        "premise: the request carries no droppable field",
    );

    let carrying = req_on(ALIAS);
    let target = router
        .dispatch_chain_for_request(
            &carrying,
            crate::router::class_observe::DispatchSurface::Complete,
        )
        .expect("the fixture chain resolves")
        .0
        .into_iter()
        .next()
        .expect("one target");
    let mut plan = router
        .plan_field_carry(
            &target,
            &carrying,
            super::FieldSettlementMode::Settling,
            std::time::Instant::now(),
            &[],
        )
        .expect("a carried field admits a plan");

    let mut budget = crate::router::repair_budget::RepairBudget::per_request();
    let mut meta = crate::router::DispatchMeta::for_alias(ALIAS);
    let before = serde_json::to_string(&bare).expect("serializable");

    // Act -- apply against the request that carries nothing.
    let rejection = Error::upstream("p", 400, field_reject_body());
    let named = super::rejected_field(
        router.field_repair_table(),
        &FailureClass::BadRequest,
        &rejection,
        ANTHROPIC_API_KIND,
        super::direct_egress(ANTHROPIC_API_KIND),
        crate::router::learn_engine::SentEffort::Unknown,
    )
    .expect("premise: the rejection names the admitted row");
    let applied = plan.apply_named(
        named,
        crate::router::learn_engine::ThinkingShape::Unknown,
        &mut bare,
        &mut meta,
        &mut budget,
        &rejection,
    );

    // Assert -- no repair, no mutation, no charge.
    assert!(applied.is_none(), "a no-op drop must report no repair");
    assert!(
        plan.repaired_path().is_none(),
        "and the plan records no repaired row, so no settlement can commit one",
    );
    assert_eq!(
        serde_json::to_string(&bare).expect("serializable"),
        before,
        "and must leave the request byte-identical",
    );
    assert!(
        meta.calib_estimated_tokens.is_none(),
        "and must not re-stamp an estimate for a payload it did not change",
    );
    // The allowance is intact: it still funds the full ceiling.
    let spent = (0..=usize::from(REPAIRS_PER_REQUEST))
        .filter(|_| budget.draw())
        .count();
    assert_eq!(
        spent,
        usize::from(REPAIRS_PER_REQUEST),
        "the no-op apply must have charged nothing, so the whole ceiling remains",
    );
}

/// The fail-closed branch of `apply_candidate`, exercised in RELEASE only.
///
/// In debug the same input trips the `debug_assert!`, which is the correct
/// development behavior and is why this is release-gated rather than
/// unconditional. The property under test is the OTHER half: that release
/// behavior does not depend on that assertion being compiled. A build with the
/// assertion stripped must still refuse -- no reported repair, no mutation, no
/// charge -- because a silent absorption here would report a repair the wire
/// never saw, spend the shared allowance on it, and let the caller select the
/// commit settlement.
#[cfg(not(debug_assertions))]
#[test]
fn a_surface_that_removes_nothing_fails_closed_in_release() {
    // Arrange -- a plan whose surface CLAIMS presence and removes nothing. The
    // real surface cannot diverge (its presence check and drop read the same
    // carriers), so the divergence is manufactured to reach the branch at all.
    // That surface has no closed-table row (it reports itself present
    // unconditionally, so a row would make every test request carry it), which
    // is why the EFFECT half is driven directly rather than through the
    // rejection-to-candidate selection.
    let mut plan = super::FieldRepairPlan::divergent_for_tests();
    let mut req = req_on(ALIAS);
    let before = serde_json::to_string(&req).expect("serializable");
    let mut meta = crate::router::DispatchMeta::for_alias(ALIAS);
    let mut budget = crate::router::repair_budget::RepairBudget::per_request();

    // Act
    let applied = plan.apply_sole_candidate_for_tests(
        &mut req,
        &mut meta,
        &mut budget,
        &Error::upstream("p", 400, field_reject_body()),
    );

    // Assert -- refused, and nothing spent or changed on the way out.
    assert!(
        applied.is_none(),
        "a surface that removed nothing must report NO repair in release: reporting one would \
         mark the attempt repaired and select the commit settlement",
    );
    assert_eq!(
        serde_json::to_string(&req).expect("serializable"),
        before,
        "and must leave the request byte-identical",
    );
    assert!(
        meta.calib_estimated_tokens.is_none(),
        "and must not re-stamp an estimate for a payload it did not change",
    );
    let spent = (0..=usize::from(REPAIRS_PER_REQUEST))
        .filter(|_| budget.draw())
        .count();
    assert_eq!(
        spent,
        usize::from(REPAIRS_PER_REQUEST),
        "and must have charged nothing, so the whole shared ceiling remains for a repair that \
         can actually happen",
    );
}

// ---------------------------------------------------------------------------
// Breaker neutrality and the calibration re-stamp
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_repairable_rejection_does_not_debit_the_breaker_in_any_walk() {
    let _injection = provisional::inject(REJECTED_PATH);
    for surface in ["complete", "stream", "count_tokens"] {
        let (router, seen) = single_seat(ALIAS, Answer::AlwaysRejectField);
        match surface {
            "complete" => {
                let _ = router.complete(req_on(ALIAS)).await;
            }
            "stream" => {
                let _ = router.stream(req_on(ALIAS)).await;
            }
            _ => {
                let _ = router.count_tokens(req_on(ALIAS)).await;
            }
        }
        assert_eq!(
            seen.repairs(),
            1,
            "{surface} premise: the repair fired, so the breaker assertion is about a \
             repairable rejection and not about an untouched seat",
        );
        assert_eq!(
            router
                .capacity_snapshot_for("m0", None, std::time::Instant::now())
                .expect("seat state slot exists")
                .circuit,
            crate::runtime_state::CircuitPhase::Closed,
            "{surface}: a repairable 4xx is a caller-shaped envelope fault, not this seat's \
             health signal, so it must never debit the breaker",
        );
    }
}

#[tokio::test]
async fn the_calibration_estimate_is_restamped_from_the_repaired_body() {
    // The estimate is stamped once, before the retry loop, from the request
    // as it stood then. A repair makes the dispatched payload SMALLER, and an
    // uncorrected stamp then describes bytes that were never sent -- which
    // biases the correction factor the window gate depends on.
    let _injection = provisional::inject(REJECTED_PATH);
    for (name, (router, seen)) in [
        ("remote", single_seat(ALIAS, Answer::ServeRepaired)),
        ("loopback", loopback_seat(Answer::ServeRepaired)),
    ] {
        let dispatched = router
            .complete_with_options(req_on(ALIAS), RouterOptions::new())
            .await;

        assert!(
            dispatched.result.is_ok(),
            "{name}: premise: the repair served"
        );
        let stamped = dispatched
            .meta
            .calib_estimated_tokens
            .expect("every dispatched attempt stamps an estimate");
        let estimate_of = |idx| crate::token_estimate::estimate_total_tokens(&seen.attempt(idx));
        assert_ne!(estimate_of(0), estimate_of(1), "{name}: premise");
        assert_eq!(
            stamped,
            estimate_of(1),
            "{name}: the stamped estimate must describe the REPAIRED payload -- the one the \
             upstream will price -- not the pre-repair request",
        );
    }
}

// ---------------------------------------------------------------------------
// The aggregated WARN summary
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_summary_reports_the_repair_and_its_confirmed_outcome() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, _seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    let summary = dispatched
        .meta
        .field_repairs
        .first()
        .expect("a fired repair records a summary");
    assert_eq!(summary.field_path, REJECTED_PATH, "the closed-table path");
    assert!(summary.repair_attempted, "the arm fired");
    assert!(summary.repair_succeeded, "and the repaired retry served");
    assert!(summary.learned, "and the verdict was persisted");
    assert_eq!(
        summary.state_key, "m0",
        "the sanitized state key of the repaired target",
    );
}

#[tokio::test]
async fn the_summary_claims_nothing_learned_when_the_repair_failed() {
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, _seen) = single_seat(ALIAS, Answer::AlwaysRejectField);

    let dispatched = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;

    let summary = dispatched
        .meta
        .field_repairs
        .first()
        .expect("the arm fired, so a summary exists");
    assert!(summary.repair_attempted, "the arm fired");
    assert!(
        !summary.repair_succeeded,
        "the repaired variant was rejected too",
    );
    assert!(
        !summary.learned,
        "a summary must not claim a verdict was persisted on a path that persists nothing",
    );
}

// ---------------------------------------------------------------------------
// The injection seam's own properties
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_injected_resolution_is_visible_inside_a_dispatch() {
    // The property the whole fixture rests on: a thread-local injection set
    // in the test body IS visible inside the dispatch the test drives. If a
    // future runtime change moved the dispatch onto another thread, every
    // behavioral test here would silently stop exercising the repair, and
    // this is what would say so.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    let _ = router.complete(req_on(ALIAS)).await;

    assert_eq!(
        seen.repairs(),
        1,
        "the dispatch observed the injected resolution; a zero here means the injection is \
         not visible on the dispatch's thread and every behavioral test above is vacuous",
    );
}

// ---------------------------------------------------------------------------
// Lifecycle: mint, then a durable purge, then the chain preference stops
// acting -- all in one process, all through the landed protocol.
// ---------------------------------------------------------------------------

/// A two-target chain whose legs answer independently, so a chain-preference
/// assertion can tell "the demoted leg was skipped" from "the demoted leg
/// happened to succeed anyway".
fn two_seat_chain(
    alias: &str,
    first: Answer,
    second: Answer,
) -> (Router, Arc<Observed>, Arc<Observed>) {
    let config = chain_config(alias, 2);
    let mut router = Router::new(Arc::new(config));
    let seen0 = Arc::new(Observed::default());
    let seen1 = Arc::new(Observed::default());
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m0".to_string(),
        Arc::new(ResolvedModel::new(
            "m0",
            "p0",
            Arc::new(MockSeat::new(first, seen0.clone())) as Arc<dyn Provider>,
            "wire-0",
        )),
    );
    models.insert(
        "m1".to_string(),
        Arc::new(ResolvedModel::new(
            "m1",
            "p1",
            Arc::new(MockSeat::new(second, seen1.clone())) as Arc<dyn Provider>,
            "wire-1",
        )),
    );
    router.install_resolved_models(models);
    (router, seen0, seen1)
}

#[tokio::test]
async fn a_durably_purged_field_verdict_stops_tailing_its_target() {
    // Mint through a genuine dispatch on leg `m0`: the field is carried, the
    // carried attempt is rejected, and the repaired retry is served -- the
    // confirmed-repair shape `a_successful_repaired_retry_commits_one_
    // learned_verdict` already pins as the one that commits a verdict. `m1`
    // never rejects, so it is the clean leg every chain-preference assertion
    // below reads against.
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen0, seen1) =
        two_seat_chain(ALIAS, Answer::ServeRepaired, Answer::ServeImmediately);

    let minted = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;
    assert!(minted.result.is_ok(), "premise: the mint's repair served");
    assert_eq!(
        minted.meta.learned_capabilities.len(),
        1,
        "premise: the mint committed exactly one verdict"
    );
    assert_eq!(seen1.calls(), 0, "premise: m0 alone served the mint");
    assert!(
        verdict_resident(&router, "m0"),
        "premise: the minted verdict is resident before the purge"
    );

    // Before the purge: the verdict acts, but its write is not acknowledged
    // durable, so pre-flight does not repair the request for m0 and a request
    // carrying the same field tries the clean leg first.
    let before = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;
    assert!(before.result.is_ok());
    assert_eq!(
        seen1.calls(),
        1,
        "the resident negative tails m0, so m1 is tried first"
    );
    assert_eq!(
        seen0.calls(),
        2,
        "m0 is not attempted again while its negative is acting"
    );

    // Mint -> durable purge: the landed two-phase protocol, not a shortcut
    // removal. The reservation's settlement is exactly what a caller commits
    // durably before finalizing; finalizing without that commit is what the
    // protocol forbids in production, but the commit's own durability is
    // covered where the capability key can be spelled on the wire.
    let capability_key = rejected_key();
    let reserved = match router.reserve_learned_capability_purge(
        &crate::router::probe_test_support::seat_chain_lane("m0"),
        &capability_key,
    ) {
        PurgeOutcome::Reserved(reserved) => reserved,
        other => panic!(
            "premise: a resident entry under a live generation must reserve; got {}",
            match other {
                PurgeOutcome::Absent => "absent",
                PurgeOutcome::SeedLift(_) => "seed lift",
                PurgeOutcome::Busy => "busy",
                PurgeOutcome::Stale => "stale",
                PurgeOutcome::Reserved(_) => unreachable!(),
            }
        ),
    };
    let _settlement = reserved.settlement();
    let removed = router.finalize_learned_capability_purge(reserved);
    assert!(removed, "the purge must report the entry removed");
    assert!(
        !verdict_resident(&router, "m0"),
        "the purged verdict must no longer be resident"
    );

    // After the purge: the SAME chain preference no longer demotes m0 -- no
    // new reorderer, the existing partition simply has nothing acting to
    // read.
    let after = router
        .complete_with_options(req_on(ALIAS), RouterOptions::new())
        .await;
    assert!(after.result.is_ok());
    assert_eq!(
        seen0.calls(),
        4,
        "m0 is tried first again: one carried attempt plus one repair"
    );
    assert_eq!(
        seen1.calls(),
        1,
        "m1 is not reached once m0 is no longer tailed"
    );
}

mod grounded_field_feature_keys_tests {
    use super::super::grounded_field_feature_keys;
    use super::{ALIAS, rejected_key, req_on};

    #[test]
    fn a_request_carrying_the_grounded_surface_yields_its_minted_key() {
        let req = req_on(ALIAS);

        let keys = grounded_field_feature_keys(crate::router::FieldRepairTable::default(), &req);

        assert_eq!(
            keys,
            vec![rejected_key()],
            "the one grounded surface present on the request must mint its closed-table key",
        );
    }

    #[test]
    fn a_request_without_the_surface_yields_no_field_keys() {
        let mut req = req_on(ALIAS);
        req.routectl_internal.anthropic_thinking_display = None;
        req.reasoning = None;

        let keys = grounded_field_feature_keys(crate::router::FieldRepairTable::default(), &req);

        assert!(
            keys.is_empty(),
            "a request carrying neither canonical carrier must derive no field key, \
             preserving current call sites' output when the surface is absent",
        );
    }

    #[test]
    fn only_the_exclude_carrier_still_yields_the_minted_key() {
        let mut req = req_on(ALIAS);
        req.routectl_internal.anthropic_thinking_display = None;

        let keys = grounded_field_feature_keys(crate::router::FieldRepairTable::default(), &req);

        assert_eq!(
            keys,
            vec![rejected_key()],
            "the derived `reasoning.exclude` carrier alone is still a grounded presence",
        );
    }
}

mod probe_value_bound_tests {
    use super::{ALIAS, native_thinking, req_on};
    use crate::probe_scheduler::ProbePayload;
    use routectl_core::ChatRequest;
    use serde_json::json;

    /// Far past any token a closed-table carrier models.
    const OVERSIZED_LEN: usize = 64 * 1024;

    /// A request whose display, thinking type and effort carriers each hold
    /// an oversized client value.
    fn oversized_req() -> ChatRequest {
        let huge = "x".repeat(OVERSIZED_LEN);
        let mut req = req_on(ALIAS);
        req.routectl_internal.anthropic_thinking_display = Some(huge.clone());
        req.routectl_internal.anthropic_thinking = native_thinking(json!({"type": huge}));
        req.provider_extras = Some(json!({"output_config": {"effort": huge}}));
        req
    }

    /// A probe payload is captured only from a row a token count validates
    /// (`recheck_payloads`), and `ProbePayload::new` bounds its value by the
    /// modeled display vocabulary, not by a byte ceiling. So an oversized
    /// carrier reaches a capture only on the count-validated display row, and
    /// the constructor refuses it there: no oversized value is ever retained
    /// by a probe.
    ///
    /// Mutation checks: set `count_tokens_validates: true` in `effort_row!`
    /// -> red (the oversized effort is captured too); drop the vocabulary
    /// check from `ProbePayload::new` -> red (the oversized display value is
    /// accepted).
    #[test]
    fn no_grounded_row_carries_an_oversized_value_into_a_probe_payload() {
        let req = oversized_req();
        let mut oversized_rows = Vec::new();

        for row in super::super::grounded_table() {
            let value = row.surface.value_in(&req);
            if value.as_ref().is_some_and(|v| v.len() >= OVERSIZED_LEN) {
                oversized_rows.push(row.path);
            }
        }
        let captured: Vec<_> =
            super::super::recheck_payloads(crate::router::FieldRepairTable::grounded_only(), &req)
                .collect();

        assert_eq!(
            oversized_rows.len(),
            11,
            "control: the display, three thinking-type and seven effort rows read \
             the oversized carriers: {oversized_rows:?}",
        );
        assert_eq!(
            captured
                .iter()
                .map(|(path, value)| (*path, value.len()))
                .collect::<Vec<_>>(),
            vec![(super::REJECTED_PATH, OVERSIZED_LEN)],
            "only the count-validated display row captures its carrier",
        );
        for (path, value) in captured {
            assert!(
                ProbePayload::new(path, value, &[], &[], false).is_none(),
                "{path}: the constructor refuses an oversized value",
            );
        }
    }
}

mod forced_tool_choice_key_tests {
    use super::super::request_feature_keys;
    use routectl_core::ChatRequest;
    use serde_json::json;

    const FORCED: &str = "forced_tool_choice";

    fn req_with_tool_choice(tool_choice: Option<serde_json::Value>) -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            messages: vec![].into(),
            tool_choice,
            ..Default::default()
        }
    }

    #[test]
    fn every_forcing_shape_yields_the_forced_tool_choice_key() {
        for tc in [
            json!({"type": "any"}),
            json!({"type": "tool", "name": "lookup"}),
            json!("required"),
            json!({"type": "function", "function": {"name": "lookup"}}),
            json!({"any": {}}),
            json!({"tool": {"name": "lookup"}}),
        ] {
            let req = req_with_tool_choice(Some(tc.clone()));

            let keys = request_feature_keys(crate::router::FieldRepairTable::default(), &req);

            assert_eq!(keys, vec![FORCED.to_string()], "tool_choice {tc}");
        }
    }

    #[test]
    fn auto_none_and_absent_tool_choice_yield_no_key() {
        for tc in [
            Some(json!("auto")),
            Some(json!("none")),
            Some(json!({"type": "auto"})),
            Some(json!({"type": "none"})),
            Some(json!({"auto": {}})),
            None,
        ] {
            let req = req_with_tool_choice(tc.clone());

            let keys = request_feature_keys(crate::router::FieldRepairTable::default(), &req);

            assert!(
                keys.is_empty(),
                "tool_choice {tc:?} must derive no key: {keys:?}"
            );
        }
    }

    #[test]
    fn the_forced_key_rides_alongside_the_catalog_keys() {
        // A forced web search derives both its tool-type key and the forced
        // key, once each, after the catalog keys.
        let mut req = req_with_tool_choice(Some(json!({"type": "any"})));
        req.tools = Some(vec![routectl_core::ToolDef::Other(
            json!({"type": "web_search_20250305", "name": "web_search"}),
        )]);

        let keys = request_feature_keys(crate::router::FieldRepairTable::default(), &req);

        assert_eq!(keys, vec!["web_search".to_string(), FORCED.to_string()]);
    }
}

include!("field_repair_parser_tests.rs");
include!("field_repair_tier_tests.rs");
include!("field_repair_rewrite_tests.rs");
include!("field_repair_thinking_type_tests.rs");
include!("field_repair_thinking_disabled_tests.rs");
include!("field_repair_thinking_evidence_tests.rs");
include!("field_repair_value_slot_tests.rs");
include!("field_repair_sampling_param_tests.rs");
include!("field_repair_responses_param_tests.rs");
include!("field_repair_ceiling_tests.rs");
include!("field_repair_ceiling_fill_tests.rs");
include!("field_repair_beta_chain_tests.rs");
include!("field_repair_chain_tests.rs");

include!("field_repair_declare_tests.rs");
include!("field_repair_count_recheck_tests.rs");

/// A Responses client's request asking for a reasoning summary: the ingress
/// carries it as `thinking.display = "summarized"` and keeps the summary in
/// the remainder, with no canonical `exclude`.
fn responses_summary_req(alias: &str) -> ChatRequest {
    let mut req = req_on(alias);
    req.reasoning = Some(ReasoningConfig {
        effort: Some("high".into()),
        ..Default::default()
    });
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::NotCaptured;
    req.routectl_internal.anthropic_thinking_display = Some("summarized".into());
    req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
    req.provider_extras = Some(json!({"reasoning": {"summary": "auto"}}));
    req
}

#[tokio::test]
async fn a_responses_summary_display_the_upstream_refuses_is_dropped_and_the_retry_serves() {
    // Arrange
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    // Act
    let served = router.complete(responses_summary_req(ALIAS)).await;

    // Assert -- the repair reads the carrier the ingress set, drops it, and
    // the request is otherwise unchanged.
    assert!(
        served.is_ok(),
        "the repaired request must serve: {served:?}"
    );
    assert_eq!(seen.carried_per_attempt(), vec![true, false]);
    let repaired = seen.attempt(1);
    assert_eq!(
        repaired
            .reasoning
            .as_ref()
            .and_then(|r| r.effort.as_deref()),
        Some("high")
    );
    assert_eq!(
        repaired.provider_extras,
        Some(json!({"reasoning": {"summary": "auto"}}))
    );
}

/// Every closed-table path, and the effort path its ranked rows fold into,
/// names its capability in plain words rather than echoing the key back. A
/// row added without a label falls through to the spaced key, which still
/// carries the path's dots and fails here.
#[test]
fn every_closed_table_path_has_a_plain_capability_label() {
    // Arrange
    let effort_path = super::FIELD_REPAIRS
        .iter()
        .find_map(|row| match row.surface {
            super::FieldSurface::Effort(level) => row.path.strip_suffix(level),
            _ => None,
        })
        .and_then(|prefix| prefix.strip_suffix('.'))
        .expect("the table has a ranked effort row");
    let paths: Vec<&str> = super::FIELD_REPAIRS
        .iter()
        .map(|row| row.path)
        .chain([effort_path])
        .collect();

    for path in paths {
        let key = crate::field_capability::field_capability_key(path).expect("a qualified path");

        // Act
        let label = crate::capability_label(&key);

        // Assert
        assert!(!label.is_empty(), "{path}");
        assert_ne!(label, key, "{path}");
        assert!(
            !label.contains(['_', ':', '.']),
            "{path} -> {label:?} reads as a key"
        );
        assert!(label.is_ascii(), "{path} -> {label:?}");
    }
}
