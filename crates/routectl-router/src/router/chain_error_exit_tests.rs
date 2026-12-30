//! Which error the client gets when a walk meets a refusal raised before
//! dialing: an error from a target that was dialed is never replaced by it,
//! whichever exit the walk leaves through, and the exhausted-chain WARN names
//! the refusal. Every target sits on its own origin and upstream id, so no
//! failure's exclusion hides a later target.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::BoxStream;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Error, Provider, RefusalReason, Result, TokenCount,
    ToolDef, UpstreamReason,
};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};

use super::super::scripted_provider_test_support::ok_response;
use super::super::{Router, RouterOptions};
use crate::config::{AliasValue, Auth, Config, ProviderEntry, ProviderRuntimePolicy};
use crate::learned_capability::{EntryVerdict, ExportedEntry};
use crate::resolved::ResolvedModel;
use crate::runtime_state::{CREDENTIAL_PARK_BACKSTOP, UnusableCause};

const ALIAS: &str = "chain";
const TIMEOUT_MS: u64 = 200;
const NICKNAMES: [&str; 3] = ["t0", "t1", "t2"];
/// The client's own name for the tool a strip removes: request content.
const CLIENT_TOOL_NAME: &str = "client-tool-name";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Surface {
    Complete,
    Stream,
    Count,
}

pub(super) const MESSAGE_SURFACES: [Surface; 2] = [Surface::Complete, Surface::Stream];

/// One answer of a scripted target.
#[derive(Clone, Copy)]
pub(super) enum Step {
    Fails(fn() -> Error),
    /// Fails, and the target is blocked as the entry says before a second attempt.
    FailsAndBlocks(fn() -> Error, Entry),
    Hangs,
    Serves,
}

/// How a chain entry is configured, which decides whether the router itself
/// refuses the request for it.
#[derive(Clone, Copy)]
pub(super) enum Entry {
    Plain,
    /// A login whose refresh token is refused when a 401 asks for a refresh.
    RefusedLogin,
    /// A login whose renewal, when a 401 asks for one, fails with this error.
    FailedRenewal(fn() -> Error),
    /// A login whose renewal, when a 401 asks for one, gets no answer.
    HangingRenewal,
    /// Its login was already unusable before the request.
    UnusableLogin,
    /// Its login was parked before the request.
    ParkedLogin,
    /// Its breaker was open before the request.
    OpenBreaker,
    /// Admits this many requests a minute.
    Rpm(u32),
    /// Has no provider.
    Providerless,
    /// Needs the client's own credential, which no request here carries.
    Forwarded,
    /// Has learned to strip the one tool the request forces.
    Stripped,
    /// Cannot translate a transcript whose tool calls are not paired.
    #[cfg(feature = "gemini")]
    Gemini,
    /// Answers a replayed reasoning artifact.
    #[cfg(feature = "openai-responses")]
    Responses,
}

/// A chain entry and its answers in call order, the last one repeating.
#[derive(Clone, Copy)]
pub(super) struct Leg {
    pub(super) entry: Entry,
    pub(super) script: &'static [Step],
}

pub(super) const fn dialed(script: &'static [Step]) -> Leg {
    Leg {
        entry: Entry::Plain,
        script,
    }
}

pub(super) const fn refused_by_router(entry: Entry) -> Leg {
    Leg {
        entry,
        script: &[Step::Serves],
    }
}

pub(super) const OUTAGE: Leg = dialed(&[Step::Fails(unavailable)]);
pub(super) const TIMES_OUT: Leg = dialed(&[Step::Hangs]);
pub(super) const SERVES: Leg = dialed(&[Step::Serves]);
/// Refuses the request while building it for its wire.
pub(super) const UNREPRESENTABLE: Leg = dialed(&[Step::Fails(unrepresentable)]);
/// Refuses the request for a reason whose class ends the request.
pub(super) const FIELD_TYPE: Leg = dialed(&[Step::Fails(field_type)]);

fn unavailable() -> Error {
    Error::upstream("scripted", 503, "unavailable")
}

pub(super) fn expired() -> Error {
    Error::upstream("scripted", 401, "token expired")
}

pub(super) fn unrepresentable() -> Error {
    Error::normalize_request("scripted", "no slot", RefusalReason::Unrepresentable)
}

fn field_type() -> Error {
    Error::Validation("wrong type".into(), RefusalReason::FieldType)
}

fn refresh_token_refused() -> Error {
    Error::Credential {
        detail: "refresh token refused".into(),
        reason: UpstreamReason::CredentialInvalid,
        parked_until_ms: None,
    }
}

struct Scripted {
    name: &'static str,
    router: OnceLock<Weak<Router>>,
    script: &'static [Step],
    entry: Entry,
    calls: AtomicUsize,
    renewals: AtomicUsize,
}

impl Scripted {
    async fn answer(&self) -> Result<()> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        match self.script[call.min(self.script.len() - 1)] {
            Step::Fails(make) => Err(make()),
            Step::FailsAndBlocks(make, blocked) => {
                let router = self.router.get().and_then(Weak::upgrade).expect("set");
                block(&router, self.name, blocked);
                Err(make())
            }
            Step::Hangs => std::future::pending().await,
            Step::Serves => Ok(()),
        }
    }
}

#[async_trait]
impl Provider for Scripted {
    fn id(&self) -> &'static str {
        "scripted"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("scripted", "unused"))
    }
    #[cfg(feature = "openai-responses")]
    fn replay_lane(&self) -> routectl_core::ReplayScheme {
        routectl_core::ReplayScheme::Mantle
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        self.answer().await.map(|()| ok_response())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        use futures::stream::StreamExt as _;
        let chunk = super::super::scripted_provider_test_support::content_chunk();
        self.answer()
            .await
            .map(|()| futures::stream::iter([Ok(chunk)]).boxed())
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        self.answer().await.map(|()| TokenCount::default())
    }
    async fn on_auth_failure(&self) -> Result<routectl_core::AuthRecovery> {
        self.renewals.fetch_add(1, Ordering::SeqCst);
        match self.entry {
            Entry::RefusedLogin => Err(refresh_token_refused()),
            Entry::FailedRenewal(make) => Err(make()),
            Entry::HangingRenewal => std::future::pending().await,
            _ => Ok(routectl_core::AuthRecovery::Renewed),
        }
    }
}

/// Block `name` as `entry` says, if it says so.
fn block(router: &Router, name: &str, entry: Entry) {
    assert!(match entry {
        Entry::UnusableLogin => {
            router.mark_credential_unusable_for_tests(name, UnusableCause::Revoked)
        }
        Entry::ParkedLogin => router.park_credential_for_tests(
            name,
            UpstreamReason::CredentialExpired,
            Instant::now() + CREDENTIAL_PARK_BACKSTOP,
        ),
        Entry::OpenBreaker => router.force_open_breaker(name, Duration::from_mins(1)),
        _ => true,
    });
}

fn provider_entry(entry: Entry, idx: usize) -> ProviderEntry {
    let own = || {
        ProviderEntry::anthropic_api("literal:k")
            .with_base_url(format!("https://origin-{idx}.example.test"))
    };
    match entry {
        Entry::Plain
        | Entry::RefusedLogin
        | Entry::FailedRenewal(_)
        | Entry::HangingRenewal
        | Entry::UnusableLogin
        | Entry::ParkedLogin
        | Entry::OpenBreaker
        | Entry::Providerless
        | Entry::Stripped => own(),
        Entry::Rpm(limit) => own().with_runtime(ProviderRuntimePolicy {
            rpm_limit: Some(limit),
            ..Default::default()
        }),
        Entry::Forwarded => own().with_credential("forwarded").with_auth(Auth::Bearer),
        #[cfg(feature = "gemini")]
        Entry::Gemini => entry_from(&format!(
            "format = \"gemini\"\nbase_url = \"https://origin-{idx}.example.test/v1beta\"\n\
             credential = \"literal:k\"\nauth = \"x-goog-api-key\"\n"
        )),
        #[cfg(feature = "openai-responses")]
        Entry::Responses => entry_from(&format!(
            "format = \"openai-responses\"\nbase_url = \"https://origin-{idx}.example.test/v1\"\n\
             credential = \"literal:k\"\nauth = \"bearer\"\n"
        )),
    }
}

#[cfg(any(feature = "gemini", feature = "openai-responses"))]
fn entry_from(text: &str) -> ProviderEntry {
    toml::from_str(text).expect("valid provider entry")
}

/// An acting learned refusal of the advisor tool on `state_key`.
fn advisor_negative(state_key: String) -> ExportedEntry {
    let now = Instant::now();
    ExportedEntry {
        provider_kind: "anthropic-api".into(),
        state_key,
        feature_key: "advisor".into(),
        verdict: EntryVerdict::Negative,
        signal: SignalTier::SelfIdentifying,
        observations: 1,
        first_seen: now,
        last_seen: now,
        expires_at: now + Duration::from_hours(48),
        evidence_class: None,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        in_flight: false,
        consecutive_failed_probes: 0,
    }
}

/// A router walking `legs`, with `max_attempts` calls per target.
fn router_over(legs: &[Leg], max_attempts: u32) -> (Arc<Router>, Vec<Arc<Scripted>>) {
    let mut config = Config::default();
    config.retry.max_attempts = max_attempts;
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    config.retry.request_timeout_ms = Some(TIMEOUT_MS);
    config.retry.stream_first_byte_timeout_ms = Some(TIMEOUT_MS);
    let mut models = BTreeMap::new();
    let mut targets = Vec::new();
    let mut negatives = Vec::new();
    for (idx, leg) in legs.iter().enumerate() {
        let name = NICKNAMES[idx];
        let upstream = format!("anthropic.upstream-{idx}");
        config
            .providers
            .insert(name.into(), provider_entry(leg.entry, idx));
        if matches!(leg.entry, Entry::Stripped) {
            negatives.push(advisor_negative(format!("{name}#{upstream}")));
        }
        let target = Arc::new(Scripted {
            name,
            router: OnceLock::new(),
            script: leg.script,
            entry: leg.entry,
            calls: AtomicUsize::new(0),
            renewals: AtomicUsize::new(0),
        });
        let provider = Arc::clone(&target) as Arc<dyn Provider>;
        models.insert(
            name.to_string(),
            Arc::new(ResolvedModel::new(name, name, provider, upstream)),
        );
        targets.push(target);
    }
    let nicknames = NICKNAMES[..legs.len()].iter().map(|n| (*n).to_string());
    config
        .aliases
        .insert(ALIAS.into(), AliasValue::Chain(nicknames.collect()));
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router.learned_capabilities.import_entries(negatives);
    for (leg, name) in legs.iter().zip(NICKNAMES) {
        block(&router, name, leg.entry);
    }
    if let Some(idx) = legs
        .iter()
        .position(|l| matches!(l.entry, Entry::Providerless))
    {
        router = router.with_providerless_model_for_tests(NICKNAMES[idx]);
    }
    let router = Arc::new(router);
    for target in &targets {
        let _ = target.router.set(Arc::downgrade(&router));
    }
    (router, targets)
}

pub(super) fn plain_request() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        ..Default::default()
    }
}

/// A request that forces the one tool it carries.
pub(super) fn forced_tool_request() -> ChatRequest {
    ChatRequest {
        tools: Some(vec![ToolDef::Other(
            json!({"type": "advisor", "name": CLIENT_TOOL_NAME}),
        )]),
        tool_choice: Some(json!({"type": "tool", "name": CLIENT_TOOL_NAME})),
        ..plain_request()
    }
}

/// A request whose one tool result answers no call.
#[cfg(feature = "gemini")]
fn unpaired_request() -> ChatRequest {
    ChatRequest {
        messages: serde_json::from_value::<Vec<routectl_core::Message>>(json!([
            {"role": "user", "content": "q"},
            {"role": "tool", "tool_call_id": "x", "content": "r"}
        ]))
        .expect("messages")
        .into(),
        ..plain_request()
    }
}

/// What a walk that served nothing left behind.
pub(super) struct Walked {
    pub(super) returned: String,
    pub(super) calls: Vec<usize>,
    pub(super) renewals: Vec<usize>,
    events: Vec<CapturedEvent>,
}

/// The returned error: an upstream status (0 for an expired deadline), the
/// reason of the refusal, or that of the gate refusal and whether it carries
/// a wait.
fn identity(err: &Error) -> String {
    match err {
        Error::Upstream { status, .. } => format!("upstream {status}"),
        Error::UnknownProvider(_) => "refusal unknown-provider".into(),
        Error::NotImplemented(..) => "not implemented".into(),
        Error::LocallyUnavailable {
            reason,
            retry_after,
            ..
        } => {
            let wait = if retry_after.is_some() {
                " with wait"
            } else {
                ""
            };
            format!("gate {}{wait}", reason.as_str())
        }
        other => other.refusal_reason().map_or_else(
            || format!("other {other:?}"),
            |reason| format!("refusal {}", reason.as_str()),
        ),
    }
}

pub(super) async fn walk(
    legs: &[Leg],
    surface: Surface,
    req: ChatRequest,
    max_attempts: u32,
    disable_fallbacks: bool,
) -> Walked {
    let (router, targets) = router_over(legs, max_attempts);
    let mut opts = RouterOptions::new();
    opts.disable_fallbacks = disable_fallbacks;
    let (result, events) = match surface {
        Surface::Complete => {
            let walk = Box::pin(router.complete_with_options(req, opts));
            let (out, events) = with_capture(walk).await;
            (out.result.map(drop), events)
        }
        Surface::Stream => {
            let walk = Box::pin(router.stream_with_options(req, opts));
            let (out, events) = with_capture(walk).await;
            (out.result.map(drop), events)
        }
        Surface::Count => {
            let (out, events) = with_capture(Box::pin(router.count_tokens(req))).await;
            (out.map(drop), events)
        }
    };
    Walked {
        returned: result.map_or_else(|err| identity(&err), |()| "served".into()),
        calls: targets
            .iter()
            .map(|t| t.calls.load(Ordering::SeqCst))
            .collect(),
        renewals: targets
            .iter()
            .map(|t| t.renewals.load(Ordering::SeqCst))
            .collect(),
        events,
    }
}

impl Walked {
    /// Each exhausted-chain WARN as `(provider, returned_from, refusal)`.
    pub(super) fn exhausted(&self) -> Vec<(&str, &str, &str)> {
        self.events
            .iter()
            .filter(|e| e.message.starts_with("chain exhausted"))
            .map(|e| {
                let field = |name| e.field(name).unwrap_or("absent");
                (field("provider"), field("returned_from"), field("refusal"))
            })
            .collect()
    }

    /// Each "fallback to next" WARN as `(provider, error)`.
    pub(super) fn walked_past(&self) -> Vec<(&str, &str)> {
        self.events
            .iter()
            .filter(|e| e.message == "fallback to next")
            .map(|e| {
                let field = |name| e.field(name).unwrap_or("absent");
                (field("provider"), field("error"))
            })
            .collect()
    }

    /// The returned status the exhausted-chain WARN predicts.
    pub(super) fn predicted_status(&self) -> Option<&str> {
        self.exhausted_field("returned_status")
    }

    /// The returned class the exhausted-chain WARN predicts.
    pub(super) fn predicted_class(&self) -> Option<&str> {
        self.exhausted_field("returned_class")
    }

    fn exhausted_field(&self, name: &str) -> Option<&str> {
        self.events
            .iter()
            .find(|e| e.message.starts_with("chain exhausted"))
            .and_then(|e| e.field(name))
    }

    fn logs(&self, text: &str) -> bool {
        self.events
            .iter()
            .any(|e| e.message.contains(text) || e.fields.iter().any(|(_, v)| v.contains(text)))
    }
}

/// A refusal the router raises and walks past: its entry, the request that
/// draws it, and its token.
pub(super) type RouterRefusal = (Entry, fn() -> ChatRequest, &'static str);

pub(super) fn walking_refusals() -> Vec<RouterRefusal> {
    vec![
        (Entry::Providerless, plain_request, "unknown-provider"),
        (Entry::Stripped, forced_tool_request, "unrepresentable"),
        #[cfg(feature = "gemini")]
        (Entry::Gemini, unpaired_request, "tool-pairing"),
    ]
}

// ---------------------------------------------------------------------------
// Refusals the router raises and walks past
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_dialed_error_outranks_a_router_refusal_in_either_order_and_the_warn_names_it() {
    for (entry, request, token) in walking_refusals() {
        for surface in MESSAGE_SURFACES {
            let refusing = refused_by_router(entry);

            let last = walk(&[OUTAGE, refusing], surface, request(), 1, false).await;
            let first = walk(&[refusing, OUTAGE], surface, request(), 1, false).await;

            let case = format!("{surface:?} {token}");
            assert_eq!(last.returned, "upstream 503", "{case} last");
            assert_eq!(last.calls, [1, 0], "{case} last");
            assert_eq!(
                last.exhausted(),
                [("t1", "earlier_attempt", token)],
                "{case} last"
            );
            assert_eq!(last.predicted_status(), Some("Some(503)"), "{case} last");
            assert_eq!(first.returned, "upstream 503", "{case} first");
            assert_eq!(first.calls, [0, 1], "{case} first");
            assert_eq!(
                first.walked_past(),
                [("t0", format!("{token:?}").as_str())],
                "{case} first"
            );
            assert_eq!(
                first.exhausted(),
                [("t1", "this_attempt", token)],
                "{case} first"
            );
        }
    }
}

#[tokio::test]
async fn a_router_refusal_alone_is_returned_and_logged_as_the_exhausted_chain() {
    for (entry, request, token) in walking_refusals() {
        for surface in MESSAGE_SURFACES {
            for (disable_fallbacks, legs) in [
                (false, vec![refused_by_router(entry)]),
                (true, vec![refused_by_router(entry), SERVES]),
            ] {
                let out = walk(&legs, surface, request(), 1, disable_fallbacks).await;

                let case = format!("{surface:?} {token} disable_fallbacks={disable_fallbacks}");
                assert_eq!(out.returned, format!("refusal {token}"), "{case}");
                assert_eq!(out.calls.iter().sum::<usize>(), 0, "{case}");
                assert_eq!(out.exhausted(), [("t0", "this_attempt", token)], "{case}");
                assert_eq!(out.walked_past(), [], "{case}");
            }
        }
    }
}

/// The refusal a rolled-back strip raises quotes the client's tool name.
#[tokio::test]
async fn the_warn_for_a_rolled_back_strip_leaves_out_the_client_tool_name() {
    for surface in MESSAGE_SURFACES {
        let stripped = refused_by_router(Entry::Stripped);

        let out = walk(
            &[OUTAGE, stripped],
            surface,
            forced_tool_request(),
            1,
            false,
        )
        .await;

        assert_eq!(out.exhausted().len(), 1, "{surface:?}: the WARN is there");
        assert!(!out.logs(CLIENT_TOOL_NAME), "{surface:?}");
    }
}

// ---------------------------------------------------------------------------
// Refusals that end the walk
// ---------------------------------------------------------------------------

/// The surface, the entry that ends the walk, and its token.
pub(super) fn ending_refusals() -> Vec<(Surface, Leg, &'static str)> {
    let mut rows: Vec<_> = [Surface::Complete, Surface::Stream, Surface::Count]
        .into_iter()
        .flat_map(|surface| {
            [
                (
                    surface,
                    refused_by_router(Entry::Forwarded),
                    "forwarded-bearer-missing",
                ),
                (surface, FIELD_TYPE, "field-type"),
            ]
        })
        .collect();
    rows.push((
        Surface::Count,
        refused_by_router(Entry::Providerless),
        "unknown-provider",
    ));
    rows.push((Surface::Count, UNREPRESENTABLE, "unrepresentable"));
    rows
}

#[tokio::test(start_paused = true)]
async fn a_refusal_that_ends_the_walk_returns_the_earlier_dialed_error() {
    for (surface, ending, token) in ending_refusals() {
        // A token count ends on a dialed 503; its timeout walks on.
        let earlier: &[(Leg, &str, &str)] = if surface == Surface::Count {
            &[(TIMES_OUT, "upstream 0", "Some(0)")]
        } else {
            &[
                (TIMES_OUT, "upstream 0", "Some(0)"),
                (OUTAGE, "upstream 503", "Some(503)"),
            ]
        };
        for (first, expected, status) in earlier {
            let out = walk(
                &[*first, ending, SERVES],
                surface,
                plain_request(),
                1,
                false,
            )
            .await;

            let case = format!("{surface:?} {token} after {expected}");
            assert_eq!(out.returned, *expected, "{case}");
            assert_eq!(
                (out.calls[0], out.calls[2]),
                (1, 0),
                "{case}: the walk ends"
            );
            assert_eq!(
                out.exhausted(),
                [("t1", "earlier_attempt", token)],
                "{case}"
            );
            assert_eq!(out.predicted_status(), Some(*status), "{case}");
        }
    }
}

#[tokio::test]
async fn a_refusal_that_ends_the_walk_is_returned_when_nothing_was_dialed() {
    for (surface, ending, token) in ending_refusals() {
        let out = walk(&[ending, SERVES], surface, plain_request(), 1, false).await;

        let case = format!("{surface:?} {token}");
        assert_eq!(out.returned, format!("refusal {token}"), "{case}");
        assert_eq!(out.calls[1], 0, "{case}: the walk ends");
    }
}

/// A dialed failure of no known class ends the request with its own error,
/// whatever an earlier target answered: no ranking applies.
#[tokio::test]
async fn a_dialed_failure_that_ends_the_walk_is_returned_over_an_earlier_error() {
    const UNCLASSED: Leg = dialed(&[Step::Fails(|| Error::upstream("scripted", 302, "moved"))]);
    for surface in MESSAGE_SURFACES {
        let legs = [OUTAGE, UNCLASSED, SERVES];

        let out = walk(&legs, surface, plain_request(), 1, false).await;

        assert_eq!(out.returned, "upstream 302", "{surface:?}");
        assert_eq!(out.calls, [1, 1, 0], "{surface:?}");
    }
}

/// A refused reply takes one call and moves on, on every surface, unless the
/// caller asked for no fallback.
#[tokio::test]
async fn a_refused_reply_walks_to_the_next_target_after_one_call() {
    const REFUSED: Leg = dialed(&[Step::Fails(|| {
        Error::normalize_response("scripted", routectl_core::ReplyDefect::at("a.b", "missing"))
    })]);
    for surface in [Surface::Complete, Surface::Stream, Surface::Count] {
        let out = walk(&[REFUSED, SERVES], surface, plain_request(), 3, false).await;

        assert_eq!(out.returned, "served", "{surface:?}");
        assert_eq!(out.calls, [1, 1], "{surface:?}");
        assert_eq!(
            out.walked_past(),
            [("t0", r#"NormalizeResponse("scripted", "a.b: missing")"#)],
            "{surface:?}"
        );
    }
    for surface in MESSAGE_SURFACES {
        let out = walk(&[REFUSED, SERVES], surface, plain_request(), 3, true).await;

        assert!(out.returned.contains("NormalizeResponse"), "{surface:?}");
        assert_eq!(out.calls, [1, 0], "{surface:?}: no fallback asked for");
    }
}

// ---------------------------------------------------------------------------
// A second attempt on the same target
// ---------------------------------------------------------------------------

#[cfg(feature = "openai-responses")]
fn replay_rejected() -> Error {
    Error::upstream(
        "scripted",
        400,
        r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#,
    )
}

/// A request replaying one reasoning artifact.
#[cfg(feature = "openai-responses")]
fn replay_request() -> ChatRequest {
    let mut message: routectl_core::Message =
        serde_json::from_value(json!({"role": "assistant", "content": "prior answer"}))
            .expect("message");
    message.reasoning_details = vec![routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Encrypted,
        id: Some("rs_1".into()),
        format: Some(routectl_core::CODEX_OAUTH.to_string()),
        index: None,
        payload: json!({"encrypted_content": "opaque"}),
    }];
    ChatRequest {
        messages: vec![message].into(),
        ..plain_request()
    }
}

/// `(name, target, request, returned error, its status, returned_from)`.
type HeldRow = (
    &'static str,
    Leg,
    fn() -> ChatRequest,
    &'static str,
    &'static str,
    &'static str,
);

fn held_rows() -> Vec<HeldRow> {
    vec![
        (
            "refreshed 401 then refusal",
            dialed(&[Step::Fails(expired), Step::Fails(unrepresentable)]),
            plain_request,
            "upstream 401",
            "Some(401)",
            "earlier_attempt",
        ),
        (
            "refreshed 401 then dialed 503",
            dialed(&[Step::Fails(expired), Step::Fails(unavailable)]),
            plain_request,
            "upstream 503",
            "Some(503)",
            "this_attempt",
        ),
        #[cfg(feature = "openai-responses")]
        (
            "repaired 400 then refusal",
            Leg {
                entry: Entry::Responses,
                script: &[Step::Fails(replay_rejected), Step::Fails(unrepresentable)],
            },
            replay_request,
            "upstream 400",
            "Some(400)",
            "earlier_attempt",
        ),
        #[cfg(feature = "openai-responses")]
        (
            "repaired 400 then dialed 503",
            Leg {
                entry: Entry::Responses,
                script: &[Step::Fails(replay_rejected), Step::Fails(unavailable)],
            },
            replay_request,
            "upstream 503",
            "Some(503)",
            "this_attempt",
        ),
    ]
}

#[tokio::test]
async fn an_error_held_across_a_recovery_is_replaced_only_by_a_dialed_second_attempt() {
    for (name, leg, request, returned, status, from) in held_rows() {
        for surface in MESSAGE_SURFACES {
            let out = walk(&[leg], surface, request(), 1, false).await;

            let case = format!("{surface:?} {name}");
            assert_eq!(out.calls, [2], "{case}: attempted twice");
            assert_eq!(out.returned, returned, "{case}");
            assert_eq!(out.predicted_status(), Some(status), "{case}");
            let warned_from: Vec<_> = out.exhausted().iter().map(|e| e.1).collect();
            assert_eq!(warned_from, [from], "{case}");
        }
    }
}

/// With fallbacks disabled the second attempt's failure ends the walk.
#[tokio::test]
async fn a_held_error_outlives_a_refusal_that_ends_the_walk() {
    for (name, leg, request, returned, ..) in held_rows() {
        for surface in MESSAGE_SURFACES {
            let out = walk(&[leg, SERVES], surface, request(), 1, true).await;

            let case = format!("{surface:?} {name}");
            assert_eq!(out.calls, [2, 0], "{case}");
            assert_eq!(out.returned, returned, "{case}");
        }
    }
}

/// Only a completion retries the same target after an outage.
#[tokio::test]
async fn an_outage_outranks_a_refusal_of_its_own_retry() {
    const RETRY_REFUSED: Leg = dialed(&[Step::Fails(unavailable), Step::Fails(unrepresentable)]);

    let out = walk(
        &[RETRY_REFUSED],
        Surface::Complete,
        plain_request(),
        2,
        false,
    )
    .await;

    assert_eq!(out.calls, [2]);
    assert_eq!(out.returned, "upstream 503");
    assert_eq!(
        out.exhausted(),
        [("t0", "earlier_attempt", "unrepresentable")]
    );
}
