//! The one dispatch walk every surface runs. [`Router::run_walk`] owns the
//! lifecycle: chain resolution and probe admissions, the per-target guards
//! and request shaping, the gate, the attempt loop with its per-attempt
//! deadline, auth refresh, the learner's repair branch, classification, then one
//! failure decision ([`decide`]) applied as given (breaker
//! outcome, same-target retry, request-scoped exclusions, walk or end),
//! credential park, the last error, and `DispatchMeta` advancement. A
//! [`SurfaceAdapter`] supplies what differs in type between surfaces: the
//! provider call, what a committed attempt becomes, the exhaustion error, and
//! the typed hooks at the walk's seams (re-probe settlement, field settlement
//! mode, per-attempt wire handling, error disposition, failure observation).
//! Differences that are booleans are rows on [`DispatchSurface`].

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_auth::oauth::token_scope;
use routectl_core::context_reduction::{ReductionDelta, ReductionOutcome, apply_json_minify};
use routectl_core::failure_class::{ClassifiedFailure, FailureClass};
use routectl_core::wire_check::{IngressDialect, WireTap};
use routectl_core::{
    AuthRecovery, ChatRequest, EligibilityReason, Error, Provider, RefusalReason,
    RequestObservation, Result, TranslationReport, UpstreamReason, WalkCounts, sanitize_for_log,
};

use crate::capability_matcher::names_requested_capability;
use crate::config::{ResolvedTuning, RetryPolicy};
use crate::request_limit::LimitCounts;

use super::beta_report_learn::install_beta_assembly;
use super::cache_plan::{AutoCacheRequestPlan, apply_auto_cache_placement, cache_target_gates};
use super::capability_learn::LearnDedupeKey;
use super::capability_observe::{UntranslatedCapabilities, install_translation_report};
use super::chain_error::{ChainError, Returned, Verdict, refusal_name};
use super::class_observe::{DispatchSurface, upstream_facts};
use super::credential_park::{
    CREDENTIAL_PARKED_GATE_KIND, CREDENTIAL_UNUSABLE_GATE_KIND, log_gate_refusal,
    unusable_seat_error,
};
use super::edit_declare::{
    declare_cache_placement, declare_model_rename, declare_reduction, fidelity_dialect,
};
use super::feature_filter::StripDecision;
use super::field_preflight::emit_field_preflight;
use super::field_repair::{FieldSettlementMode, emit_field_repair};
use super::learn_engine::{AttemptLearning, FailureDecision, Rejection, RejectionSite};
use super::local_refusal::RefusalOrigin;
use super::outcome_rule::{
    BreakerOutcome, Failure, Next, SameProvider, decide, is_passing_login_failure,
    rate_limit_reset_hint,
};
use super::overlays::apply_layered_overlays;
use super::probe_payload_capture::ProbeFieldCapture;
use super::repair_budget::RepairBudget;
use super::replay_repair::{
    emit_replay_degradation, replay_rejection_body_free, restamp_calibration_estimate,
};
use super::runtime_gate::{LearnedProbeGuard, ProbeAdmission, ProbeAdmissionSet, is_probe_request};
use super::transcript_defect::{
    egress_pairing_refusal, is_transcript_rejection, record_transcript_defect,
};
use super::walk_state::{RequestWalk, WalkTarget};
use super::wire_check::SampleCharge;
use super::{DispatchMeta, DispatchTarget, Router, RouterOptions, wire_upstream};

/// A per-attempt deadline a surface asks the walk to enforce around its
/// provider call, and the message its expiry carries.
#[derive(Clone, Copy)]
pub(super) struct Deadline {
    ms: u64,
    describe: fn(u64) -> String,
}

impl Deadline {
    pub(super) const fn new(ms: u64, describe: fn(u64) -> String) -> Self {
        Self { ms, describe }
    }

    pub(super) const fn after(self) -> Duration {
        Duration::from_millis(self.ms)
    }
}

/// An attempt's deadline expired before its provider call resolved.
struct DeadlineFired(Deadline);

impl DeadlineFired {
    /// The status-0 attempt-deadline error the walk records for the expired
    /// attempt (the `timeout` class), attributed to the config-key provider
    /// name the chain walks so it lines up with gate errors and
    /// `routectl_provider`, never `provider.id()`.
    fn error(self, provider_name: &str) -> Error {
        Error::attempt_deadline(provider_name, (self.0.describe)(self.0.ms))
    }
}

/// The expiry text of a `complete()` attempt deadline, shared by the token
/// count so the two surfaces time out with the same error.
pub(super) fn complete_timed_out(ms: u64) -> String {
    format!("request timed out after {ms}ms")
}

/// What a committed attempt hands its surface: the target that served, the
/// requests as the client sent them and as they went upstream, the attempt's
/// wire tap and translation report, and the per-request learner state.
pub(super) struct CommitCtx<'w, 'm> {
    pub(super) router: &'w Router,
    pub(super) target: &'w DispatchTarget,
    pub(super) client_req: &'w ChatRequest,
    pub(super) attempt_req: &'w ChatRequest,
    pub(super) wire_tap: Option<&'w WireTap>,
    pub(super) translation_report: &'w TranslationReport,
    pub(super) learning: &'w mut AttemptLearning<'m>,
    pub(super) learn_dedupe: &'w mut HashSet<LearnDedupeKey>,
    pub(super) meta: &'w mut DispatchMeta,
    /// The breaker epoch the attempt holds after its commit-time success
    /// settlement; the settlements still to come carry it.
    pub(super) breaker_epoch: u64,
}

/// How the walk treats a failed attempt before its common error handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorDisposition {
    /// Learner repair, then the failure decision: the common path.
    Common,
    /// The target cannot serve this surface after all: free its probe slot
    /// without a breaker debit, keep its answer only against a refusal that
    /// follows ([`ChainError::note_incapable`]), and walk on.
    WalkWithoutDebit,
}

/// What the walk knows when no attempt committed.
pub(super) struct Exhaustion<'a> {
    /// The error the walk returns: the highest-ranked failure it recorded
    /// or its folded gate refusal, if any (see [`ChainError`]).
    pub(super) chosen: Option<Error>,
    /// The client's requested alias.
    pub(super) alias: &'a str,
    /// Whether any chain target passed [`SurfaceAdapter::admits`].
    pub(super) any_admitted: bool,
}

/// The settled facts of one failed attempt, for its observability.
pub(super) struct FailureObservation<'a> {
    pub(super) err: &'a Error,
    pub(super) cf: &'a ClassifiedFailure,
    pub(super) original_class: &'a FailureClass,
    pub(super) target: &'a DispatchTarget,
    pub(super) fallback: bool,
    pub(super) policy: &'a RetryPolicy,
    pub(super) debit: bool,
    pub(super) is_probe: bool,
    pub(super) is_forwarded: bool,
    pub(super) refusal_origin: &'a RefusalOrigin,
}

/// One dispatch surface's part of the walk. Implementations are few,
/// closed and statically dispatched; anything a surface decides with a
/// boolean belongs on [`DispatchSurface`] instead. The adapter value is
/// built per walk and owned by it, so it is the walk's adapter state.
pub(super) trait SurfaceAdapter: Send + Sync {
    /// What a committed attempt produces for the caller.
    type Output: Send;
    /// The surface token every shared rule and observability field reads.
    const SURFACE: DispatchSurface;

    /// Whether `target` can serve this surface at all. A target that cannot
    /// is skipped without being marked, gated, or counted.
    fn admits(&self, target: &DispatchTarget) -> bool;

    /// The per-attempt deadline under the target's resolved tuning, if any.
    fn deadline(&self, tuning: &ResolvedTuning) -> Option<Deadline>;

    /// The provider call for one attempt. `Ok` means committed: nothing
    /// after it may walk to another target.
    fn invoke(
        &self,
        target: &DispatchTarget,
        provider: Arc<dyn Provider>,
        req: ChatRequest,
    ) -> impl Future<Output = Result<Self::Output>> + Send;

    /// Finish a committed attempt after the walk has settled the seat's
    /// success, the sample charge and the request wire check.
    fn on_commit(&self, ctx: CommitCtx<'_, '_>, out: Self::Output) -> Self::Output;

    /// The error a walk that committed nothing returns.
    fn exhausted(&self, exhaustion: Exhaustion<'_>) -> Error;

    /// Settle, before the walk, the re-probe admissions the chain filter
    /// granted, returning those the walk settles on reaching their target.
    fn settle_probe_admissions(
        &self,
        _router: &Router,
        admissions: Vec<ProbeAdmission>,
    ) -> Vec<ProbeAdmission> {
        admissions
    }

    /// Whether the envelope-field carry may settle a verdict.
    fn field_settlement_mode(&self) -> FieldSettlementMode {
        FieldSettlementMode::Settling
    }

    /// Give one provider call its wire tap and sampler charge.
    fn install_wire(
        &self,
        router: &Router,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
    ) -> (Option<WireTap>, SampleCharge) {
        router.install_wire_tap(target, attempt_req)
    }

    /// Settle the wire of a failed attempt and return where on the wire its
    /// rejection points.
    #[allow(clippy::too_many_arguments)]
    fn read_failed_wire(
        &self,
        router: &Router,
        target: &DispatchTarget,
        attempt_req: &ChatRequest,
        tap: Option<&WireTap>,
        charge: SampleCharge,
        err: &Error,
        meta: &mut DispatchMeta,
    ) -> Option<RejectionSite> {
        router.settle_failed_attempt(target, attempt_req, tap, charge, err, meta)
    }

    /// How a failed attempt on `target` is handled, decided after auth
    /// recovery and before any learner or breaker reads it.
    fn disposition(&self, _target: &DispatchTarget, _err: &Error) -> ErrorDisposition {
        ErrorDisposition::Common
    }

    /// Observe a failed attempt the walk has settled.
    fn observe_failure(&self, router: &Router, failure: &FailureObservation<'_>) {
        router.emit_class_observability(
            failure.err,
            failure.cf,
            failure.original_class,
            Self::SURFACE,
            failure.target.provider_name.as_str(),
            failure.target,
            failure.fallback,
            failure.policy,
            failure.debit,
            failure.is_probe,
            failure.is_forwarded,
            failure.refusal_origin,
        );
    }
}

/// The 401 recoveries one chain entry has used. It gets one for the current
/// token and one more for a token that was replaced before its rejection
/// arrived, which costs no token call.
#[derive(Default)]
struct AuthRetries {
    replaced_token: bool,
    current_token: bool,
}

impl AuthRetries {
    /// Use up the recovery for this rejection, returning whether it was left.
    const fn admit(&mut self, used_replaced_token: bool) -> bool {
        let used = if used_replaced_token {
            &mut self.replaced_token
        } else {
            &mut self.current_token
        };
        !std::mem::replace(used, true)
    }
}

/// Whether the stored-login token this request last used on `target` has been
/// replaced since.
fn used_replaced_token(target: &DispatchTarget) -> bool {
    target
        .seat
        .as_deref()
        .is_some_and(token_scope::is_token_replaced)
}

const fn is_unauthorized(err: &Error) -> bool {
    matches!(err, Error::Upstream { status: 401, .. })
}

/// Have `target`'s credential source recover from the upstream 401 `rejection`.
/// `Some` is a recovery to act on: retry on `Ok`, settle the refresh failure
/// on `Err`. `None` leaves the rejection to settle as it stands.
///
/// A static key the upstream typed as invalid is not asked: nothing revives
/// it.
///
/// The wait takes a `deadline` of its own, since the rejection may have used up
/// the attempt's. When it expires only the wait ends: a renewal under way is
/// finished by the credentials store.
async fn recover_auth(
    target: &DispatchTarget,
    provider: &dyn Provider,
    rejection: &Error,
    deadline: Option<Deadline>,
) -> Option<Result<()>> {
    let is_named = rejection.upstream_reason() == Some(UpstreamReason::CredentialInvalid);
    if is_named {
        target.seat.as_ref()?;
    }
    let recovery = async {
        if is_named {
            provider.on_credential_rejected().await
        } else {
            provider.on_auth_failure().await
        }
    };
    let recovery = match deadline {
        Some(deadline) => tokio::time::timeout(deadline.after(), recovery)
            .await
            .unwrap_or_else(|_| Err(renewal_not_awaited(deadline))),
        None => recovery.await,
    };
    match recovery {
        Ok(AuthRecovery::Renewed) => Some(Ok(())),
        Ok(AuthRecovery::NotRenewable) => None,
        Err(refresh_err) => Some(Err(refresh_err)),
    }
}

fn renewal_not_awaited(deadline: Deadline) -> Error {
    Error::StoredLogin(format!(
        "oauth refresh still running after {}ms; the request did not wait for it",
        deadline.ms
    ))
}

impl Router {
    /// Close a resolved walk: count the reactive repairs it drew and report
    /// its replay degradations, field repairs, wire rejections and field
    /// pre-flight decisions. Called exactly once per public entry point,
    /// after [`Router::run_walk`] returns on any exit, when every repair
    /// record on `meta` is final.
    ///
    /// This is where a complete or a token count finishes as a request. A
    /// stream's walk also ends here, at its commit or exhaustion, but the
    /// request it serves ends later: at the end of the cli's `drive_stream`
    /// loop (`routectl-cli` `handlers/ingress_handle.rs`), which finalizes
    /// the stream's usage capture on every exit.
    ///
    /// A token count queues no wire rejection on `meta` (see
    /// [`Router::read_count_rejection_site`]), so reporting them is a no-op
    /// there.
    ///
    /// `walk` is the request's walk state on `surface`; its summary line is
    /// logged here, once, when the walk took a detour, and its counts are
    /// stamped on `observation`. A request that ended with nothing sent counts
    /// as held for each model whose request limit held it back.
    pub(super) fn finish_dispatch(
        &self,
        meta: &DispatchMeta,
        repair_budget: &RepairBudget,
        walk: &RequestWalk,
        surface: DispatchSurface,
        observation: Option<&RequestObservation>,
    ) {
        walk.log_summary(surface, meta.attempt_count);
        if meta.attempt_count == 0 {
            for model in walk.held_by_limit() {
                self.count_for_limit(model, LimitCounts::count_held);
            }
        }
        let spent = repair_budget.spent();
        self.metrics.record_repairs_per_request(spent);
        if let Some(observation) = observation {
            observation.set_field_repairs(u64::from(spent));
            observation.set_walk_counts(walk_counts(walk));
        }
        emit_replay_degradation(meta);
        emit_field_repair(meta);
        self.emit_wire_rejections(meta);
        emit_field_preflight(meta);
        self.warn_config_settings(meta);
    }

    /// [`Self::run_walk`] with the request's record of the stored-login
    /// tokens it uses. The only way into the walk, so no surface can run
    /// without one.
    pub(super) async fn walk_request<A: SurfaceAdapter>(
        &self,
        adapter: A,
        req: ChatRequest,
        opts: RouterOptions,
        meta: &mut DispatchMeta,
        repair_budget: &mut RepairBudget,
        walk: &mut RequestWalk,
    ) -> Result<A::Output> {
        token_scope::per_request(self.run_walk(adapter, req, opts, meta, repair_budget, walk)).await
    }

    /// Walk the resolved chain for `req` on `adapter`'s surface. Mutates
    /// `meta` as the chain is walked -- `attempt_count` on every call
    /// that was sent or tried, `fallback_count` on every hop to a later entry, and the
    /// served_* fields on each dispatched target -- so the caller's `meta`
    /// is correct at every early return, including the all-failed Err path.
    async fn run_walk<A: SurfaceAdapter>(
        &self,
        adapter: A,
        mut req: ChatRequest,
        opts: RouterOptions,
        meta: &mut DispatchMeta,
        repair_budget: &mut RepairBudget,
        walk: &mut RequestWalk,
    ) -> Result<A::Output> {
        let pairing = record_transcript_defect(&mut req);
        let (chain, probe_admissions) = self.dispatch_chain_for_request(&req, A::SURFACE)?;
        let probe_admissions = adapter.settle_probe_admissions(self, probe_admissions);
        // Re-probes the chain filter admitted, owned by a request-scoped set
        // that settles them on transfer or on drop. `take(state_key)` moves a
        // target's admissions into its `LearnedProbeGuard` when the loop
        // reaches the target; any admission still held when the set drops (an
        // earlier target succeeded, a terminal error, a `break 'chain`, a
        // client disconnect) was never reached and settles as `OtherError`, so
        // its `in_flight` slot never latches.
        let mut probe_set = ProbeAdmissionSet::new(
            self.learned_capabilities.clone(),
            probe_admissions,
            A::SURFACE.as_str(),
        );
        // Whether the CLIENT'S request carried a captured forwarded
        // bearer, computed ONCE before the chain loop (mirroring
        // `is_probe` below). This is a request-global observability
        // dimension ONLY (fed to `emit_class_observability`) -- the
        // per-target `use_forwarded_credential` flag, not this, drives
        // the model-rewrite bypass and the 401/403/429 terminal re-key,
        // so a coexisting own-credential Anthropic target in the same
        // chain keeps its normal auth recovery even on a request that
        // also carries a forwarded bearer.
        let is_forwarded = req.routectl_internal.forwarded_bearer.is_some();
        let refusal_origin = RefusalOrigin::of(&req);
        let policy = self.policy_for(&req.model);
        // Availability-probe detection, computed ONCE: `max_tokens` is
        // stable across the chain (overlays never touch it). A probe's
        // output is unread, so the failure decision keeps it in its own
        // run of seats and never retries it. See `decide`.
        let is_probe = is_probe_request(&req, &policy);
        if is_probe {
            token_scope::mark_probe();
        }
        if let Some(observation) = req.routectl_internal.observation.as_ref() {
            observation.set_probe(is_probe);
        }
        // Auto-cache decision inputs: computed ONCE off the ORIGINAL req
        // (above the chain loop) so they are identical across every retry
        // and fallback target. The per-target capability + provider switch
        // are looked up inside the loop; the request-level facts here do
        // not vary by target.
        let auto_cache_plan = A::SURFACE.shapes_message().then(|| {
            let plan =
                AutoCacheRequestPlan::build(&req, self.config.cache.auto_emit_top_level_breakpoint);
            if plan.has_caller_breakpoints {
                self.warn_volatile_in_caller_prefix(&req);
            }
            plan
        });
        // Prefix-rewrite detector: ONCE per client request, off the ORIGINAL
        // req and above the chain loop for the same reason the auto-cache plan
        // is -- it observes the CLIENT's bytes, which do not vary by target,
        // and its output must never reach the per-target emission path.
        if A::SURFACE.shapes_message() {
            self.observe_prefix_epoch(&req, meta);
        }
        let mut chain_err = ChainError::default();
        // The first stored login the walk passed over as unusable.
        let mut unusable_login: Option<&str> = None;
        let mut any_admitted = false;
        // One learned-capability observation per request per
        // (state_key, feature): the error arm fires per attempt, so this
        // set stops a same-request retry from manufacturing a second
        // observation. See `observe_for_learning`.
        let mut learn_dedupe: HashSet<LearnDedupeKey> = HashSet::new();
        // One reasoning-drop fidelity WARN per client request: the emit sits
        // at the dispatch point (per-target, post-overlay) so it is
        // target-accurate, and this flag stops a same-provider retry or a
        // later fallback hop from repeating it.
        let mut reasoning_drop_warned = false;
        // `repair_budget` is the reactive-repair ceiling for THIS client
        // request, declared by the caller above the chain loop: each repair
        // kind has its own gates per target, and this bounds their SUM across
        // every target the fallback walk reaches. Never declared
        // inside the loop -- a per-target budget lets an N-target chain pay N
        // repairs for one logical request. Every surface adapter draws from
        // this one request-scoped `repair_budget`. `walk` is its sibling for
        // the same-target retries and the exclusions earlier failures set.

        'chain: for (chain_idx, target) in chain.iter().enumerate() {
            chain_err.settle();
            let provider_name = target.provider_name.as_str();
            let state_key = target.state_key.as_str();
            let model = target.upstream.as_str();
            if !adapter.admits(target) {
                continue;
            }
            any_admitted = true;
            let has_next = |walk: &RequestWalk| {
                !opts.disable_fallbacks
                    && self.walk_reaches_beyond(&adapter, &chain, chain_idx, walk, &req.model)
            };
            let walk_target = WalkTarget::at(&chain, chain_idx, &self.config, &req.model)
                .expect("the walk index lies inside the chain it enumerates");
            // An excluded target is passed over before it is marked or gated:
            // it takes no RPM token, no half-open slot and no skip tally, and
            // the walk keeps the genuine upstream error that excluded it.
            if !walk.admits(&walk_target) {
                continue;
            }
            // Learned re-probe settle guard for THIS target, scoped to the
            // whole chain-iteration (persists across same-provider retries,
            // drops -> OtherError on any exit). Inert unless the filter
            // admitted at least one probe for this state_key; the move takes
            // ownership out of the set so the set's drop cannot settle it again.
            let learned_probe_guard = match probe_set.take(state_key) {
                Some(admissions) => LearnedProbeGuard::armed(
                    self.learned_capabilities.clone(),
                    admissions,
                    probe_set.surface,
                ),
                None => LearnedProbeGuard::inert(),
            };
            let mut learning = AttemptLearning::new(self, A::SURFACE, learned_probe_guard);
            let Some(provider) = target.provider.clone() else {
                if target.is_placeholder_seat() {
                    unusable_login = unusable_login.or_else(|| login_of(target));
                    let identity = meta.mark_target(target, &req.model);
                    if let Some(observation) = req.routectl_internal.observation.as_ref() {
                        observation.set_last_target(identity);
                        observation.add_skip(EligibilityReason::CredentialUnusable);
                    }
                    meta.fallback_count = chain_idx as u32;
                    chain_err.merge_refusal(super::credential_park::refuse_placeholder_seat(
                        provider_name,
                        target.nickname.as_deref().unwrap_or(""),
                        target.account.as_deref(),
                        A::SURFACE.gate_blocked_message(),
                    ));
                    if opts.disable_fallbacks {
                        break 'chain;
                    }
                    continue;
                }
                // Defensive: config builds a provider-less target only as a pool's
                // placeholder seat, which the arm above handles.
                let err = Error::UnknownProvider(provider_name.to_string());
                if !A::SURFACE.unknown_provider_walks() {
                    return Err(end_on_refusal(target, chain_err, err));
                }
                log_refused_walk_on(target, has_next(walk), &mut chain_err, err);
                if opts.disable_fallbacks {
                    break 'chain;
                }
                continue;
            };
            // This entry is being dispatched: record it as the terminal
            // target (overwritten by a later entry on fallback) and count
            // the hop. `chain_idx` is the index into the resolved chain;
            // a non-zero index means at least one earlier entry was tried
            // or skipped, i.e. we fell back to reach here.
            let identity = meta.mark_target(target, &req.model);
            if let Some(observation) = req.routectl_internal.observation.as_ref() {
                observation.set_last_target(identity);
            }
            meta.fallback_count = chain_idx as u32;

            // Missing-bearer terminal guard: a forwarded target with NO
            // captured client bearer must fail cleanly BEFORE egress --
            // never an ambiguous upstream 401. Per-target (checked here,
            // inside the loop), so a mixed chain that never reaches this
            // target is unaffected.
            // Terminal on purpose, unlike the walking refusals below: a
            // client that sent no credential for a forwarded target must not
            // be served on a later target's own key instead.
            if let Some(err) = missing_forwarded_bearer_error(target, &req, unusable_login) {
                self.count_refusal_error(&refusal_origin, target, &err);
                return Err(end_on_refusal(target, chain_err, err));
            }
            // A Gemini egress cannot translate a defective tool pairing; the
            // next target may forward it.
            if A::SURFACE.shapes_message()
                && let Some(err) = egress_pairing_refusal(target, pairing.as_ref())
            {
                self.count_refusal_error(&refusal_origin, target, &err);
                log_refused_walk_on(target, has_next(walk), &mut chain_err, err);
                if opts.disable_fallbacks {
                    break 'chain;
                }
                continue;
            }

            let mut attempt_req = req.clone();
            // A forwarded target keeps the client's requested model
            // verbatim (model transparency); an own target rewrites to
            // this target's `upstream` as before.
            if !target.use_forwarded_credential {
                attempt_req.model = model.to_string();
                if A::SURFACE.shapes_message() {
                    declare_model_rename(&mut attempt_req, target, &req.model);
                }
            }
            // v0.6: layered config compose. The provider's
            // header_extras + payload_extras are looked up by
            // provider_name; the model's contribution lives on the
            // dispatch target.
            apply_layered_overlays(&self.config, target, &mut attempt_req);
            // INTERCEPTOR HOOK: strip runs after layered config compose,
            // before auto-cache / context reduction. Any future interceptor
            // over the per-attempt canonical clone goes here, ordered by
            // data-dependency. A rolled-back post-strip hazard leaves this
            // target unsent and routes away, since the next target may carry
            // the capability.
            match self.apply_strip_interceptor(target, &mut attempt_req) {
                StripDecision::Proceed => {}
                StripDecision::RouteAway(err) => {
                    self.count_refusal_error(&refusal_origin, target, &err);
                    if A::SURFACE.records_strip_refusals() {
                        log_refused_walk_on(target, has_next(walk), &mut chain_err, err);
                    }
                    if opts.disable_fallbacks {
                        break 'chain;
                    }
                    continue;
                }
            }
            // Envelope-field pre-flight: after overlays and the strip
            // interceptor, before provider translation. Plans from THIS
            // target's already-overlaid, already-stripped clone -- no
            // reactive repair has touched it yet at this point in the
            // loop, so it is exactly the base every fallback target
            // plans from independently.
            // Captured BEFORE pre-flight: an acting negative is what makes
            // pre-flight drop the field, and it is that field a re-check asks
            // about.
            let probe_fields = ProbeFieldCapture::of(self.field_repair_table(), &attempt_req);
            let (preflighted_req, preflight_records, field_canary) =
                self.plan_field_preflight(&attempt_req, &req, target, A::SURFACE);
            attempt_req = preflighted_req;
            meta.field_preflight.extend(preflight_records);
            // The canary plan and the modified-request accounting guard live
            // for the whole chain ITERATION, not the attempt: a same-provider
            // retry is still the same request riding the same decision, and a
            // fallback hop replaces both by re-planning for the next target.
            // Held by the target's learner state so every exit path -- an
            // early return, a `break 'chain`, a dropped future -- releases the
            // claim and the in-flight count through RAII rather than through a
            // settlement site somebody has to remember.
            learning.hold_preflight(field_canary);
            if let Some(plan) = &auto_cache_plan {
                self.shape_message_attempt(target, plan, &mut attempt_req, meta);
            }

            // Reasoning-replay carry admission: claim the single-flight slot
            // for every non-portable artifact scheme this request carries
            // toward the target lane. `Some` holds the guards and leaves the
            // carried variant intact; `None` either found nothing to repair or
            // already stripped `attempt_req` proactively (an acting negative or
            // a peer probe). Runs after every request-shaping step so the
            // gray-artifact count reflects the exact carried bytes. A proactive
            // strip re-stamps the calibration estimate, so the evidence
            // numerator describes the stripped payload the upstream will price.
            //
            // Envelope-field carry admission, at the SAME position and for the
            // same reason: the closed table plus this attempt's own fields
            // decide the identity, so the guard is claimed before dispatch and
            // BOTH settlements stay reachable (commit on a repaired success,
            // clear when the field is accepted). Nothing is mutated by it -- an
            // acting verdict claims no slot, and the attempt dispatches as
            // pre-flight left it.
            learning.admit_carries(
                target,
                &mut attempt_req,
                meta,
                adapter.field_settlement_mode(),
                Instant::now(),
            );

            let tuning = self.tuning_for(target);
            let mut backoff = Duration::from_millis(policy.initial_backoff_ms);
            let mut attempts_made: u32 = 0;
            // Bounds the 401 recoveries of THIS chain entry; the next entry
            // starts its own. Two entries on one login still share its one
            // token call per request, which the credentials store enforces.
            let mut auth_retries = AuthRetries::default();

            loop {
                // Per-attempt gate: rate limit + circuit breaker.
                // Charges one RPM token and (when half-open) claims the
                // probe slot. If the gate refuses, treat as a fallback
                // event for THIS provider and move to the next chain
                // entry -- retrying the same provider would just hit
                // the gate again.
                //
                // The returned guard OWNS the half-open claim this admission
                // took (inert for a closed breaker or a refusal), so the
                // cancellation backstop below is armed from the critical
                // section that acquired the slot and never from a re-read of
                // the shared half-open bit.
                let mut probe_guard = {
                    let (refusal, guard) = self.admit_client(state_key, target.account.as_deref());
                    if let Some((gate_kind, gate_err)) = refusal {
                        // A refusal on a same-target retry follows an attempt
                        // already made, so the target was dialed, not skipped.
                        if attempts_made == 0 {
                            tally_gate_skip(req.routectl_internal.observation.as_ref(), &gate_err);
                        }
                        if A::SURFACE.counts_for_request_limit() && is_limit_refusal(&gate_err) {
                            walk.note_limit_refusal(&target.model.nickname);
                        }
                        log_gate_refusal(
                            provider_name,
                            target.nickname.as_deref().unwrap_or(""),
                            gate_kind,
                            &gate_err,
                            A::SURFACE.gate_blocked_message(),
                        );
                        if gate_kind != CREDENTIAL_PARKED_GATE_KIND
                            && gate_kind != CREDENTIAL_UNUSABLE_GATE_KIND
                            && !A::SURFACE.gate_refusal_walks()
                        {
                            return Err(chain_err.end_on_gate_refusal(gate_err));
                        }
                        if gate_kind == CREDENTIAL_UNUSABLE_GATE_KIND {
                            unusable_login = unusable_login.or_else(|| login_of(target));
                        }
                        // A local refusal never displaces an earlier entry's
                        // genuine upstream failure, or the client would see
                        // the refusal instead of the real 503/timeout.
                        // Local refusals fold into one: the highest-priority
                        // reason and the earliest known wait.
                        chain_err.merge_refusal(gate_err);
                        if opts.disable_fallbacks {
                            break 'chain;
                        }
                        continue 'chain;
                    }
                    guard
                };
                // Counted here and not at the walk's end, which a client that
                // leaves never reaches.
                if A::SURFACE.counts_for_request_limit()
                    && walk.note_let_through(&target.model.nickname)
                {
                    self.count_for_limit(&target.model.nickname, LimitCounts::count_let_through);
                }
                // Read before any settle site disarms the guard: only a probe's
                // commit closes the breaker on a surface that does not record
                // success at commit.
                let was_half_open_probe = probe_guard.owns_slot();

                // `probe_guard` is the cancellation backstop (see
                // ProbeSlotGuard): if the gate admitted THIS dispatch as the
                // half-open probe, it frees the slot should the future be
                // dropped before an outcome arm settles it. Disarmed at each
                // settle below; inert + a no-op otherwise.

                // A repair is a fixed correctness branch, not a retry policy,
                // so its re-dispatch takes no backoff sleep.
                let skip_backoff = learning.take_skip_backoff();
                if attempts_made > 0 && !skip_backoff && A::SURFACE.sleeps_between_attempts() {
                    let jittered = add_jitter(backoff, policy.jitter_ms);
                    tokio::time::sleep(jittered).await;
                    backoff = mul_duration(backoff, policy.backoff_multiplier);
                }

                // Fidelity WARN at the dispatch point: reads the per-target
                // clone about to go upstream, at most once per request.
                if A::SURFACE.shapes_message() {
                    Self::warn_dropped_reasoning_dialect(
                        provider_name,
                        target.provider_kind,
                        &attempt_req,
                        &mut reasoning_drop_warned,
                    );
                }
                // Lazy probe activation at the ADMITTED boundary: the gate
                // has cleared and this attempt is about to go upstream, so the
                // lane is provably in use -- while a gate-refused or
                // breaker-parked request, which never reaches here, is not.
                // Deliberately NOT the success arm: a lane whose upstream is
                // erroring is exactly the one a probe should investigate, so
                // requiring a 2xx would keep the scheduler dark on the traffic
                // that most needs it. The fields come from the pre-flight
                // capture, so a field pre-flight dropped on an acting negative
                // is still the one re-checked; the beta context comes from
                // `attempt_req`, the per-target body actually being sent. Pure
                // bookkeeping: it enqueues at most one bounded job per lane and
                // capability and returns without dialing or awaiting, so this
                // request is not delayed and its outcome does not depend on it.
                self.on_admitted_request(target, &probe_fields, &attempt_req);
                // A surface that does not shape a message keeps the report
                // off the request, so its egress records nothing and the
                // attempt reads as having withheld nothing.
                let translation_report = if A::SURFACE.shapes_message() {
                    install_translation_report(&mut attempt_req)
                } else {
                    TranslationReport::default()
                };
                attempt_req.routectl_internal.caller_logs_rate_limit = true;
                let beta_assembly = install_beta_assembly(&mut attempt_req);
                let (wire_tap, sample_charge) =
                    adapter.install_wire(self, target, &mut attempt_req);
                if let Some(observation) = attempt_req.routectl_internal.observation.as_ref() {
                    let upstream =
                        wire_upstream(target.use_forwarded_credential, &req.model, model);
                    observation.begin_attempt(target.egress_kind, upstream);
                }
                let invoked = adapter.invoke(target, provider.clone(), attempt_req.clone());
                let (result, deadline_fired) = match adapter.deadline(&tuning) {
                    Some(deadline) => match tokio::time::timeout(deadline.after(), invoked).await {
                        Ok(resolved) => (resolved, false),
                        Err(_) => (Err(DeadlineFired(deadline).error(provider_name)), true),
                    },
                    None => (invoked.await, false),
                };
                attempts_made += 1;
                if result.as_ref().err().is_none_or(was_sent) {
                    meta.attempt_count += 1;
                }

                match result {
                    Ok(out) => {
                        chain_err.rate_limits.settle_served(chain_idx);
                        let breaker_epoch = self.settle_seat_success(
                            state_key,
                            target.account.as_deref(),
                            A::SURFACE.records_success_on_commit() || was_half_open_probe,
                            &probe_guard,
                        );
                        if let Some(seat) = target.seat.as_deref() {
                            token_scope::mark_token_served(seat);
                        }
                        learning.settle_model_served(target, probe_guard.credential_generation());
                        probe_guard.disarm();
                        sample_charge.keep();
                        self.check_request_wire(target, &attempt_req, wire_tap.as_ref());
                        let ctx = CommitCtx {
                            router: self,
                            target,
                            client_req: &req,
                            attempt_req: &attempt_req,
                            wire_tap: wire_tap.as_ref(),
                            translation_report: &translation_report,
                            learning: &mut learning,
                            learn_dedupe: &mut learn_dedupe,
                            meta,
                            breaker_epoch,
                        };
                        return Ok(adapter.on_commit(ctx, out));
                    }
                    Err(mut e) => {
                        chain_err.rate_limits.hold(chain_idx, target, &e);
                        let rejection_site = adapter.read_failed_wire(
                            self,
                            target,
                            &attempt_req,
                            wire_tap.as_ref(),
                            sample_charge,
                            &e,
                            meta,
                        );
                        let mut cf = learning.classify(&e, target.provider_kind);
                        // A forwarded-credential TARGET that drew
                        // an upstream 401/403/429 is TERMINAL -- bypass BOTH
                        // the on_auth_failure refresh-and-retry (below) AND
                        // the fallback-chain hop, and surface the status
                        // verbatim. A request-scoped forwarded token has no
                        // refresh path and no credential to fall back to, so
                        // both recoveries are useless and wrong; the client
                        // owns its own retry/backoff. Keyed off the CURRENT
                        // target's `use_forwarded_credential`, not
                        // request-global bearer presence, so a coexisting
                        // own-creds Anthropic target in the same chain keeps
                        // normal auth recovery. Checked FIRST so it
                        // precedes auth-retry, same-provider retry, and
                        // fallback. Releases the half-open probe slot WITHOUT
                        // a breaker debit (mirrors the terminal path below):
                        // a forwarded-token failure is not this seat's health
                        // signal, so it must not trip routectl's breaker.
                        // Transport retries (5xx/network) are NOT in this set
                        // and fall through unchanged.
                        if target.use_forwarded_credential
                            && let Some(status) = forwarded_terminal_status(&e)
                        {
                            log_forwarded_auth_terminal(
                                status,
                                req.routectl_internal.inbound_session_key.is_some()
                                    && !req.routectl_internal.inbound_session_key_derived,
                            );
                            probe_guard.release();
                            return Err(e);
                        }
                        // Auth-401 single-flight refresh: when the
                        // upstream rejects the token (typically a 401
                        // on a stale oauth:// credential that slipped
                        // past the near-expiry check), ask the provider
                        // to recover via on_auth_failure, then retry
                        // (see `AuthRetries` for how often). The OAuth
                        // store renews only a token that is still the
                        // stored one, so a 401 storm costs a single
                        // token-endpoint POST. A refused refresh
                        // token marks the seat unusable and walks on. A
                        // failure that may pass takes the place of the 401
                        // and is decided below like one met before the
                        // request was sent. Any other error of the refresh
                        // is surfaced at once. A
                        // 401 the upstream typed as an invalid credential
                        // skips the redial on a static key: no refresh
                        // revives a key that was never valid, so it falls
                        // through to the terminal park. An OAuth seat asks
                        // its credential source: another client sharing the
                        // login may have rotated the access token away. A
                        // stored login the source cannot renew falls through
                        // like a static key.
                        let recovery = if is_unauthorized(&e)
                            && auth_retries.admit(used_replaced_token(target))
                        {
                            recover_auth(target, provider.as_ref(), &e, adapter.deadline(&tuning))
                                .await
                        } else {
                            None
                        };
                        if recovery.is_some() {
                            tracing::debug!(
                                provider = provider_name,
                                model = %routectl_core::sanitize_for_log(target.nickname.as_deref().unwrap_or("")),
                                attempt = attempts_made,
                                "upstream 401; refreshing auth and retrying once",
                            );
                        }
                        let mut has_failed_renewal = false;
                        match recovery {
                            None => {}
                            Some(Err(login_err)) if is_passing_login_failure(&login_err) => {
                                e = login_err;
                                cf = learning.classify(&e, target.provider_kind);
                                has_failed_renewal = true;
                            }
                            // Both exits first release any
                            // half-open probe slot this attempt claimed via
                            // the gate, or the breaker stays locked open
                            // until restart. A refused refresh token marked
                            // under this admission's generation walks on as
                            // the unusable refusal later requests answer;
                            // a refusal a reload has since overtaken, and an
                            // error of another kind, is surfaced.
                            Some(Err(refresh_err)) => {
                                let marked = !used_replaced_token(target)
                                    && self.mark_unusable_on_refused_refresh(
                                        target.account.as_deref(),
                                        &refresh_err,
                                        is_probe,
                                        probe_guard.credential_generation(),
                                    );
                                probe_guard.release();
                                if !marked {
                                    return Err(refresh_err);
                                }
                                chain_err.merge_dialed_login(unusable_seat_error(
                                    target.account.as_deref(),
                                ));
                                if opts.disable_fallbacks {
                                    break 'chain;
                                }
                                continue 'chain;
                            }
                            Some(Ok(())) => {
                                // Refresh succeeded. Release the half-open probe
                                // slot this attempt claimed at the gate BEFORE the
                                // `continue` re-enters the loop and re-runs
                                // the gate. While this caller still holds the
                                // slot, the in-loop re-gate's `try_dispatch` sees
                                // `half_open_in_flight` and returns CircuitOpen,
                                // which would leave the breaker locked open until
                                // restart. Releasing here lets the re-gate claim a
                                // fresh slot (the per-attempt accounting the
                                // in-loop gate promises).
                                probe_guard.release();
                                // Hold the genuine upstream 401 across the
                                // re-gate. If the re-gate then refuses
                                // (CircuitOpen / RPM), the refusal cannot displace
                                // it, so the client sees the true 401.
                                chain_err.hold_recovered(e, &cf.class);
                                continue;
                            }
                        }
                        // Read off the status before any lift: see
                        // `is_transcript_rejection`.
                        let transcript_rejection =
                            is_transcript_rejection(&e, req.routectl_internal.transcript_defect);
                        let original_class = cf.class.clone();
                        learning.settle_failure();
                        if adapter.disposition(target, &e) == ErrorDisposition::WalkWithoutDebit {
                            probe_guard.release();
                            chain_err.note_incapable(e, &cf.class);
                            if opts.disable_fallbacks {
                                break 'chain;
                            }
                            continue 'chain;
                        }
                        // The learner repair branches: replay strip, then
                        // envelope field, then the canary's same-field retry,
                        // then a carried member, then the named beta withhold,
                        // then leaving out a part the turn runs without.
                        // A FIXED correctness branch, not a retry policy: each
                        // is limited by its own gates, re-dispatches this
                        // same target with no backoff, and draws the shared
                        // per-request repair ceiling. They sit after auth
                        // recovery and BEFORE the terminal and fallback
                        // handling below, which a canary's provoked 400 would
                        // otherwise reach.
                        let untranslated = UntranslatedCapabilities::of_attempt(
                            &translation_report,
                            target,
                            &req,
                            &attempt_req,
                        );
                        // Defensive ordering: read from the body, so before a
                        // repair or the body-free swap takes it.
                        let account_refused_model = self.is_model_refusal(target, &e);
                        let verdict = Verdict {
                            class: &cf.class,
                            account_refused_model,
                        };
                        let assembly = beta_assembly.take();
                        let rejection = Rejection {
                            err: &e,
                            class: &cf,
                            native_class: &original_class,
                            target,
                            client_req: &req,
                            site: rejection_site,
                            transcript_rejection,
                            beta_assembly: assembly.as_ref(),
                        };
                        if let FailureDecision::Retry { last_err_body_free } = learning
                            .on_rejection(
                                rejection,
                                &mut attempt_req,
                                meta,
                                repair_budget,
                                &mut learn_dedupe,
                            )
                        {
                            probe_guard.release();
                            // Hold the genuine rejection across the re-gate of
                            // the repaired attempt: if the re-gate refuses
                            // (CircuitOpen / RPM), the refusal cannot displace
                            // the real upstream rejection.
                            chain_err.hold_recovered(last_err_body_free.unwrap_or(e), verdict);
                            continue;
                        }

                        // Defensive ordering: read from the body, so before the
                        // body-free swap.
                        let native_capability_typed = target
                            .provider_kind
                            .is_some_and(|kind| names_requested_capability(kind, &e, &cf));
                        if let Some(body_free) =
                            replay_rejection_body_free(&e, &cf.class, provider_name)
                        {
                            e = body_free;
                        }
                        // The honored upstream reset for THIS error (clamped
                        // to the ceiling): the park decision and the in-loop
                        // sleep floor both read it. `None` for every
                        // non-rate-limit error.
                        let reset_hint = rate_limit_reset_hint(&e, &policy);
                        let disposition = decide(
                            &Failure {
                                err: &e,
                                native_class: &original_class,
                                class: &cf.class,
                                native_capability_typed,
                                account_refused_model,
                                is_probe,
                                surface: A::SURFACE,
                                deadline_fired,
                                disable_fallbacks: opts.disable_fallbacks,
                                target: walk_target,
                            },
                            &policy,
                            reset_hint,
                            walk,
                        );
                        let debits = disposition.breaker != BreakerOutcome::None;
                        let breaker_effect = self.apply_breaker_outcome(
                            state_key,
                            disposition.breaker,
                            &cf.class,
                            probe_guard.breaker_epoch(),
                        );
                        // A debit or park settled any half-open slot the
                        // attempt held; an outcome that records nothing frees
                        // it here, before the breaker is read and before any
                        // retry, walk or terminal exit.
                        probe_guard.settle(disposition.breaker);
                        let mut disposition =
                            disposition.after_breaker(self.breaker_reads_open(state_key));
                        // A retry could only send the rejected token again.
                        if has_failed_renewal {
                            disposition = disposition.without_retry();
                        }
                        disposition.record_on(walk);
                        // Outside the debit gate: a credential rejection
                        // classifies Auth, which never debits.
                        // A rejection of a token that has been replaced since
                        // says nothing about the stored login.
                        if !used_replaced_token(target) {
                            self.park_credential_on_rejection(
                                target.account.as_deref(),
                                &e,
                                is_probe,
                                probe_guard.credential_generation(),
                            );
                        }
                        adapter.observe_failure(
                            self,
                            &FailureObservation {
                                err: &e,
                                cf: &cf,
                                original_class: &original_class,
                                target,
                                fallback: disposition.next == Next::Walk,
                                policy: &policy,
                                debit: debits,
                                is_probe,
                                is_forwarded,
                                refusal_origin: &refusal_origin,
                            },
                        );
                        if account_refused_model {
                            learning.settle_model_refused(
                                target,
                                probe_guard.credential_generation(),
                                &mut learn_dedupe,
                                meta,
                            );
                        }
                        learning.observe_generic(
                            &e,
                            &cf,
                            target,
                            &req,
                            &untranslated,
                            &mut learn_dedupe,
                            meta,
                        );
                        log_retry_decision(
                            target,
                            A::SURFACE,
                            attempts_made,
                            &e,
                            reset_hint,
                            breaker_effect,
                            disposition.same_target,
                        );
                        if let SameProvider::Retry { sleep_floor } = disposition.same_target {
                            // Record the genuine upstream error before
                            // re-gating, so a gate refusal on the retry cannot
                            // replace it.
                            chain_err.record(e, verdict);
                            if let Some(floor) = sleep_floor {
                                backoff = backoff.max(floor);
                            }
                            continue;
                        }
                        if disposition.next == Next::Terminal {
                            if refusal_name(&e).is_some() {
                                return Err(end_on_refusal(target, chain_err, e));
                            }
                            return Err(e);
                        }
                        let walks_on = has_next(walk);
                        if !walks_on {
                            chain_err.rate_limits.warn_all();
                        }
                        if !walks_on || !is_rate_limit(&e) {
                            let returned = chain_err.returned_after(&e, verdict);
                            log_walk_on(target, walks_on, &e, &returned);
                        }
                        chain_err.record(e, verdict);
                        continue 'chain;
                    }
                }
            }
        }

        Err(adapter.exhausted(Exhaustion {
            chosen: chain_err.into_error(),
            alias: &req.model,
            any_admitted,
        }))
    }

    /// Whether the walk would still dial a chain entry after `index`: one the
    /// surface admits and no exclusion the walk holds now covers.
    fn walk_reaches_beyond<A: SurfaceAdapter>(
        &self,
        adapter: &A,
        chain: &[DispatchTarget],
        index: usize,
        walk: &RequestWalk,
        requested_model: &str,
    ) -> bool {
        (index + 1..chain.len()).any(|later| {
            chain
                .get(later)
                .is_some_and(|target| adapter.admits(target))
                && WalkTarget::at(chain, later, &self.config, requested_model)
                    .is_some_and(|walk_target| walk.would_admit(&walk_target))
        })
    }

    /// Shape one target's attempt as a message dispatch: context reduction,
    /// auto-cache placement and its observability, and the calibration
    /// estimate of the shaped body. Runs once per chain entry, outside the
    /// attempt loop, so every retry on the target reuses identical bytes.
    fn shape_message_attempt(
        &self,
        target: &DispatchTarget,
        auto_cache_plan: &AutoCacheRequestPlan,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
    ) {
        let provider_name = target.provider_name.as_str();
        let model = target.upstream.as_str();
        let provider_cfg = self.config.providers.get(provider_name);
        apply_context_reduction(
            &self.config,
            provider_cfg,
            provider_name,
            model,
            fidelity_dialect(target, attempt_req),
            attempt_req,
            meta,
        );
        // Auto-cache: maybe inject the front + terminal cache markers
        // on THIS per-attempt clone, after overlays (the last
        // dispatch-time touch of any cache marker) and before the retry
        // loop, so every retry on this target reuses identical bytes.
        // Transactional: both markers validate as one candidate and
        // commit or discard together. Never mutates the original `req`;
        // any doubt sends un-injected.
        let cache_decision = apply_auto_cache_placement(
            attempt_req,
            auto_cache_plan,
            cache_target_gates(provider_cfg),
        );
        declare_cache_placement(
            attempt_req,
            target,
            cache_decision,
            auto_cache_plan.front_slot,
        );
        // Cache observability: stamp the per-marker decision tokens so
        // the outcome log and the usage ledger can see what was decided,
        // and emit the per-request decision at debug. No bodies /
        // secrets: only provider name, model id, and stable tokens.
        let front_token = cache_decision.front.strategy_str();
        let terminal_token = cache_decision.terminal.strategy_str();
        meta.cache_strategy = Some(terminal_token);
        meta.cache_front_decision = Some(front_token);
        meta.cache_terminal_decision = Some(terminal_token);
        tracing::debug!(
            provider = %routectl_core::sanitize_for_log(provider_name),
            model = %routectl_core::sanitize_for_log(model),
            strategy = terminal_token,
            front_decision = front_token,
            terminal_decision = terminal_token,
            "cache_auto_decision",
        );

        // After minification and marker placement so the estimate describes
        // the shaped body, and never gated on request size: a size gate would
        // train the correction factor on large requests only.
        restamp_calibration_estimate(attempt_req, meta);
        #[cfg(test)]
        super::dispatch::tally_calibration_stamp();
    }
}

/// Whether a provider call that returned `err` was sent, or tried to be: the
/// upstream answered, the connection failed, or the attempt's deadline
/// expired. An expired deadline counts wherever it fired, also while the
/// provider was still reading its credential.
///
/// The variants read as not sent are raised while a provider builds the
/// request, reads its credential or signs. One exception: when a Cloud Code
/// login's project setup gets an answer it cannot use, or cannot save the
/// project id it found, it returns `Internal` or `StoredLogin` too. The
/// client's request was not sent then either, so it is not counted.
///
/// Apart from that deadline, `Upstream`, `NormalizeResponse` and `Streaming`
/// are raised only after a call to the provider was sent or tried, a login's
/// project setup call included. A token source that reports its own
/// unreachable endpoint as `Upstream` counts too.
const fn was_sent(err: &Error) -> bool {
    match err {
        Error::Upstream { .. } | Error::NormalizeResponse(..) | Error::Streaming(_) => true,
        Error::NormalizeRequest(..)
        | Error::UnknownProvider(_)
        | Error::UnknownAlias(_)
        | Error::ModelNotLoaded(_)
        | Error::Auth(_)
        | Error::StoredLogin(_)
        | Error::Credential { .. }
        | Error::Config(_)
        | Error::Internal(_)
        | Error::Validation(..)
        | Error::LocalRefusal { .. }
        | Error::NotImplemented(..)
        | Error::CapabilityUnsupportedEverywhere { .. }
        | Error::LocallyUnavailable { .. }
        | Error::Io(_)
        | Error::Json(_) => false,
    }
}

/// Run context reduction for one dispatch attempt: decide effectiveness,
/// minify, stamp `meta.reduction_strategy`, accumulate the counter ledger,
/// and emit the `context_reduction` debug log. Shared by the completion and
/// streaming dispatch paths so both stay byte-identical and observe
/// identically.
///
/// Must be called AFTER overlays and strictly BEFORE auto-cache so any
/// auto-emitted breakpoint covers the REDUCED bytes. `apply_json_minify`
/// computes the caller frozen floor itself (off this pre-auto-emit clone) and
/// only touches the mutable tail; it fails closed (no mutation on any doubt).
/// Effective only when the global switch is on AND the provider did not
/// explicitly opt out (`None` inherits the global).
///
/// Call site invariant: ONCE per chain-entry preparation, OUTSIDE the
/// same-target retry loop. A retry re-sends the request this call prepared,
/// so counting inside that loop would bill the same removed bytes twice;
/// walking to the next fallback entry prepares a fresh clone, which is a
/// genuinely new measurement and aggregates.
pub(super) fn apply_context_reduction(
    config: &crate::config::Config,
    provider_cfg: Option<&crate::config::ProviderEntry>,
    provider_name: &str,
    model: &str,
    wire: Option<IngressDialect>,
    attempt_req: &mut ChatRequest,
    meta: &mut DispatchMeta,
) {
    let effective = config.reduction.enabled
        && provider_cfg.and_then(crate::config::ProviderEntry::reduction_enabled) != Some(false);
    let before = wire.map(|_| Arc::clone(&attempt_req.messages));
    let outcome = if effective {
        Some(apply_json_minify(attempt_req))
    } else {
        None
    };
    if let (Some(ReductionOutcome::Applied(_)), Some(before)) = (&outcome, &before) {
        declare_reduction(attempt_req, wire, before);
    }
    let token = reduction_strategy_token(effective, outcome.as_ref());
    meta.reduction_strategy = Some(token);
    // Both payload-carrying outcomes describe a pass that actually examined
    // the tail, so both feed the ledger: `NothingToStrip` is a measured zero
    // for `strings_minified` / `bytes_saved` while still accounting for every
    // skipped and rejected target. `NoMutableTail` examined nothing and a
    // disabled pass never ran, so neither contributes -- the counters stay
    // `None` unless some dispatched target reduced.
    if let Some(ReductionOutcome::Applied(delta) | ReductionOutcome::NothingToStrip(delta)) =
        &outcome
    {
        accumulate_reduction_counters(meta, delta);
    }
    if let Some(ReductionOutcome::Applied(delta)) = &outcome {
        tracing::debug!(
            provider = %routectl_core::sanitize_for_log(provider_name),
            model = %routectl_core::sanitize_for_log(model),
            strategy = token,
            strings_minified = delta.strings_minified,
            bytes_saved = delta.bytes_saved,
            est_tokens_saved = delta.est_tokens_saved,
            "context_reduction",
        );
    }
}

/// Fold one reduction pass's ledger into `meta`'s four counters.
///
/// Additive across the fallback-entry preparations of one chain walk: a
/// `None` counter initializes from zero (so the first contributing entry
/// leaves a measured value, including a measured `Some(0)`), and later
/// entries saturate on top. Saturation over wrap keeps a counter monotone
/// under any pathological chain length -- a pinned ceiling is readable
/// evidence, a wrapped count is a lie.
fn accumulate_reduction_counters(meta: &mut DispatchMeta, delta: &ReductionDelta) {
    fn add(slot: &mut Option<u64>, n: usize) {
        *slot = Some(slot.unwrap_or(0).saturating_add(n as u64));
    }
    add(
        &mut meta.reduction_strings_compressed,
        delta.strings_minified,
    );
    add(&mut meta.reduction_strings_skipped, delta.strings_skipped);
    add(&mut meta.reduction_strings_rejected, delta.strings_rejected);
    add(&mut meta.reduction_bytes_saved, delta.bytes_saved);
}

/// Map a context-reduction decision to its stable operator-facing token.
/// These tokens are a CONTRACT (recorded in the usage DB and emitted in the
/// `context_reduction` log): do not rename or repurpose them, only add new
/// ones. The `skipped:` prefix groups the variants where reduction did not
/// mutate the request.
///
/// | condition                          | token                     |
/// |------------------------------------|---------------------------|
/// | reduction not effective            | `skipped:disabled`        |
/// | `ReductionOutcome::Applied`        | `applied`                 |
/// | `ReductionOutcome::NoMutableTail`  | `skipped:no-tail`         |
/// | `ReductionOutcome::NothingToStrip(_)` | `skipped:nothing-to-strip`|
/// | unrecognized future outcome        | `skipped:unknown`         |
///
/// `effective == false` short-circuits to `skipped:disabled` WITHOUT calling
/// `apply_json_minify`, so `outcome` is only consulted when reduction ran.
pub(super) const fn reduction_strategy_token(
    effective: bool,
    outcome: Option<&ReductionOutcome>,
) -> &'static str {
    if !effective {
        return "skipped:disabled";
    }
    match outcome {
        Some(ReductionOutcome::Applied(_)) => "applied",
        Some(ReductionOutcome::NoMutableTail) => "skipped:no-tail",
        Some(ReductionOutcome::NothingToStrip(_)) => "skipped:nothing-to-strip",
        // `ReductionOutcome` is `#[non_exhaustive]`; a future variant we do
        // not yet map means reduction RAN but produced an outcome this build
        // does not recognize -- which is distinct from "disabled", so record
        // it as its own token. `None` only happens when `effective == false`,
        // already handled above.
        _ => "skipped:unknown",
    }
}

/// The upstream status of a forwarded-credential auth/rate failure that
/// is TERMINAL for a forwarded (pure-passthrough) request: 401
/// (unauthorized), 403 (forbidden), 429 (rate limited). `None` for every
/// other error class.
///
/// A request-scoped forwarded token has no refresh path (routectl cannot
/// rotate a credential it does not own) and no sibling credential to fall
/// back to, so on such a status the router must bypass BOTH the
/// `on_auth_failure` refresh-and-retry AND the fallback-chain hop, and
/// surface the upstream response verbatim -- Claude Code owns its own
/// retry/backoff. Scoped to a forwarded TARGET ONLY: the caller gates
/// this on the current dispatch target's `use_forwarded_credential`
/// flag, so a coexisting own-credential target in the same chain keeps
/// the existing one-shot auth-refresh + fallback behavior unchanged.
/// Same-request TRANSPORT retries (5xx / network / status-0, which
/// reuse the same token) are NOT in this set, so they fall through to
/// the normal predicates untouched. A pure decision helper; the caller
/// owns the `return` that short-circuits.
pub(super) const fn forwarded_terminal_status(err: &Error) -> Option<u16> {
    match err {
        Error::Upstream {
            status: s @ (401 | 403 | 429),
            ..
        } => Some(*s),
        _ => None,
    }
}

/// WARN when a forwarded-token upstream auth/rate failure is surfaced
/// verbatim (terminal: no refresh-retry, no fallback hop). SAFE
/// dimensions ONLY: the upstream `status`, a fixed `credential_source`
/// token, and a boolean derived from whether an inbound session key was
/// captured -- NEVER the forwarded token itself, in a field or the
/// message. Log-only: the caller owns the short-circuiting `return`.
pub(super) fn log_forwarded_auth_terminal(status: u16, has_client_session_id: bool) {
    tracing::warn!(
        status,
        credential_source = "forwarded",
        has_client_session_id,
        "forwarded-token upstream auth failure surfaced verbatim; \
         bypassing on_auth_failure refresh and provider fallback",
    );
}

/// Missing-bearer terminal guard. `None` when `target` does not use a
/// forwarded credential, or the client's bearer WAS captured; `Some`
/// carries a clean terminal [`Error::Validation`] for the caller to
/// return immediately -- BEFORE any upstream touch of this target.
///
/// A forwarded target with no captured bearer (seam header absent,
/// capture gates closed, or the client simply never sent an
/// `Authorization` header) has no credential to authenticate with; an
/// upstream dispatch would either fail with a confusing anonymous
/// request or -- worse -- silently succeed against the wrong identity
/// if the egress falls back to some other implicit auth. Refusing here
/// gives the client an unambiguous 4xx instead of a passed-through
/// upstream 401. Per-target (the caller checks this inside the chain
/// loop, once per target about to be dispatched), so a mixed chain that
/// never reaches a forwarded target is unaffected. Emits a WARN with
/// SAFE dimensions only (reason, credential_source, provider_kind --
/// never the token, host, or provider name), mirroring the shape of the
/// deleted whole-chain gate's refusal log. `unusable_login`, the stored login
/// this walk already passed over, is named beside them: this refusal is the
/// error the client gets in its place.
pub(super) fn missing_forwarded_bearer_error(
    target: &DispatchTarget,
    req: &ChatRequest,
    unusable_login: Option<&str>,
) -> Option<Error> {
    if !target.use_forwarded_credential || req.routectl_internal.forwarded_bearer.is_some() {
        return None;
    }
    tracing::warn!(
        reason = "missing_forwarded_bearer",
        credential_source = "forwarded",
        provider_kind = target.provider_kind.unwrap_or("unknown"),
        unusable_login =
            unusable_login.map(|login| tracing::field::display(sanitize_for_log(login))),
        "forwarded target has no captured client bearer; refusing before egress",
    );
    Some(Error::Validation(
        "forwarded target has no captured client bearer to authenticate this request \
         (reason=missing_forwarded_bearer)"
            .to_string(),
        RefusalReason::ForwardedBearerMissing,
    ))
}

/// The credential account of `target` when that is a stored login.
fn login_of(target: &DispatchTarget) -> Option<&str> {
    target
        .account
        .as_deref()
        .filter(|account| crate::seat_pool::is_login_account(Some(account)))
}

/// DEBUG-log the failure decision for one failed attempt, and the same-target
/// retry it takes, if any.
fn log_retry_decision(
    target: &DispatchTarget,
    surface: DispatchSurface,
    attempt: u32,
    err: &Error,
    reset_hint: Option<Duration>,
    breaker_effect: &'static str,
    same_target: SameProvider,
) {
    let retries = matches!(same_target, SameProvider::Retry { .. });
    let facts = upstream_facts(err);
    tracing::debug!(
        provider = target.provider_name.as_str(),
        state_key = %sanitize_for_log(&target.state_key),
        surface = surface.as_str(),
        attempt,
        status = ?facts.status,
        upstream_type = ?facts.upstream_type.map(routectl_core::upstream_label_for_log),
        retry_after_ms = ?reset_hint.map(|d| d.as_millis()),
        breaker_effect,
        same_provider_retry = retries,
        preserved_upstream_error = facts.status.is_some(),
        "retry decision",
    );
    if retries {
        tracing::debug!(
            provider = target.provider_name.as_str(),
            model = %sanitize_for_log(target.nickname.as_deref().unwrap_or("")),
            attempt,
            error = ?err,
            "retrying same provider",
        );
    }
}

/// The error a walk ended by `refusal` of `target` returns. A dialed error
/// returned in its place leaves the refusal to the exhausted-chain WARN.
fn end_on_refusal(target: &DispatchTarget, mut chain_err: ChainError, refusal: Error) -> Error {
    let returned = chain_err.record_local(refusal);
    if !returned.is_candidate {
        chain_err.rate_limits.warn_all();
        log_walk_on(
            target,
            false,
            &returned.refusal.unwrap_or_default(),
            &returned,
        );
    }
    chain_err
        .into_error()
        .expect("the refusal was just recorded")
}

/// Record `refusal`, raised before dialing `target`, and [`log_walk_on`] it.
/// It logs the refusal's name alone, because the error's own text can quote
/// the client's request.
fn log_refused_walk_on(
    target: &DispatchTarget,
    has_next: bool,
    chain_err: &mut ChainError,
    refusal: Error,
) {
    let returned = chain_err.record_local(refusal);
    if !has_next {
        chain_err.rate_limits.warn_all();
    }
    log_walk_on(
        target,
        has_next,
        &returned.refusal.unwrap_or_default(),
        &returned,
    );
}

/// WARN that the walk leaves `target` after `error`, naming whether it would
/// still dial a later chain entry. When none is left (the chain ends, the
/// walk's exclusions cover every later entry, or a refusal ended it) it also
/// names the error the request returns, which an earlier, higher-ranked
/// failure may be, and the last refusal the walk met, if any.
fn log_walk_on(
    target: &DispatchTarget,
    has_next: bool,
    error: &dyn std::fmt::Debug,
    returned: &Returned,
) {
    let model = sanitize_for_log(target.nickname.as_deref().unwrap_or(""));
    let state_key = sanitize_for_log(&target.state_key);
    let provider = target.provider_name.as_str();
    if has_next {
        tracing::warn!(provider, model = %model, state_key = %state_key, error = ?error, "fallback to next");
    } else {
        tracing::warn!(
            provider,
            model = %model,
            state_key = %state_key,
            error = ?error,
            returned_class = returned.class,
            returned_status = ?returned.status,
            returned_from = if returned.is_candidate { "this_attempt" } else { "earlier_attempt" },
            refusal = returned.refusal,
            "chain exhausted; no fallback target available; request will fail",
        );
    }
}

/// Whether the upstream answered `err` with a 429, whatever it classifies as.
const fn is_rate_limit(err: &Error) -> bool {
    matches!(err, Error::Upstream { status: 429, .. })
}

/// One attempt an upstream refused with a 429. Holds log text only, never
/// the error or the request.
struct HeldRateLimit {
    chain_idx: usize,
    provider: String,
    model: String,
    state_key: String,
    error: String,
    refused_at: Instant,
}

impl HeldRateLimit {
    fn warn(&self) {
        tracing::warn!(
            provider = self.provider.as_str(),
            model = %self.model,
            state_key = %self.state_key,
            status = 429_u16,
            error = %self.error,
            refused_ms_ago = u64::try_from(self.refused_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            "upstream error",
        );
    }
}

/// The 429s of one walk, one entry per refused attempt, held until the walk
/// knows whether a later target serves the request. Every entry is logged
/// once: when a target serves ([`Self::settle_served`]), else as a WARN ahead
/// of the exhausted-chain line or when the walk is dropped, which covers its
/// other ends and a caller that stops polling it.
#[derive(Default)]
pub(super) struct HeldRateLimits(Vec<HeldRateLimit>);

impl HeldRateLimits {
    fn hold(&mut self, chain_idx: usize, target: &DispatchTarget, err: &Error) {
        if !is_rate_limit(err) {
            return;
        }
        self.0.push(HeldRateLimit {
            chain_idx,
            provider: target.provider_name.clone(),
            model: sanitize_for_log(target.nickname.as_deref().unwrap_or("")),
            state_key: sanitize_for_log(&target.state_key),
            error: format!("{err:?}"),
            refused_at: Instant::now(),
        });
    }

    /// The chain entry at `served` answered: one INFO line for each earlier
    /// entry it stood in for, a WARN for each attempt it refused itself.
    fn settle_served(&mut self, served: usize) {
        let held = std::mem::take(&mut self.0);
        for attempts in held.chunk_by(|a, b| a.chain_idx == b.chain_idx) {
            let target = &attempts[0];
            if target.chain_idx == served {
                attempts.iter().for_each(HeldRateLimit::warn);
                continue;
            }
            tracing::info!(
                provider = target.provider.as_str(),
                model = %target.model,
                state_key = %target.state_key,
                status = 429_u16,
                refused_attempts = attempts.len(),
                "fallback to next",
            );
        }
    }

    fn warn_all(&mut self) {
        self.0.drain(..).for_each(|held| held.warn());
    }
}

impl Drop for HeldRateLimits {
    fn drop(&mut self) {
        self.warn_all();
    }
}

/// The walk's counts as the request observation records them.
fn walk_counts(walk: &RequestWalk) -> WalkCounts {
    let excluded = walk.excluded_by();
    WalkCounts::new(
        u64::from(walk.request_caused()),
        u64::from(excluded.endpoint),
        u64::from(excluded.model),
        u64::from(excluded.target),
        u64::from(excluded.probe_run),
    )
}

/// Whether the gate refused a target because its request limit is reached.
const fn is_limit_refusal(refusal: &Error) -> bool {
    matches!(
        refusal,
        Error::LocallyUnavailable {
            reason: EligibilityReason::RateLimited,
            ..
        }
    )
}

/// Count a target the gate refused before any attempt as one skip under the
/// refusal's reason.
fn tally_gate_skip(observation: Option<&RequestObservation>, refusal: &Error) {
    if let (Some(observation), Error::LocallyUnavailable { reason, .. }) = (observation, refusal) {
        observation.add_skip(*reason);
    }
}

pub(super) fn add_jitter(base: Duration, jitter_ms: u64) -> Duration {
    if jitter_ms == 0 {
        return base;
    }
    // Non-cryptographic jitter from the wall clock's sub-millisecond
    // bits. Suitable for retry-spreading; not for anything else.
    use std::time::SystemTime;
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u64);
    base.saturating_add(Duration::from_millis(nanos % jitter_ms))
}

pub(super) fn mul_duration(d: Duration, factor: f64) -> Duration {
    let nanos = d.as_nanos() as f64 * factor;
    Duration::from_nanos(nanos.min(u64::MAX as f64) as u64)
}

#[cfg(test)]
#[path = "skip_tally_tests.rs"]
mod skip_tally_tests;

#[cfg(test)]
#[path = "failure_scope_walk_tests.rs"]
mod failure_scope_walk_tests;

#[cfg(test)]
#[path = "rate_limit_walk_log_tests.rs"]
mod rate_limit_walk_log_tests;

#[cfg(test)]
#[path = "attempt_count_tests.rs"]
mod attempt_count_tests;

#[cfg(test)]
#[path = "request_limit_walk_tests.rs"]
mod request_limit_walk_tests;
