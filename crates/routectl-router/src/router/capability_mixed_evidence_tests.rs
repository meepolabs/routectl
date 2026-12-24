//! Mixed-authority evidence on one learned lane, driven through real
//! dispatches: response-evidence detection on the success arm produces the
//! advisory suspicion, and the real rejection matcher on the error arm
//! produces the explicit rejection or the later success. Each scenario reads
//! back the resident entry, the dispatch-path routing decision, the chain
//! filter, and the events that rode out on the dispatch metadata.
//!
//! What is asserted:
//!
//! - an explicit rejection on a lane holding a pending or corroborated live
//!   suspicion takes routing authority, and the resident phase agrees with
//!   the emitted event;
//! - a genuine search success on a lane holding a search suspicion
//!   supersedes the suspicion;
//! - choosing another permitted tool under a general tool force is not
//!   evidence against search;
//! - each detector input (tool choice, reported search, a search the egress
//!   withheld, declared schema keys) yields exactly the observation its
//!   evidence supports.
//!
//! Each case has a twin that starts from an empty lane, so a red row cannot
//! be explained by a fixture that never reaches the gate.

use super::*;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use routectl_core::capability::{
    EvidenceSource, FailurePhase, STRUCTURED_OUTPUT, SignalTier, Verdict, WEB_SEARCH,
};
use routectl_core::{
    Choice, Message, MessageContent, Role, ToolDef, TranslationKey, TranslationReason, Usage,
};
use serde_json::{Value, json};

use crate::capability_detect::ObservationDirection;
use crate::config::Config;
use crate::learned_capability::{LearnedRegistryEntry, RoutingDecision};
use crate::resolved::ResolvedModel;
use crate::router::CapabilityLearnEvent;

/// The kind of provider entry `p1` a script about `capability` runs on: one
/// whose egress sends that capability and whose rejection of it resolves.
fn kind_of(capability: &str) -> &'static str {
    if capability == WEB_SEARCH {
        "anthropic-api"
    } else {
        "openai-compat"
    }
}

/// The learned lane model `m1` resolves to: provider entry `p1`, upstream `wire-1`.
const LANE: &str = "p1#wire-1";

// --- scripted provider -------------------------------------------------

/// One scripted upstream answer.
#[derive(Clone)]
enum Step {
    Serve(Box<ChatResponse>),
    /// A 400 carrying an openai-compat `unsupported_parameter` body that
    /// names `param`.
    RejectParam(&'static str),
    /// The Messages API 400 refusing the request's search tool type.
    RejectSearch,
    /// Serve the reply after reporting, as an egress does, that the hosted
    /// tool of this type was withheld from the body sent upstream.
    ServeWithheld(Box<ChatResponse>, &'static str),
    /// Signal that the attempt reached the upstream, then serve the reply only
    /// once the test releases it.
    Held(Arc<Hold>, Box<ChatResponse>),
}

/// The two signals of a [`Step::Held`] reply. `Notify` keeps a permit, so
/// neither side can miss the other's signal.
#[derive(Default)]
struct Hold {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

/// A provider that answers each complete call with the next scripted step.
struct Scripted {
    steps: parking_lot::Mutex<VecDeque<Step>>,
}

impl Scripted {
    fn arc(steps: Vec<Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: parking_lot::Mutex::new(steps.into_iter().collect()),
        })
    }

    fn remaining(&self) -> usize {
        self.steps.lock().len()
    }
}

fn search_rejection() -> Error {
    let body = json!({
        "type": "error",
        "error": {
            "type": "invalid_request_error",
            "message": "'wire-1' does not support tool types: web_search_20250305. \
                        Did you mean one of bash_20250124, custom?"
        }
    })
    .to_string();
    Error::upstream_full(
        "p1",
        400,
        body,
        None,
        Some("invalid_request_error".into()),
        None,
    )
}

fn param_rejection(param: &str) -> Error {
    let body = json!({
        "error": {
            "type": "invalid_request_error",
            "code": "unsupported_parameter",
            "param": param,
            "message": "Unsupported parameter."
        }
    })
    .to_string();
    Error::upstream_full(
        "p1",
        400,
        body,
        None,
        Some("invalid_request_error".into()),
        Some("unsupported_parameter".into()),
    )
}

#[async_trait::async_trait]
impl Provider for Scripted {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let step = self.steps.lock().pop_front();
        match step {
            Some(Step::Serve(resp)) => Ok(*resp),
            Some(Step::ServeWithheld(resp, tool_type)) => {
                let report = req
                    .routectl_internal
                    .translation_report
                    .as_ref()
                    .expect("the router installs a translation report per attempt");
                let key = TranslationKey::from_tool_type(tool_type).expect("a token tool type");
                report.record(TranslationReason::HostedToolWithheld(key));
                Ok(*resp)
            }
            Some(Step::RejectParam(param)) => Err(param_rejection(param)),
            Some(Step::RejectSearch) => Err(search_rejection()),
            Some(Step::Held(hold, resp)) => {
                hold.entered.notify_one();
                hold.release.notified().await;
                Ok(*resp)
            }
            None => Err(Error::upstream("p1", 500, "script exhausted")),
        }
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
}

/// A provider used only to expand dispatch targets for the chain filter.
struct StubProvider;

#[async_trait::async_trait]
impl Provider for StubProvider {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        unreachable!("filter targets never dispatch")
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        unreachable!("filter targets never dispatch")
    }
}

// --- builders ----------------------------------------------------------

fn router_with(provider: Arc<dyn Provider>, capability: &str) -> Router {
    router_from(
        kind_of(capability),
        "[capability]\nenabled = true\n",
        provider,
        &[("m1", "wire-1")],
    )
}

/// A router over provider entry `p1` with `capability_toml` appended to its
/// config, serving each `(model, upstream)` pair through `provider`.
fn router_from(
    kind: &str,
    capability_toml: &str,
    provider: Arc<dyn Provider>,
    models: &[(&str, &str)],
) -> Router {
    let (format, auth) = if kind == "anthropic-api" {
        ("anthropic-messages", "x-api-key")
    } else {
        ("openai-chat", "bearer")
    };
    let toml_text = format!(
        "[providers.p1]\nformat = \"{format}\"\nbase_url = \"https://example.test/v1\"\n\
         credential = \"literal:k\"\nauth = \"{auth}\"\n{capability_toml}"
    );
    let config: Config = toml::from_str(&toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let resolved: BTreeMap<String, Arc<ResolvedModel>> = models
        .iter()
        .map(|(model, upstream)| {
            let entry = ResolvedModel::new(*model, "p1", provider.clone(), *upstream);
            ((*model).to_string(), Arc::new(entry))
        })
        .collect();
    router.install_resolved_models(resolved);
    router
}

/// A filter target on `p1` serving `upstream` under the nickname `upstream`.
fn target(router: &Router, upstream: &str) -> DispatchTarget {
    let provider: Arc<dyn Provider> = Arc::new(StubProvider);
    let model = ResolvedModel::new(upstream, "p1", provider, upstream);
    router
        .expand_chain_to_targets(vec![Arc::new(model)], None)
        .pop()
        .expect("one target for a non-seat model")
}

fn assistant(content: MessageContent, tool_calls: Option<Vec<Value>>) -> Message {
    Message {
        role: Role::Assistant,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

fn response(message: Message, finish_reason: &str, usage: Option<Usage>) -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            index: 0,
            message,
            finish_reason: Some(finish_reason.into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        usage,
        ..Default::default()
    }
}

/// A clean prose reply: no JSON, no search evidence, no tool call.
fn prose() -> ChatResponse {
    response(
        assistant(MessageContent::Text("a plain answer".into()), None),
        "stop",
        None,
    )
}

/// A clean reply whose usage reports one executed web search.
fn searched() -> ChatResponse {
    let usage = Usage {
        server_tool_use: Some(json!({"web_search_requests": 1})),
        ..Default::default()
    };
    response(
        assistant(MessageContent::Text("found it".into()), None),
        "stop",
        Some(usage),
    )
}

/// A clean reply that called the offered function tool instead of searching.
fn called_function_tool() -> ChatResponse {
    let call = json!({
        "id": "call_1",
        "type": "function",
        "function": {"name": "lookup", "arguments": "{}"}
    });
    response(
        assistant(MessageContent::Null, Some(vec![call])),
        "tool_calls",
        None,
    )
}

fn structured_output_request() -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        provider_extras: Some(json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": { "type": "object", "required": ["name"] }
                }
            }
        })),
        ..Default::default()
    }
}

fn dated_search() -> ToolDef {
    ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"}))
}

/// [`forced_search_request`] over the Responses hosted tool, which an
/// Anthropic-shaped egress leaves out.
fn forced_hosted_search_request() -> ChatRequest {
    ChatRequest {
        tools: Some(vec![ToolDef::Other(json!({"type": "web_search"}))]),
        ..forced_search_request()
    }
}

/// A request forcing a tool call (`any`) over web search alone.
fn forced_search_request() -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![dated_search()]),
        tool_choice: Some(json!({"type": "any"})),
        ..Default::default()
    }
}

/// A request forcing a tool call (`any`) over web search AND a function
/// tool: either is a permitted choice.
fn forced_any_tool_request() -> ChatRequest {
    let function_tool: ToolDef = serde_json::from_value(json!({
        "type": "function",
        "function": {"name": "lookup", "parameters": {"type": "object"}}
    }))
    .expect("a Chat function tool");
    ChatRequest {
        model: "m1".into(),
        messages: vec![].into(),
        tools: Some(vec![dated_search(), function_tool]),
        tool_choice: Some(json!({"type": "any"})),
        ..Default::default()
    }
}

// --- readback ----------------------------------------------------------

/// Resident state on the scenario lane and the dispatch metadata of the
/// final step, collected after the whole script ran.
struct Readback {
    entry: Option<LearnedRegistryEntry>,
    decision: RoutingDecision,
    /// Nicknames left after filtering `[wire-1, wire-2]` for the capability.
    filtered: Vec<String>,
    last_learned: Vec<CapabilityLearnEvent>,
    last_observed: Vec<crate::router::CapabilityObserveEvent>,
    /// Response observations that rode out on every dispatch, in order.
    all_observed: Vec<ObservationDirection>,
}

/// Dispatch `req` once per scripted step through the real complete path and
/// read back the lane's state for `capability`.
async fn run(req: ChatRequest, steps: Vec<Step>, capability: &str) -> Readback {
    let provider = Scripted::arc(steps);
    let router = router_with(provider.clone(), capability);
    run_on(&router, &provider, req, capability).await
}

/// [`run`] on a router the caller built, dispatching once per step left in
/// `provider`'s script.
async fn run_on(
    router: &Router,
    provider: &Scripted,
    req: ChatRequest,
    capability: &str,
) -> Readback {
    let n = provider.remaining();
    let mut last = None;
    let mut all_observed = Vec::new();
    for _ in 0..n {
        let dispatched = router
            .complete_with_options(req.clone(), RouterOptions::default())
            .await;
        all_observed.extend(
            dispatched
                .meta
                .capability_observations
                .iter()
                .map(|e| e.direction),
        );
        last = Some(dispatched);
    }
    assert_eq!(provider.remaining(), 0, "premise: every scripted step ran");
    let last = last.expect("at least one step");
    let (entry, decision, filtered) = lane_state(router, capability);
    Readback {
        entry,
        decision,
        filtered,
        last_learned: last.meta.learned_capabilities,
        last_observed: last.meta.capability_observations,
        all_observed,
    }
}

/// The resident entry on [`LANE`] for `capability`, the dispatch-path routing
/// decision, and the nicknames left after filtering `[wire-1, wire-2]`.
fn lane_state(
    router: &Router,
    capability: &str,
) -> (Option<LearnedRegistryEntry>, RoutingDecision, Vec<String>) {
    let (entry, decision) = lane_reading(router, LANE, capability);
    let filtered = router
        .filter_chain_by_features(
            vec![target(router, "wire-1"), target(router, "wire-2")],
            &[capability.to_string()],
            "alias",
            DispatchSurface::Complete,
            &mut Vec::new(),
        )
        .expect("a learned verdict never empties the chain")
        .iter()
        .map(|t| t.state_key.as_str().to_string())
        .collect();
    (entry, decision, filtered)
}

/// The resident entry on `lane` for `capability` and the dispatch-path
/// routing decision it yields.
fn lane_reading(
    router: &Router,
    lane: &str,
    capability: &str,
) -> (Option<LearnedRegistryEntry>, RoutingDecision) {
    let entry = router
        .learned_capabilities
        .snapshot()
        .into_iter()
        .find(|e| e.state_key == lane && e.feature_key == capability);
    let decision = router.learned_capabilities.acting_negative_for(
        lane,
        capability,
        kind_of(capability),
        Instant::now(),
    );
    (entry, decision)
}

/// The observable outcome of one scenario row, compared whole so a table
/// reports every row rather than stopping at the first.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    /// Learned negatives that rode out on the final dispatch: (phase, tier).
    learned: Vec<(FailurePhase, SignalTier)>,
    /// Response observations that rode out on the final dispatch.
    observed: Vec<ObservationDirection>,
    /// The resident entry: (verdict, phase, tier, source).
    resident: Option<(Verdict, FailurePhase, SignalTier, EvidenceSource)>,
    decision: RoutingDecision,
    filtered: Vec<String>,
}

impl From<Readback> for Outcome {
    fn from(got: Readback) -> Self {
        Self {
            learned: got
                .last_learned
                .iter()
                .map(|e| (e.phase, e.signal_tier))
                .collect(),
            observed: got.last_observed.iter().map(|e| e.direction).collect(),
            resident: got
                .entry
                .map(|e| (e.verdict, e.phase, e.signal_tier, e.source)),
            decision: got.decision,
            filtered: got.filtered,
        }
    }
}

const PRIOR_SUSPICIONS: [(&str, usize); 3] = [
    ("empty lane (control)", 0),
    ("pending suspicion", 1),
    ("corroborated suspicion", 2),
];

const HEAD_KEPT: [&str; 2] = ["wire-1", "wire-2"];
const DEMOTED: [&str; 2] = ["wire-2", "wire-1"];

fn names(order: [&str; 2]) -> Vec<String> {
    order.iter().map(|s| (*s).to_string()).collect()
}

/// Run `final_step` after `prior` prose replies to `req`, once per row of
/// [`PRIOR_SUSPICIONS`], and return (row name, outcome) pairs.
async fn outcomes_after_suspicion(
    req: fn() -> ChatRequest,
    final_step: &Step,
    capability: &str,
) -> Vec<(&'static str, Outcome)> {
    let mut out = Vec::new();
    for (name, prior) in PRIOR_SUSPICIONS {
        let mut steps = vec![Step::Serve(Box::new(prose())); prior];
        steps.push(final_step.clone());
        out.push((name, run(req(), steps, capability).await.into()));
    }
    out
}

/// An explicit F1 rejection with routing authority: the event, the resident
/// entry, and both routing reads agree.
fn explicit_rejection_outcome() -> Outcome {
    Outcome {
        learned: vec![(FailurePhase::F1, SignalTier::SelfIdentifying)],
        observed: vec![],
        resident: Some((
            Verdict::LearnedBroken(FailurePhase::F1),
            FailurePhase::F1,
            SignalTier::SelfIdentifying,
            EvidenceSource::Live,
        )),
        decision: RoutingDecision::RouteAway {
            signal: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
        },
        filtered: names(DEMOTED),
    }
}

// --- explicit rejection after a live suspicion ---------------------------

/// The same explicit `response_format` rejection, after an empty lane, a
/// pending structured-output suspicion, and a corroborated one. The rejection
/// is directly named, so it carries routing authority in every row. The
/// empty-lane row is the control.
#[tokio::test]
async fn explicit_rejection_takes_routing_authority_over_a_live_suspicion() {
    // Arrange
    let reject = Step::RejectParam("response_format");

    // Act
    let got = outcomes_after_suspicion(structured_output_request, &reject, STRUCTURED_OUTPUT).await;

    // Assert
    let want: Vec<(&str, Outcome)> = PRIOR_SUSPICIONS
        .iter()
        .map(|(name, _)| (*name, explicit_rejection_outcome()))
        .collect();
    assert_eq!(got, want);
}

/// Without any rejection, a corroborated live suspicion stays advisory: the
/// resident F3 entry routes nothing and keeps its head slot. The no-rejection
/// twin of the scenario above, through the same producer.
#[tokio::test]
async fn corroborated_suspicion_without_a_rejection_stays_advisory() {
    // Arrange
    let steps = vec![
        Step::Serve(Box::new(prose())),
        Step::Serve(Box::new(prose())),
    ];

    // Act
    let got: Outcome = run(structured_output_request(), steps, STRUCTURED_OUTPUT)
        .await
        .into();

    // Assert
    assert_eq!(
        got,
        Outcome {
            learned: vec![],
            observed: vec![ObservationDirection::SuspectAbsence],
            resident: Some((
                Verdict::LearnedBroken(FailurePhase::F3),
                FailurePhase::F3,
                SignalTier::Inferred,
                EvidenceSource::Live,
            )),
            decision: RoutingDecision::Allow,
            filtered: names(HEAD_KEPT),
        }
    );
}

// --- forced search: suspicion, then genuine success or rejection ----------

/// A forced search that came back without search evidence, followed on the
/// same lane by a reply whose usage counts an executed search. The counted
/// search is stronger than the inferred absence, so it supersedes the
/// suspicion with a verified positive that rides out for the ledger; the
/// empty-lane row is the control that the success alone admits one.
#[tokio::test]
async fn counted_search_success_supersedes_a_search_suspicion() {
    // Arrange
    let success = Step::Serve(Box::new(searched()));

    // Act
    let got = outcomes_after_suspicion(forced_search_request, &success, WEB_SEARCH).await;

    // Assert
    let verified = || Outcome {
        learned: vec![],
        observed: vec![ObservationDirection::Verified],
        resident: Some((
            Verdict::VerifiedWorking,
            FailurePhase::F3,
            SignalTier::SelfIdentifying,
            EvidenceSource::Live,
        )),
        decision: RoutingDecision::Allow,
        filtered: names(HEAD_KEPT),
    };
    let want: Vec<(&str, Outcome)> = PRIOR_SUSPICIONS
        .iter()
        .map(|(name, _)| (*name, verified()))
        .collect();
    assert_eq!(got, want);
}

/// The same search suspicion followed by an explicit rejection naming web
/// search: routing authority, as for structured output.
#[tokio::test]
async fn explicit_search_rejection_takes_routing_authority_over_a_search_suspicion() {
    // Arrange
    let reject = Step::RejectSearch;

    // Act
    let got = outcomes_after_suspicion(forced_search_request, &reject, WEB_SEARCH).await;

    // Assert
    let want: Vec<(&str, Outcome)> = PRIOR_SUSPICIONS
        .iter()
        .map(|(name, _)| (*name, explicit_rejection_outcome()))
        .collect();
    assert_eq!(got, want);
}

// --- legitimate alternative under a general tool force -------------------

/// (name, request, reply, expect a resident suspicion)
type AlternativeRow = (
    &'static str,
    fn() -> ChatRequest,
    fn() -> ChatResponse,
    bool,
);

/// Under `tool_choice = any`, calling another offered tool is a permitted
/// choice, not a missing search: nothing resides and nothing rides out. The
/// twin offers web search alone, where a reply without search evidence is
/// still a suspected absence, so the gate is reached on the same producer.
#[tokio::test]
async fn a_permitted_alternative_tool_is_not_evidence_against_search() {
    let rows: [AlternativeRow; 2] = [
        (
            "function tool chosen among several",
            forced_any_tool_request,
            called_function_tool,
            false,
        ),
        (
            "web search the only tool (control)",
            forced_search_request,
            prose,
            true,
        ),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, req, reply, expect_suspicion) in rows {
        // Arrange: two identical replies, enough to corroborate a suspicion.
        let steps = vec![
            Step::Serve(Box::new(reply())),
            Step::Serve(Box::new(reply())),
        ];

        // Act
        let outcome: Outcome = run(req(), steps, WEB_SEARCH).await.into();

        // Assert (collected): residency and the corroborating event.
        got.push((name, outcome.resident.map(|r| r.0), outcome.observed));
        want.push((
            name,
            expect_suspicion.then_some(Verdict::LearnedBroken(FailurePhase::F3)),
            if expect_suspicion {
                vec![ObservationDirection::SuspectAbsence]
            } else {
                vec![]
            },
        ));
    }
    assert_eq!(got, want);
}

// --- detector inputs: what each kind of evidence supports ------------------

/// A clean reply carrying a recognized web-search result block.
fn search_result_block() -> ChatResponse {
    serde_json::from_value(json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "here"},
                    {"type": "web_search_tool_result", "tool_use_id": "s1", "content": []}
                ]
            },
            "finish_reason": "stop"
        }]
    }))
    .expect("a ChatResponse")
}

/// A clean reply whose whole body is a JSON object carrying `name`.
fn json_with_name() -> ChatResponse {
    response(
        assistant(MessageContent::Text(r#"{"name":"x"}"#.into()), None),
        "stop",
        None,
    )
}

/// A clean reply whose whole body is a JSON object without `name`.
fn json_without_name() -> ChatResponse {
    response(
        assistant(MessageContent::Text(r#"{"other":1}"#.into()), None),
        "stop",
        None,
    )
}

/// Web search and a function tool offered under `auto`.
fn auto_search_request() -> ChatRequest {
    ChatRequest {
        tool_choice: Some(json!("auto")),
        ..forced_any_tool_request()
    }
}

/// Web search and a function tool offered, with web search named as the
/// forced tool.
fn named_search_request() -> ChatRequest {
    ChatRequest {
        tool_choice: Some(json!({"type": "tool", "name": "web_search"})),
        ..forced_any_tool_request()
    }
}

/// A structured-output request whose schema declares no required keys.
fn keyless_schema_request() -> ChatRequest {
    ChatRequest {
        provider_extras: Some(json!({
            "output_config": {
                "format": {"type": "json_schema", "schema": {"type": "object"}}
            }
        })),
        ..structured_output_request()
    }
}

/// What a row's two identical dispatches should leave behind.
#[derive(Clone, Copy)]
enum Expect {
    /// No resident entry and no observation.
    Nothing,
    /// A VerifiedWorking entry; the first reply's verification rides out.
    Verified,
    /// A resident F3 suspicion; the pending first suspicion and the
    /// corroborating one both ride out.
    Suspected,
}

impl Expect {
    fn readback(self) -> (Option<Verdict>, Vec<ObservationDirection>) {
        match self {
            Self::Nothing => (None, vec![]),
            Self::Verified => (
                Some(Verdict::VerifiedWorking),
                vec![ObservationDirection::Verified],
            ),
            Self::Suspected => (
                Some(Verdict::LearnedBroken(FailurePhase::F3)),
                vec![
                    ObservationDirection::SuspectAbsence,
                    ObservationDirection::SuspectAbsence,
                ],
            ),
        }
    }
}

/// (name, request, reply step, capability, expectation)
type DetectorRow = (
    &'static str,
    fn() -> ChatRequest,
    fn() -> Step,
    &'static str,
    Expect,
);

/// Each row sends the same request twice and gets the same reply twice, so a
/// suspicion is corroborated and a verification is admitted on its first
/// reply. Every row that yields nothing shares its request or reply with a row
/// that yields something, so an empty row is the detector's answer and not a
/// fixture that never reaches it: auto with no search pairs with auto with a
/// counted search, the withheld search with the sent one, and the keyless
/// schema with the keyed schema over the same body.
#[tokio::test]
async fn each_detector_input_yields_only_the_evidence_it_supports() {
    let rows: [DetectorRow; 9] = [
        (
            "auto choice, no search",
            auto_search_request,
            || Step::Serve(Box::new(prose())),
            WEB_SEARCH,
            Expect::Nothing,
        ),
        (
            "auto choice, counted search",
            auto_search_request,
            || Step::Serve(Box::new(searched())),
            WEB_SEARCH,
            Expect::Verified,
        ),
        (
            "auto choice, search result block",
            auto_search_request,
            || Step::Serve(Box::new(search_result_block())),
            WEB_SEARCH,
            Expect::Verified,
        ),
        (
            "any over web search alone, search withheld by the egress",
            forced_hosted_search_request,
            || Step::ServeWithheld(Box::new(prose()), "web_search"),
            WEB_SEARCH,
            Expect::Nothing,
        ),
        (
            "any over web search alone, prose reply",
            forced_search_request,
            || Step::Serve(Box::new(prose())),
            WEB_SEARCH,
            Expect::Suspected,
        ),
        (
            "named web search force, function tool called",
            named_search_request,
            || Step::Serve(Box::new(called_function_tool())),
            WEB_SEARCH,
            Expect::Suspected,
        ),
        (
            "parseable JSON, no required keys",
            keyless_schema_request,
            || Step::Serve(Box::new(json_with_name())),
            STRUCTURED_OUTPUT,
            Expect::Nothing,
        ),
        (
            "required key present",
            structured_output_request,
            || Step::Serve(Box::new(json_with_name())),
            STRUCTURED_OUTPUT,
            Expect::Verified,
        ),
        (
            "required key missing",
            structured_output_request,
            || Step::Serve(Box::new(json_without_name())),
            STRUCTURED_OUTPUT,
            Expect::Suspected,
        ),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, req, step, capability, expect) in rows {
        // Arrange
        let steps = vec![step(), step()];

        // Act
        let readback = run(req(), steps, capability).await;

        // Assert (collected)
        got.push((
            name,
            readback.entry.map(|e| e.verdict),
            readback.all_observed,
        ));
        want.push((name, expect.readback().0, expect.readback().1));
    }
    assert_eq!(got, want);
}

#[path = "capability_authority_order_tests.rs"]
mod authority_order;
