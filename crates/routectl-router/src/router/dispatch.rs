//! Dispatch retry state machine. Walks the resolved fallback chain
//! attempting each provider until one succeeds or all are exhausted,
//! retrying within a provider per `RetryPolicy` with exponential
//! backoff. Owns failure-class fallback/retry decisions, breaker
//! accounting, class-decision observability, context-reduction + auto-cache
//! injection, and forwarded-credential handling for both `complete` and
//! `stream`.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::stream::{BoxStream, StreamExt};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result,
    failure_class::{ClassifiedFailure, FailureClass, MatchedBy},
    sanitize_for_log, scan_caller_prefix_advisory,
};

use crate::config::{ResolvedTuning, RetryPolicy};
use crate::cost_gate::{cache_rules, emission_break_even_k};

use super::attempt_opening::AttemptOpening;
use super::cache_plan::AutoCacheRequestPlan;
use super::capability_observe::{EvidencePolicy, UntranslatedCapabilities};
use super::class_observe::{
    DispatchSurface, UpstreamFacts, class_label, matched_by_label, upstream_facts,
};
use super::dispatch_loop::{CommitCtx, Deadline, Exhaustion, SurfaceAdapter, complete_timed_out};
use super::feature_filter::emit_feature_unsupported;
use super::local_refusal::RefusalOrigin;
use super::outcome_rule::retry_cap_for;
use super::repair_budget::RepairBudget;
use super::runtime_gate::is_probe_request;
use super::stream_commit::{
    BreakerSlot, try_stream_with_first_content, wrap_with_breaker_accounting,
};
use super::stream_evidence::StreamEvidence;
use super::walk_state::RequestWalk;
use super::wire_response::declare_model_relabel;
use super::{DispatchMeta, DispatchTarget, Dispatched, DispatchedStream, Router, RouterOptions};

/// The one provider kind whose egress can represent the
/// OpenAI-Responses-dialect `reasoning.context` / `reasoning.mode`
/// sub-keys. Matches `ProviderEntry::kind_str`, so it round-trips with the
/// `kind = "..."` discriminant in the operator's provider table.
const RESPONSES_PROVIDER_KIND: &str = routectl_core::provider_kind::config::OPENAI_RESPONSES;

/// Whether `req` carries a Responses-dialect `reasoning.context` or
/// `reasoning.mode` under `provider_extras`. `summary` is excluded: the
/// Responses ingress translates a requested summary into the Anthropic
/// `thinking.display` carrier, and an egress that cannot honor it counts
/// the loss itself.
fn carries_responses_reasoning_dialect(req: &ChatRequest) -> bool {
    req.provider_extras
        .as_ref()
        .and_then(|v| v.as_object())
        .and_then(|o| o.get("reasoning"))
        .and_then(|v| v.as_object())
        .is_some_and(|m| m.contains_key("context") || m.contains_key("mode"))
}

/// Whether the target egress DROPS the Responses-dialect reasoning
/// sub-keys. An unknown / unresolved provider kind (the legacy direct
/// dispatch path) is treated as dropping, so the fidelity loss warns
/// rather than passing silently.
fn target_drops_responses_reasoning(provider_kind: Option<&str>) -> bool {
    provider_kind != Some(RESPONSES_PROVIDER_KIND)
}

/// The non-streaming surface: one `complete()` call per attempt, bounded by
/// the resolved `request_timeout_ms`, committed when the response arrives.
struct CompleteAdapter;

impl SurfaceAdapter for CompleteAdapter {
    type Output = ChatResponse;
    const SURFACE: DispatchSurface = DispatchSurface::Complete;

    fn admits(&self, _target: &DispatchTarget) -> bool {
        true
    }

    fn deadline(&self, tuning: &ResolvedTuning) -> Option<Deadline> {
        tuning
            .request_timeout_ms
            .value
            .map(|ms| Deadline::new(ms, complete_timed_out))
    }

    async fn invoke(
        &self,
        _target: &DispatchTarget,
        provider: Arc<dyn Provider>,
        req: ChatRequest,
    ) -> Result<ChatResponse> {
        provider.complete(req).await
    }

    fn on_commit(&self, ctx: CommitCtx<'_, '_>, mut resp: ChatResponse) -> ChatResponse {
        let CommitCtx {
            router,
            target,
            client_req,
            attempt_req,
            wire_tap,
            translation_report,
            learning,
            learn_dedupe,
            meta,
            ..
        } = ctx;
        // Internal served-provider stamp: never serialized to the client.
        // Overwrites the provider's own pre-stamp so a chain records the
        // configured provider name that actually served.
        resp.routectl_provider = Some(target.provider_name.clone());
        // The response echoes the client's requested model or alias, never
        // the served upstream id. Internal accounting keys off `DispatchMeta`.
        resp.model.clone_from(&client_req.model);
        declare_model_relabel(wire_tap);
        router.carry_response_check(target, attempt_req, wire_tap, meta);
        // A 2xx proves the capability is not rejected: clear any learned
        // negative this dispatch re-probed, and ride each clear out on the
        // meta so the ledger records it and a warm rebuild does not resurrect
        // the negative. Beta flags the engine's repair withheld settle first,
        // as rejections. A capability the egress withheld was never tested,
        // so it is not cleared.
        let untranslated = UntranslatedCapabilities::take_from(translation_report);
        // Then settle the replay carry, the envelope-field carry, and the
        // re-verification canary against this success.
        let evidence = learning.on_success(
            &untranslated,
            target,
            client_req,
            attempt_req,
            learn_dedupe,
            meta,
        );
        // The assembled response is complete evidence, so a missing shape
        // here is a real absence: suspects are admitted.
        if let Some(scope) = evidence {
            router.observe_response_evidence(
                scope,
                &resp,
                EvidencePolicy {
                    admit_suspect: true,
                },
                &mut meta.capability_observations,
            );
        }
        // Subscription-quota feed, the non-streaming half. The reading rides
        // on the assembled response, and a commit ends the walk, so the feed
        // fires exactly once per response. Keyed on the seat that ACTUALLY
        // served -- a fallback's reading describes the credential that
        // answered, not the home one. The streaming half is armed at the
        // stream arm.
        crate::quota::feed::feed_response(
            &router.quota_store,
            meta.served_seat
                .as_deref()
                .map(crate::quota::key::seat_key_for_served_identity)
                .as_ref(),
            &resp,
        );
        resp
    }

    fn exhausted(&self, exhaustion: Exhaustion<'_>) -> Error {
        exhaustion
            .chosen
            .unwrap_or_else(|| Error::UnknownAlias(exhaustion.alias.to_string()))
    }
}

/// The streaming surface: one upstream stream per attempt, committed at its
/// first CONTENT chunk and bounded until then by the resolved
/// `stream_first_byte_timeout_ms`. Leading content-free chunks are buffered
/// inside the attempt, so a failure before content still walks on. `opening`
/// is the caller's slot for each attempt's first-event opening usage, if any.
struct StreamAdapter {
    opening: Option<AttemptOpening>,
}

/// The expiry text of a stream's first-content deadline.
fn stream_first_content_timed_out(ms: u64) -> String {
    format!(
        "stream first-content timeout after {ms}ms; content-free leading \
         chunks (role opener, id/model metadata) do not satisfy the deadline"
    )
}

impl SurfaceAdapter for StreamAdapter {
    type Output = BoxStream<'static, Result<ChatChunk>>;
    const SURFACE: DispatchSurface = DispatchSurface::Stream;

    fn admits(&self, _target: &DispatchTarget) -> bool {
        true
    }

    fn deadline(&self, tuning: &ResolvedTuning) -> Option<Deadline> {
        tuning
            .stream_first_byte_timeout_ms
            .value
            .map(|ms| Deadline::new(ms, stream_first_content_timed_out))
    }

    async fn invoke(
        &self,
        target: &DispatchTarget,
        provider: Arc<dyn Provider>,
        req: ChatRequest,
    ) -> Result<Self::Output> {
        try_stream_with_first_content(
            &target.provider_name,
            &target.upstream,
            provider,
            req,
            self.opening.clone(),
        )
        .await
    }

    fn on_commit(&self, ctx: CommitCtx<'_, '_>, stream: Self::Output) -> Self::Output {
        let CommitCtx {
            router,
            target,
            client_req,
            attempt_req,
            wire_tap,
            translation_report,
            learning,
            learn_dedupe,
            meta,
            breaker_epoch,
        } = ctx;
        // The walk has already closed a half-open probe's breaker at first
        // content and left a healthy breaker's failure count alone: the
        // wrapped stream's breaker accounting below owns the tail, so
        // mid-stream errors of a debiting class still accumulate toward
        // `circuit_failures`.
        let policy = router.policy_for(&client_req.model);
        let is_probe = is_probe_request(client_req, &policy);
        let slot = router
            .state
            .get(target.state_key.as_str())
            .map(|state| BreakerSlot {
                state: state.clone(),
                state_key: target.state_key.clone(),
                epoch: breaker_epoch,
            });
        // First content proves the capability is not rejected: clear any
        // learned negative this dispatch re-probed, and ride each clear out on
        // the meta so the ledger records it and a warm rebuild does not
        // resurrect it. Beta flags the engine's repair withheld settle first,
        // as rejections. A capability the egress withheld was never tested,
        // so it is not cleared.
        let untranslated = UntranslatedCapabilities::take_from(translation_report);
        // Then settle the replay carry and the envelope-field carry against
        // this first content; a stream holds no canary. First content is not
        // the end of the response, so the evidence scope rides out on the
        // meta and the caller settles it once the stream has ended naturally.
        meta.stream_evidence = learning
            .on_success(
                &untranslated,
                target,
                client_req,
                attempt_req,
                learn_dedupe,
                meta,
            )
            .map(StreamEvidence::new);
        // Stamp the client-visible label on every Ok chunk (including the
        // terminal / usage-only chunk) before the breaker wrap. `Err` passes
        // through byte-for-byte unchanged.
        let label = client_req.model.clone();
        declare_model_relabel(wire_tap);
        router.carry_response_check(target, attempt_req, wire_tap, meta);
        let relabeled = stream
            .map(move |item| match item {
                Ok(mut chunk) => {
                    chunk.model = label.clone();
                    Ok(chunk)
                }
                Err(e) => Err(e),
            })
            .boxed();
        let folded = match &meta.stream_evidence {
            Some(evidence) => evidence.wrap(relabeled),
            None => relabeled,
        };
        wrap_with_breaker_accounting(
            folded,
            slot,
            target.provider_kind,
            // Subscription-quota feed, the STREAMING half. Streaming quota
            // rides the FIRST canonical chunk only, so it is lifted as the
            // chunk passes through the wrap -- before the caller renders it --
            // rather than at end-of-stream, where it is already gone. Keyed on
            // the seat that ACTUALLY served, exactly as the non-streaming arm is.
            crate::quota::feed::FirstChunkFeed::armed(
                router.quota_store.clone(),
                meta.served_seat
                    .as_deref()
                    .map(crate::quota::key::seat_key_for_served_identity),
            ),
            is_probe,
            policy.max_honored_retry_after(),
        )
    }

    fn exhausted(&self, exhaustion: Exhaustion<'_>) -> Error {
        exhaustion
            .chosen
            .unwrap_or_else(|| Error::UnknownAlias(exhaustion.alias.to_string()))
    }
}

impl Router {
    /// Advisory-only WARN when the region the CALLER marked cacheable carries
    /// per-request-volatile content (fresh ids/timestamps): such a prefix
    /// writes a fresh cache entry every request that is never re-read. Reads
    /// the ORIGINAL request (caller breakpoints only; auto-emit is routectl's
    /// own and exempt), mutates nothing, and never logs a raw value -- only
    /// the structural component, volatile kind, and breakpoint position.
    /// Edge-triggered: at most one WARN per process per (component, kind).
    pub(super) fn warn_volatile_in_caller_prefix(&self, req: &ChatRequest) {
        let advisory = scan_caller_prefix_advisory(req);
        if advisory.findings().is_empty() {
            return;
        }
        let mut warned = self.volatile_prefix_warned.lock();
        for finding in advisory.findings() {
            if warned.insert((finding.component(), finding.kind())) {
                tracing::warn!(
                    component = finding.component().as_str(),
                    volatile_kind = finding.kind().as_str(),
                    breakpoint_position = ?finding.breakpoint_position(),
                    "cache_volatile_in_caller_prefix",
                );
            }
        }
    }

    /// Fidelity WARN when the target this dispatch is about to hit cannot
    /// represent the Responses-dialect `reasoning.context` / `reasoning.mode`
    /// the request carries. Reads the per-target (post-overlay) clone at the
    /// dispatch point, so it is accurate for the target actually used: a
    /// Responses primary that fails over to a non-Responses fallback warns,
    /// a Responses-only success does not. `warned` is a stack-local owned by
    /// the chain loop, making this at most one WARN per client request across
    /// same-provider retries and fallback hops. Logs no field values.
    pub(super) fn warn_dropped_reasoning_dialect(
        provider_name: &str,
        provider_kind: Option<&str>,
        attempt_req: &ChatRequest,
        warned: &mut bool,
    ) {
        if *warned
            || !target_drops_responses_reasoning(provider_kind)
            || !carries_responses_reasoning_dialect(attempt_req)
        {
            return;
        }
        *warned = true;
        tracing::warn!(
            provider = %routectl_core::sanitize_for_log(provider_name),
            "reasoning context/mode dropped: representable only on the OpenAI Responses egress"
        );
    }

    /// Complete a non-streaming request with default options, returning
    /// only the dispatch result.
    pub async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.complete_with_options(req, RouterOptions::default())
            .await
            .result
    }

    /// Complete a non-streaming request, returning the result paired with
    /// its router-scoped dispatch metadata.
    #[must_use]
    #[tracing::instrument(skip_all, fields(alias = %sanitize_for_log(&req.model)))]
    pub async fn complete_with_options(&self, req: ChatRequest, opts: RouterOptions) -> Dispatched {
        let mut meta = DispatchMeta::for_alias(&req.model);
        // Reactive-repair ceiling for THIS client request, declared outside the
        // walk so the draws it spent are read once on every exit of it.
        let mut repair_budget = RepairBudget::per_request();
        let mut walk = RequestWalk::new();
        let observation = req.routectl_internal.observation.clone();
        let result = Box::pin(self.run_walk(
            CompleteAdapter,
            req,
            opts,
            &mut meta,
            &mut repair_budget,
            &mut walk,
        ))
        .await;
        self.finish_dispatch(
            &meta,
            &repair_budget,
            &walk,
            DispatchSurface::Complete,
            observation.as_ref(),
        );
        Dispatched { meta, result }
    }

    /// Stream a request with default options, returning only the dispatch
    /// result.
    pub async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.stream_with_options(req, RouterOptions::default())
            .await
            .result
    }

    /// Streaming counterpart. Fallback only happens BEFORE the first
    /// CONTENT chunk reaches the client; once the upstream has emitted
    /// content, mid-stream errors propagate. Leading content-free chunks
    /// (a `delta.role` opener, id/model metadata) are buffered and do not
    /// commit the provider. Gate checks (rate limit / breaker) run before
    /// the upstream is touched.
    #[must_use]
    #[tracing::instrument(skip_all, fields(alias = %sanitize_for_log(&req.model)))]
    pub async fn stream_with_options(
        &self,
        req: ChatRequest,
        opts: RouterOptions,
    ) -> DispatchedStream {
        let mut meta = DispatchMeta::for_alias(&req.model);
        // See `complete_with_options`: the ceiling outlives the walk so its
        // spend is read once on every exit.
        let mut repair_budget = RepairBudget::per_request();
        let mut walk = RequestWalk::new();
        let observation = req.routectl_internal.observation.clone();
        let adapter = StreamAdapter {
            opening: opts.attempt_opening.clone(),
        };
        let result =
            Box::pin(self.run_walk(adapter, req, opts, &mut meta, &mut repair_budget, &mut walk))
                .await;
        self.finish_dispatch(
            &meta,
            &repair_budget,
            &walk,
            DispatchSurface::Stream,
            observation.as_ref(),
        );
        DispatchedStream { meta, result }
    }

    /// Observability seam at the router's class-decision point. Bumps the
    /// fail-closed-unknown / feature-unsupported counters, emits the stable
    /// FeatureUnsupported event when applicable, and emits exactly one
    /// class-decision event (DEBUG, or WARN on an Unknown-classified
    /// upstream outcome). Called from BOTH dispatch error arms with only
    /// safe, structured facts -- never the error body / Display string.
    /// `cf` is the classification every other consumer already acted on.
    #[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
    pub(super) fn emit_class_observability(
        &self,
        err: &Error,
        cf: &ClassifiedFailure,
        original_class: &FailureClass,
        surface: DispatchSurface,
        provider: &str,
        target: &DispatchTarget,
        fallback: bool,
        policy: &RetryPolicy,
        debit: bool,
        is_probe: bool,
        is_forwarded: bool,
        refusal_origin: &RefusalOrigin,
    ) {
        if let Some(reason) = err.refusal_reason() {
            self.count_local_refusal(refusal_origin, target, reason);
        }
        let facts = upstream_facts(err);
        let model = target.nickname.as_deref().unwrap_or("");
        match &cf.class {
            FailureClass::FeatureUnsupported { capability } => {
                self.metrics.incr_feature_unsupported();
                emit_feature_unsupported(
                    provider,
                    target.provider_kind,
                    model,
                    capability,
                    &facts,
                    cf.matched_by,
                    surface,
                    is_forwarded,
                );
            }
            FailureClass::Unknown if facts.status.is_some() => {
                self.metrics.incr_unknown_failure_classification();
            }
            // The window gate runs during chain construction, strictly
            // before dispatch -- so every target reaching this arm cleared
            // the gate. Paired with the gate's own skip counter.
            FailureClass::ContextWindow => {
                self.metrics.incr_context_window_overflow();
            }
            _ => {}
        }
        emit_class_decision(&ClassDecisionObs {
            provider,
            model,
            surface,
            original_class,
            effective_class: &cf.class,
            matched_by: cf.matched_by,
            facts,
            fallback,
            retry_cap: retry_cap_for(&cf.class, policy),
            hard_retry_cap: policy.hard_retry_cap(),
            debit,
            is_probe,
            is_forwarded,
        });
    }

    /// Resolve the retry policy for the wire `model` field. v0.6.0
    /// removed per-alias retry overrides; the only retry policy is
    /// the top-level `[retry]` table. Pre-v0.6.0 each `[aliases.X]`
    /// could carry a `[aliases.X.retry]` sub-table; that surface was
    /// dropped when `[aliases]` collapsed into a flat
    /// wire-string -> nickname-or-chain map. Operators wanting
    /// different retry behavior per target can split routes into
    /// distinct `[providers.X]` entries (timeouts) or use
    /// per-error-class caps in `[retry]`. The `model` argument is
    /// retained for forward-compat: a future per-model retry surface
    /// would key off this value.
    pub(super) fn policy_for(&self, _model: &str) -> RetryPolicy {
        self.config.retry.clone()
    }

    /// Whether `req` is an availability probe under the retry policy its
    /// dispatch would use: `max_tokens` set and at or below the configured
    /// `probe_max_tokens`.
    pub fn is_probe(&self, req: &ChatRequest) -> bool {
        is_probe_request(req, &self.policy_for(&req.model))
    }

    /// Should BOTH auto-cache markers be withheld from this target because
    /// the session's measured per-turn reuse cannot pay the write premium?
    ///
    /// Consulted ONCE per chain entry, immediately before
    /// `apply_auto_cache_placement` and above the same-target retry loop, so
    /// every retry of one target dispatches byte-identical bytes while a
    /// fallback target re-evaluates against ITS own rules and triple. The
    /// verdict is per-(session, provider_kind, served nickname),
    /// which is why it is passed as an argument rather than stored on
    /// `AutoCacheRequestPlan` (whose facts are target-invariant).
    ///
    /// Every branch fails toward EMIT -- the direction that preserves the
    /// previously-shipped auto-emission behavior and can only cost a wasted
    /// write premium, never lost output.
    /// The short-circuits are ordered cheapest-first and all of them read
    /// fields already in hand, so an ineligible dispatch allocates nothing:
    ///
    /// 1. `[cache] k_gated_emission` off (the default) -- no consultation at
    ///    all, so the marker-emission behavior is preserved exactly.
    /// 2. the request carries caller breakpoints -- placement defers for its
    ///    own reason and this gate must not shadow that token.
    /// 3. the global auto-emit switch is off -- likewise.
    /// 4. no inbound session key -- there is no triple to accumulate reuse
    ///    against, so no evidence can exist.
    /// 5. no served nickname -- the sample write skips such a target
    ///    entirely, so its window is permanently cold.
    ///
    /// Only then is the K triple built and the estimator consulted. The
    /// numeric compare is additionally gated on `may_suppress` (Calibrated
    /// only) and on the provider kind's [`CacheRules`] having a finite
    /// emission break-even: an auto-cacher, a premium-free kind, or a kind
    /// with no rules (Gemini) never suppresses.
    pub(super) fn k_emission_suppressed(
        &self,
        plan: &AutoCacheRequestPlan,
        target: &DispatchTarget,
        session_key: Option<&str>,
    ) -> bool {
        if !self.config.cache.k_gated_emission
            || plan.has_caller_breakpoints
            || !plan.global_auto_emit_enabled
        {
            return false;
        }
        let (Some(session_key), Some(served_model)) = (session_key, target.nickname.as_deref())
        else {
            return false;
        };

        let Some(rules) = target.provider_kind.and_then(cache_rules) else {
            return false;
        };
        let Some(break_even) = emission_break_even_k(&rules) else {
            return false;
        };

        let key = k_query_key(Some(session_key), target.provider_kind, served_model);
        let estimate = self.k_estimator.estimate(&key.query(
            Duration::from_secs(u64::from(rules.ttl_seconds)),
            SystemTime::now(),
        ));
        may_suppress(&estimate) && estimate.k_floor < break_even
    }
}

/// The single (session_key, provider_kind, served_model) triple every K
/// window is written and read under.
///
/// Constructed by [`k_query_key`] and projected to whichever side's type the
/// caller needs: [`KQueryKey::query`] for a read
/// ([`crate::k_estimator::KQuery`]), [`KQueryKey::store_key`] for a write
/// ([`crate::k_estimator::KSessionKey`]). Both projections read the SAME
/// three fields, so the write triple and the read triple cannot drift apart
/// field-by-field.
///
/// The model dimension is the served NICKNAME, never the upstream wire id. A
/// mis-keyed read does not fail loudly -- it silently returns another
/// triple's window, or a permanent `Cold`.
pub(super) struct KQueryKey<'a> {
    session_key: Option<&'a str>,
    provider_kind: &'a str,
    served_model: &'a str,
}

/// Derive the K triple for one dispatch.
///
/// `provider_kind` is `None` for a target that never stamped one; it
/// normalizes to `""` so the read side keys deterministically rather than
/// skipping the store. `session_key` is `None` for a keyless request: a read
/// under it is `Cold` by construction and a write is skipped, because there
/// is no stable identity to accumulate against.
pub(super) const fn k_query_key<'a>(
    session_key: Option<&'a str>,
    provider_kind: Option<&'a str>,
    served_model: &'a str,
) -> KQueryKey<'a> {
    KQueryKey {
        session_key,
        provider_kind: match provider_kind {
            Some(kind) => kind,
            None => "",
        },
        served_model,
    }
}

impl<'a> KQueryKey<'a> {
    /// Project to the read-side estimator query. `ttl` and `now` are
    /// per-consult inputs, not part of the triple's identity.
    pub(super) const fn query(
        &self,
        ttl: Duration,
        now: SystemTime,
    ) -> crate::k_estimator::KQuery<'a> {
        crate::k_estimator::KQuery {
            session_key: self.session_key,
            provider_kind: self.provider_kind,
            model: self.served_model,
            ttl,
            now,
        }
    }

    /// Project to the write-side store key. `None` for a keyless request --
    /// the caller has nothing to record against.
    pub(super) fn store_key(&self) -> Option<crate::k_estimator::KSessionKey> {
        Some(crate::k_estimator::KSessionKey {
            session_key: self.session_key?.to_string(),
            provider_kind: self.provider_kind.to_string(),
            model: self.served_model.to_string(),
        })
    }
}

/// Is this estimate's numeric `k_floor` actionable at all?
///
/// True only for `Confidence::Calibrated`. `Low` force-clamps `k_floor` to
/// `0.0` (`k_estimator::default_impl`'s thin-sample clamp) and `Cold`
/// reports an all-zero default, so a bare numeric compare against a
/// break-even K would read those clamps as real evidence of no reuse and
/// suppress every thin-sampled or unseen session. Gating on the confidence
/// class first makes "estimator not calibrated -> do not act" one branch
/// rather than a comparison every caller has to remember to guard.
pub(super) fn may_suppress(estimate: &crate::k_estimator::KEstimate) -> bool {
    estimate.confidence == crate::k_estimator::Confidence::Calibrated
}

/// Safe, structured inputs for the per-arm class-decision observability
/// event. Carries only already-structured facts: NEVER a body, prompt,
/// header, token, or the [`Error`] Display/Debug string.
struct ClassDecisionObs<'a> {
    provider: &'a str,
    model: &'a str,
    surface: DispatchSurface,
    /// The classifier's decision.
    original_class: &'a FailureClass,
    /// The class every downstream consumer (predicates, debit, this
    /// event) actually acted on.
    effective_class: &'a FailureClass,
    /// How the classification was decided.
    matched_by: MatchedBy,
    facts: UpstreamFacts<'a>,
    fallback: bool,
    retry_cap: u32,
    /// The policy-wide hard ceiling on same-provider attempts. Invariant:
    /// `hard_retry_cap >= retry_cap` for every class, since the ceiling
    /// folds the per-class overlay. Emitted alongside `retry_cap` so a
    /// drift between the logged cap and the enforced one is visible.
    hard_retry_cap: u32,
    debit: bool,
    is_probe: bool,
    is_forwarded: bool,
}

/// Emit exactly one structured event per error-arm pass at the point the
/// class decision is settled. DEBUG normally; WARN when the classifier
/// failed closed (`FailureClass::Unknown`) on a real upstream outcome --
/// a silent fail-closed-unknown on a genuine upstream response would hide
/// a gap in the status map / token vocabulary. Safe dimensions only.
fn emit_class_decision(obs: &ClassDecisionObs<'_>) {
    let unknown_upstream =
        matches!(obs.effective_class, FailureClass::Unknown) && obs.facts.status.is_some();
    if unknown_upstream {
        tracing::warn!(
            provider = obs.provider,
            model = obs.model,
            surface = obs.surface.as_str(),
            status = ?obs.facts.status,
            upstream_type = obs.facts.upstream_type.unwrap_or(""),
            original_class = class_label(obs.original_class),
            effective_class = class_label(obs.effective_class),
            matched_by = matched_by_label(obs.matched_by),
            fallback = obs.fallback,
            retry_cap = obs.retry_cap,
            hard_retry_cap = obs.hard_retry_cap,
            debit = obs.debit,
            is_probe = obs.is_probe,
            is_forwarded = obs.is_forwarded,
            "unknown failure classification on upstream outcome (fail-closed)",
        );
    } else {
        tracing::debug!(
            provider = obs.provider,
            model = obs.model,
            surface = obs.surface.as_str(),
            status = ?obs.facts.status,
            upstream_type = obs.facts.upstream_type.unwrap_or(""),
            original_class = class_label(obs.original_class),
            effective_class = class_label(obs.effective_class),
            matched_by = matched_by_label(obs.matched_by),
            fallback = obs.fallback,
            retry_cap = obs.retry_cap,
            hard_retry_cap = obs.hard_retry_cap,
            debit = obs.debit,
            is_probe = obs.is_probe,
            is_forwarded = obs.is_forwarded,
            "router failure class decision",
        );
    }
}

#[cfg(test)]
thread_local! {
    static CALIBRATION_STAMPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Count one pre-dispatch calibration stamp on this thread. Stamping a target
/// again on a retry writes the value it already holds, so only a count can
/// show it.
#[cfg(test)]
pub(super) fn tally_calibration_stamp() {
    CALIBRATION_STAMPS.with(|stamps| stamps.set(stamps.get() + 1));
}

/// Read this thread's stamp count and reset it. Thread-local, so the dispatch
/// under test needs a current-thread runtime.
#[cfg(test)]
pub(super) fn take_calibration_stamps() -> u32 {
    CALIBRATION_STAMPS.with(std::cell::Cell::take)
}

#[cfg(test)]
use std::collections::BTreeMap;

#[cfg(test)]
use routectl_core::{
    CacheControl, RefusalReason,
    cache_control::MAX_BREAKPOINTS,
    context_reduction::{ReductionDelta, ReductionOutcome, apply_json_minify},
};

#[cfg(test)]
use std::time::Instant;

#[cfg(test)]
use super::cache_plan::{
    CacheInjection, CacheTargetGates, apply_auto_cache_placement, place_front_marker,
};
#[cfg(test)]
use super::dispatch_loop::reduction_strategy_token;
#[cfg(test)]
use crate::config::CacheCapability;
#[cfg(test)]
use crate::config::{AliasValue, Config};
#[cfg(test)]
use crate::resolved::ResolvedModel;

#[cfg(test)]
#[path = "content_commit_boundary_tests.rs"]
mod content_commit_boundary_tests;

#[cfg(test)]
#[path = "precontent_guard_tests.rs"]
mod precontent_guard_tests;

#[cfg(test)]
#[path = "context_reduction_dispatch_tests.rs"]
mod context_reduction_dispatch_tests;

#[cfg(test)]
#[path = "k_query_key_tests.rs"]
mod k_query_key_tests;

#[cfg(test)]
#[path = "k_gated_emission_tests.rs"]
mod k_gated_emission_tests;

#[cfg(test)]
#[path = "calibration_evidence_tests.rs"]
mod calibration_evidence_tests;

#[cfg(test)]
#[path = "observability_seam_tests.rs"]
mod observability_seam_tests;

#[cfg(test)]
#[path = "auth_failure_recovery_tests.rs"]
mod auth_failure_recovery_tests;

#[cfg(test)]
#[path = "forwarded_auth_terminal_tests.rs"]
mod forwarded_auth_terminal_tests;

#[cfg(test)]
#[path = "forwarded_coexistence_tests.rs"]
mod forwarded_coexistence_tests;

#[cfg(test)]
#[path = "auto_emit_cache_control_tests.rs"]
mod auto_emit_cache_control_tests;

#[cfg(test)]
#[path = "capability_acceptance_tests.rs"]
mod capability_acceptance_tests;

#[cfg(test)]
#[path = "capability_mixed_evidence_tests.rs"]
mod capability_mixed_evidence_tests;

#[cfg(test)]
#[cfg(feature = "openai-responses")]
#[path = "replay_degradation_observability_tests.rs"]
mod replay_degradation_observability_tests;

#[cfg(test)]
#[path = "reasoning_drop_warn_tests.rs"]
mod reasoning_drop_warn_tests;

#[cfg(test)]
#[path = "opening_usage_fallback_tests.rs"]
mod opening_usage_fallback_tests;

#[cfg(test)]
#[path = "translation_report_learn_tests.rs"]
mod translation_report_learn_tests;

#[cfg(test)]
#[path = "refusal_fallback_tests.rs"]
mod refusal_fallback_tests;
