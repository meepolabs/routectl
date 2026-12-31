//! Capability pre-filter + strip-interceptor application.

use std::ops::ControlFlow;
use std::time::Instant;

use routectl_core::capability::{MODEL_ACCESS, WEB_SEARCH, normalize_capability_key};
use routectl_core::failure_class::MatchedBy;
use routectl_core::tool_def::FreeformLoss;
use routectl_core::wire_check::{EditSite, EgressKind};
use routectl_core::{ChatRequest, Error, RefusalReason, Result, ToolDef, sanitize_for_log};

use crate::capability_precedence::{
    CellContext, Layer, LearnedInput, OpenCell, Resolution, Routing, Stage, Wire, resolve_open,
    resolve_operator,
};
use crate::capability_strip::{Outcome, RequestInterceptor, StripContext, StripInterceptor};
use crate::feature_keys::{
    FREEFORM_KEYS, SearchDelivery, SearchNeed, freeform_withheld, hosted_search_keys,
    search_delivery, search_need, sends_search,
};
use crate::field_capability::capability_key_is_field_verdict;
use crate::learned_capability::{BetaLaneReading, ProbeClaim};

use crate::field_verdict_value::VerdictValue;

use super::class_observe::{DispatchSurface, UpstreamFacts, matched_by_label};
use super::edit_declare::{declare_learned_strip, strip_before};
use super::field_repair::{
    CeilingFit, ceiling_fit, emitted_max_tokens, grounded_field_feature_keys, max_tokens_path,
};
use super::overlays::apply_layered_overlays;
use super::search_repair::{
    leave_out_and_declare, leave_out_search, names_a_search_key, requires_search,
};
use super::{DispatchTarget, ProbeAdmission, Router};

/// A request feature key (e.g. `web_search`, `structured_output`). Same
/// vocabulary as `crate::feature_keys`; aliased here so the feature
/// filter's decision seam reads at the right level of intent.
type FeatureKey = String;

/// What flagged a feature as unsupported for a target. The feature
/// filter's decision site returns this so the skip log can name the
/// source, and so the filter loop can tell a hard override drop from a
/// soft learned de-prioritization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FilterSource {
    /// Matched a route-away `[capability.overrides.<spec>].unsupported`
    /// entry.
    Override,
    /// Matched a non-expired acting negative in the learned-capability
    /// registry. A soft signal: the target is de-prioritized to the tail,
    /// never hard-dropped.
    Learned,
}

impl FilterSource {
    /// Stable lowercase token for the skip-log `source` field. The
    /// `"learned"` and `"override"` tokens are a CONTRACT
    /// consumed by downstream features (action dispatch, doctor labels, the
    /// future status endpoint).
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::Learned => "learned",
        }
    }
}

/// What a dispatch loop must do after the per-attempt strip interceptor
/// runs. The three dispatch paths map this onto their own control flow
/// (return / continue / advance-seat).
#[derive(Debug)]
pub(super) enum StripDecision {
    /// Nothing to reject: proceed to dispatch `attempt_req` (either
    /// untouched or with the droppable capability stripped in place).
    Proceed,
    /// The post-strip check found a strip-created hazard; the request was
    /// restored to its pre-strip bytes. Do not dispatch it -- route away
    /// for this attempt as an ordinary route-away verdict would.
    RouteAway(Error),
}

impl Router {
    /// Filter the resolved chain by request features. An entry whose
    /// provider- or model-scoped `[capability.overrides]` `unsupported`
    /// list intersects the request feature set is dropped with a DEBUG
    /// log (tagging the matching source); a learned negative demotes the
    /// entry to a tail instead.
    ///
    /// No-ops when `features` is empty (no built-in tool in the
    /// request -> nothing to filter against). Returns
    /// `Error::NotImplemented` only when the input chain was non-empty,
    /// at least one feature is in the request, AND every entry got
    /// filtered out -- the architect's "terminal empty-chain" path. A
    /// chain that was empty before filtering surfaces via the existing
    /// `Err(Error::UnknownAlias(...))` path on `dispatch_chain`.
    ///
    /// On an inference `surface`, a feature every target refuses outright
    /// fails the request with `Error::CapabilityUnsupportedEverywhere`
    /// before the claiming pass runs (see
    /// [`Self::refuse_if_excluded_everywhere`]).
    ///
    /// `facts` is what the request says beyond its feature keys: learned field
    /// refusals that pre-flight repairs before sending, and a learned output
    /// ceiling the explicit limit fits (see [`ExplicitLimit`]), leave the
    /// target in place. A hosted web search a target's body leaves out is not
    /// a feature that target must support, nor is a freeform tool, or the
    /// choice lost with it, that no usable target sends.
    ///
    /// On an inference `surface` two more rules hold for a target that is not
    /// sent the request's hosted web search. When the client requires search
    /// the target is removed first, since it could answer without one
    /// ([`Self::keep_targets_sent_a_required_search`]). When the request
    /// offers nothing but search it is tried after the targets that are sent
    /// it, ahead of the learned tail.
    pub(super) fn filter_chain_for_request(
        &self,
        chain: Vec<DispatchTarget>,
        features: &[String],
        mut facts: RequestFacts<'_>,
        alias: &str,
        surface: DispatchSurface,
        admissions: &mut Vec<ProbeAdmission>,
    ) -> Result<Vec<DispatchTarget>> {
        if features.is_empty() || chain.is_empty() {
            return Ok(chain);
        }
        let is_inference = !matches!(surface, DispatchSurface::CountTokens);
        let resolved = chain.len();
        let chain = if is_inference {
            self.keep_targets_sent_a_required_search(chain, &facts, alias, surface)?
        } else {
            chain
        };
        let is_search_short = chain.len() < resolved;
        facts.freeform_sent = self.freeform_keys_sent(&chain, features, &facts);
        let facts = &facts;
        self.refuse_if_excluded_everywhere(&chain, features, facts, alias, surface)?;
        // SOFT-DROP: an override `unsupported` match hard-drops the
        // target; a learned match moves it to a de-prioritized tail. The
        // result is [supported...] ++ [learned tail]; original chain order
        // is preserved within each bucket.
        let mut supported: Vec<DispatchTarget> = Vec::with_capacity(chain.len());
        let mut learned_tail: Vec<DispatchTarget> = Vec::new();
        let mut without_search: Vec<DispatchTarget> = Vec::new();
        let mut route_aways: Vec<(String, String, FilterSource)> = Vec::new();
        let mut dropped_for: Vec<String> = Vec::new();
        let mut dropped: Vec<DispatchTarget> = Vec::new();
        for mut target in chain {
            let mut strip_keys: Vec<String> = Vec::new();
            match self.unsupported_feature_for_target_within(
                &target,
                features,
                facts,
                admissions,
                &mut strip_keys,
            ) {
                None => {
                    // Strip-in-place verdict: every acting negative on this
                    // target is a droppable, non-pinned capability, so it
                    // STAYS in `supported` (no tail demotion) carrying the
                    // sorted normalized keys the interceptor will strip.
                    if !strip_keys.is_empty() {
                        target.strip_capabilities = std::sync::Arc::from(strip_keys);
                    }
                    if is_inference && facts.misses_its_only_tool(&target) {
                        without_search.push(target);
                    } else {
                        supported.push(target);
                    }
                }
                Some((feature, FilterSource::Learned)) => {
                    // The route_away event is deferred until the final chain
                    // shape is known: its level distinguishes "an alternative
                    // remains" (DEBUG) from "the request survives only on the
                    // tail" (WARN).
                    route_aways.push((target.state_key.clone(), feature, FilterSource::Learned));
                    if !strip_keys.is_empty() {
                        target.strip_capabilities = std::sync::Arc::from(strip_keys);
                    }
                    learned_tail.push(target);
                }
                Some((feature, source)) => {
                    tracing::debug!(
                        provider = %routectl_core::sanitize_for_log(&target.provider_name),
                        model = %routectl_core::sanitize_for_log(
                            target.nickname.as_deref().unwrap_or("")
                        ),
                        capability_key = %feature,
                        source = %source.as_str(),
                        "target skipped: capability in an unsupported override",
                    );
                    dropped.push(target);
                    dropped_for.push(feature);
                }
            }
        }
        supported.append(&mut without_search);
        // NotImplemented fires ONLY when override `unsupported` entries
        // hard-dropped every entry (nothing survived, not even the de-prioritized tail).
        if supported.is_empty() && learned_tail.is_empty() {
            if is_search_short && dropped_for.iter().all(|key| names_a_search_key(key)) {
                return Err(self.excluded_everywhere(
                    WEB_SEARCH,
                    lanes_of(&dropped, WEB_SEARCH),
                    alias,
                    surface,
                ));
            }
            let feature_list = features
                .iter()
                .filter(|feature| {
                    dropped_for.contains(feature)
                        || (is_search_short && names_a_search_key(feature))
                })
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            tracing::warn!(
                alias = %sanitize_for_log(alias),
                features = %sanitize_for_log(&feature_list),
                "alias chain filtered to empty by unsupported overrides; \
                 no provider in chain supports the requested features",
            );
            return Err(Error::NotImplemented(
                alias.to_string(),
                format!("no provider in chain supports features: {feature_list}"),
            ));
        }
        // Route-away observability: each tail demotion emits one route_away
        // event tagged with its source. DEBUG
        // while a supported alternative remains; WARN when the chain
        // survives ONLY via the de-prioritized tail (the route-away floor).
        // Capability TOKEN + state_key only -- never a request body.
        let tail_only = supported.is_empty();
        if tail_only {
            self.metrics.incr_d17_tail();
        }
        for (state_key, capability_key, source) in route_aways {
            if tail_only {
                tracing::warn!(
                    event = "route_away",
                    state_key = %sanitize_for_log(&state_key),
                    capability_key = %capability_key,
                    source = %source.as_str(),
                    "capability negative routed this target away; request \
                     survives only via the de-prioritized tail",
                );
            } else {
                tracing::debug!(
                    event = "route_away",
                    state_key = %sanitize_for_log(&state_key),
                    capability_key = %capability_key,
                    source = %source.as_str(),
                    "capability negative de-prioritized this target to the tail",
                );
            }
        }
        supported.extend(learned_tail);
        Ok(supported)
    }

    /// Remove every target that is not sent a web search the client requires:
    /// such a target could answer without one, so it is no last resort. Fails
    /// the request when none is left. Reads no learned state, so it holds with
    /// and without a restriction and runs before any re-probe is claimed.
    fn keep_targets_sent_a_required_search(
        &self,
        chain: Vec<DispatchTarget>,
        facts: &RequestFacts<'_>,
        alias: &str,
        surface: DispatchSurface,
    ) -> Result<Vec<DispatchTarget>> {
        let Some(req) = facts.req else {
            return Ok(chain);
        };
        let (kept, removed): (Vec<_>, Vec<_>) = chain.into_iter().partition(|target| {
            target.wire().search_need(req) != Some(SearchNeed::Required)
                || target.wire().sends_search(req)
        });
        for target in &removed {
            tracing::debug!(
                provider = %sanitize_for_log(&target.provider_name),
                model = %sanitize_for_log(target.nickname.as_deref().unwrap_or("")),
                capability_key = WEB_SEARCH,
                "target skipped: it cannot be sent the web search the request requires",
            );
        }
        if kept.is_empty() {
            let lanes = lanes_of(&removed, WEB_SEARCH);
            return Err(self.excluded_everywhere(WEB_SEARCH, lanes, alias, surface));
        }
        Ok(kept)
    }

    /// Whether a refusal of the hosted web search behind `feature` on `target`
    /// is answered by leaving the search out of `req`: the target is sent it,
    /// the turn runs without it there, and the operator does not insist on it.
    /// Leaving it out removes every search tool, so an operator's `essential`
    /// or `force_supported` on any search key holds for the whole request.
    pub(super) fn may_leave_out_search(
        &self,
        target: &DispatchTarget,
        req: &ChatRequest,
        feature: &str,
    ) -> bool {
        let kind = target.provider_kind.unwrap_or("");
        target.search_delivery(req, feature) == Some(SearchDelivery::Sent)
            && target.wire().search_need(req) == Some(SearchNeed::Optional)
            && !(self.config.capability.essential.iter()).any(|key| names_a_search_key(key))
            && !hosted_search_keys(req)
                .iter()
                .any(|key| self.override_forces_supported(target, key, kind))
    }

    /// The single decision site for "is any requested feature
    /// unsupported for this target, and by which source". Returns the
    /// strongest `(feature, source)` or `None` if the target keeps its place.
    ///
    /// This gathers each feature's inputs and maps the precedence seam's
    /// [`Resolution`] onto the filter's outputs; every precedence decision
    /// is the seam's ([`resolve_operator`], then [`resolve_open`]).
    ///
    /// The operator stage runs over EVERY feature before any learned read, so
    /// an override drop, a `force_supported` mask or a pinned beta key never
    /// reaches the claiming read and never flips `in_flight`. A pinned
    /// feature key stays open (the pin only rules out strip), so it still
    /// reads, and a lapsed negative on it still re-probes.
    ///
    /// The learned read is admission-bearing: a lapsed negative whose
    /// re-probe slot this caller claims counts the probe attempt and lands in
    /// `admissions` so the dispatch path can settle it. Every open feature is
    /// read, so no admission is dropped by an earlier feature's verdict.
    ///
    /// Mapping: a learned tail demotes the whole target with `strip_keys`
    /// left empty (a target is never half-stripped); otherwise every
    /// strip-in-place feature lands in `strip_keys` (sorted, normalized). A
    /// tail on [`MODEL_ACCESS`] alone keeps the strips: it says nothing about
    /// what the request carries. A strip the operator's own setting asks for
    /// holds on a demoted target too.
    ///
    /// A learned tail is set aside in two cases, and no operator decision is
    /// touched by either:
    ///
    /// - the explicit limit fits the target's own valid learned ceiling, so
    ///   that verdict says nothing about this request;
    /// - every tail is a field refusal and pre-flight leaves none of them on
    ///   the request before sending
    ///   ([`Self::preflight_answers_every_refusal`]), so the target serves
    ///   without them.
    ///
    /// A hosted web search key the target's body does not carry is skipped. A
    /// freeform tool or a forced choice the body leaves out still resolves,
    /// from a read that claims no re-probe: this target's answer could not
    /// settle one.
    fn unsupported_feature_for_target_within(
        &self,
        target: &DispatchTarget,
        features: &[FeatureKey],
        facts: &RequestFacts<'_>,
        admissions: &mut Vec<ProbeAdmission>,
        strip_keys: &mut Vec<String>,
    ) -> Option<(FeatureKey, FilterSource)> {
        let open = match self.operator_stage(target, features, facts) {
            ControlFlow::Break(dropped) => return Some((dropped.clone(), FilterSource::Override)),
            ControlFlow::Continue(open) => open,
        };
        let now = Instant::now();
        let mut resolved: Vec<(&FeatureKey, Resolution)> = open
            .into_iter()
            .map(|(feature, ctx, stage)| {
                let cell = match stage {
                    Stage::Decided(decided) => return (feature, decided),
                    Stage::Open(cell) => cell,
                };
                let learned = if facts.leaves_out(target, feature) {
                    self.peeked_learned_input(target, feature, cell, now)
                } else {
                    self.learned_input_for(target, feature, ctx, cell, admissions, now)
                };
                let resolution = resolve_open(learned, None, cell);
                let fits = resolution.routing() == Routing::Tail
                    && facts.limit.as_ref().is_some_and(|limit| {
                        limit.names(feature) && self.limit_fits_learned_ceiling(target, limit, now)
                    });
                if fits {
                    (feature, resolve_open(None, None, cell))
                } else {
                    (feature, resolution)
                }
            })
            .collect();
        if self.preflight_answers_every_refusal(target, &resolved, facts, now) {
            resolved.retain(|(feature, resolution)| {
                !capability_key_is_field_verdict(feature) || resolution.routing() != Routing::Tail
            });
        }
        map_resolutions(&resolved, target.provider_kind, strip_keys)
    }

    /// Whether every learned tail among `resolved` is a field refusal, and
    /// pre-flight leaves none of them on the request before sending.
    ///
    /// Reads the request as this target would be sent it, overlays and strips
    /// included, through the planner's own gates
    /// ([`Self::preview_field_preflight`]), and claims nothing.
    fn preflight_answers_every_refusal(
        &self,
        target: &DispatchTarget,
        resolved: &[(&FeatureKey, Resolution)],
        facts: &RequestFacts<'_>,
        now: Instant,
    ) -> bool {
        let mut tails = resolved
            .iter()
            .filter(|(_, resolution)| resolution.routing() == Routing::Tail)
            .peekable();
        if tails.peek().is_none()
            || !tails.all(|(feature, _)| capability_key_is_field_verdict(feature))
        {
            return false;
        }
        facts
            .req
            .and_then(|req| self.attempt_before_preflight(target, req, resolved))
            .is_some_and(|attempt| {
                let sent = self.preview_field_preflight(&attempt, target);
                !self.carries_refused_field(target, &sent, resolved, now)
            })
    }

    /// `req` as the pre-flight planner receives it for `target`: renamed, with
    /// the operator's overlays, and without the capabilities `resolved` strips.
    /// `None` when the strip rolls back, which sends the target nothing.
    fn attempt_before_preflight(
        &self,
        target: &DispatchTarget,
        req: &ChatRequest,
        resolved: &[(&FeatureKey, Resolution)],
    ) -> Option<ChatRequest> {
        let mut attempt = req.clone();
        if !target.use_forwarded_credential {
            attempt.model.clone_from(&target.upstream);
        }
        apply_layered_overlays(&self.config, target, &mut attempt);
        let ctx = StripContext {
            keys: stripped_keys(resolved, target.provider_kind),
        };
        if let Outcome::Reject(_) = StripInterceptor.apply(&mut attempt, &ctx) {
            return None;
        }
        if ctx.keys.iter().any(|key| names_a_search_key(key)) {
            if requires_search(target, &attempt) {
                return None;
            }
            leave_out_search(&mut attempt, target.wire().can_forbid_calls());
        }
        Some(attempt)
    }

    /// Whether `sent` carries a field this target is known to refuse. A field
    /// of the client's request keeps its answer from `resolved`: this request
    /// may hold that field's re-probe, which a second read would take for
    /// another request's.
    fn carries_refused_field(
        &self,
        target: &DispatchTarget,
        sent: &ChatRequest,
        resolved: &[(&FeatureKey, Resolution)],
        now: Instant,
    ) -> bool {
        let limit = ExplicitLimit::sent_in(sent);
        grounded_field_feature_keys(self.field_repair_table(), sent)
            .iter()
            .any(|field| {
                let routing = resolved
                    .iter()
                    .find(|(feature, _)| *feature == field)
                    .map_or_else(
                        || self.peeked_routing(target, field, now),
                        |(_, resolution)| resolution.routing(),
                    );
                let fits = || {
                    limit.as_ref().is_some_and(|limit| {
                        limit.names(field) && self.limit_fits_learned_ceiling(target, limit, now)
                    })
                };
                routing != Routing::Keep && !fits()
            })
    }

    /// The routing of one cell, from a learned read that claims nothing.
    fn peeked_routing(&self, target: &DispatchTarget, feature: &str, now: Instant) -> Routing {
        match self
            .operator_cell(target, feature, &RequestFacts::default())
            .1
        {
            Stage::Decided(decided) => decided.routing(),
            Stage::Open(cell) => {
                let learned = self.peeked_learned_input(target, feature, cell, now);
                resolve_open(learned, None, cell).routing()
            }
        }
    }

    /// Whether `limit` is at or below the output ceiling the target's lane
    /// holds as an ACTING learned verdict, read for that verdict's own
    /// incarnation. A lane with no acting verdict, no recorded value for that
    /// incarnation, or a value below the floor every clamp honors has no
    /// ceiling this request can fit.
    fn limit_fits_learned_ceiling(
        &self,
        target: &DispatchTarget,
        limit: &ExplicitLimit,
        now: Instant,
    ) -> bool {
        let (Some(lane), Some(provider_kind)) =
            (target.learned_lane.as_ref(), target.provider_kind)
        else {
            return false;
        };
        let Some(key) = crate::field_verdict::FieldVerdictKey::new(lane, limit.path, provider_kind)
        else {
            return false;
        };
        let Some(facts) = self.learned_capabilities.field_acting_facts_in_generation(
            self.registry_generation(),
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
            now,
        ) else {
            return false;
        };
        match self.field_verdicts().verdict_value(&key, facts.incarnation) {
            Some(VerdictValue::Ceiling(ceiling)) => {
                ceiling_fit(limit.value, ceiling) == CeilingFit::Within
            }
            _ => false,
        }
    }

    /// The [`FREEFORM_KEYS`] among `features` that some target of `chain` both
    /// sends and is not refused outright for.
    fn freeform_keys_sent(
        &self,
        chain: &[DispatchTarget],
        features: &[FeatureKey],
        facts: &RequestFacts<'_>,
    ) -> Vec<&'static str> {
        let Some(req) = facts.req else {
            return Vec::new();
        };
        let now = Instant::now();
        FREEFORM_KEYS
            .into_iter()
            .filter(|key| features.iter().any(|feature| feature == key))
            .filter(|key| {
                chain.iter().any(|target| {
                    !target.withholds_freeform(req, key)
                        && self.is_usable_for(target, key, facts, now)
                })
            })
            .collect()
    }

    /// Whether neither an override nor a learned verdict refuses `feature` on
    /// this target outright.
    fn is_usable_for(
        &self,
        target: &DispatchTarget,
        feature: &str,
        facts: &RequestFacts<'_>,
        now: Instant,
    ) -> bool {
        let dropped = matches!(
            self.operator_cell(target, feature, facts).1,
            Stage::Decided(decided) if decided.routing() == Routing::Drop
        );
        !dropped && !self.cell_refuses_outright(target, feature, facts, now)
    }

    /// The operator stage for every feature the target must support: `Break`
    /// with the first feature an override drops, else `Continue` with the
    /// features left open and those an override strips.
    fn operator_stage<'f>(
        &self,
        target: &DispatchTarget,
        features: &'f [FeatureKey],
        facts: &RequestFacts<'_>,
    ) -> ControlFlow<&'f FeatureKey, Vec<(&'f FeatureKey, CellContext, Stage)>> {
        let mut open = Vec::with_capacity(features.len());
        for feature in features {
            if !facts.needs(target, feature)
                || (feature == MODEL_ACCESS && !self.can_learn_model_access(target))
            {
                continue;
            }
            let (ctx, stage) = self.operator_cell(target, feature, facts);
            match stage {
                Stage::Decided(decided) if decided.routing() == Routing::Drop => {
                    return ControlFlow::Break(feature);
                }
                Stage::Decided(decided) if decided.wire() != Wire::Strip => {}
                Stage::Decided(_) | Stage::Open(_) => open.push((feature, ctx, stage)),
            }
        }
        ControlFlow::Continue(open)
    }

    /// The operator tiers' verdict on one `(target, feature)` cell, with the
    /// cell's context: the one place both the claiming pass and the
    /// hard-exclusion pre-pass gather the operator inputs.
    fn operator_cell(
        &self,
        target: &DispatchTarget,
        feature: &str,
        facts: &RequestFacts<'_>,
    ) -> (CellContext, Stage) {
        let verdict = self.override_registry.resolve(
            &target.provider_name,
            target.nickname.as_deref().unwrap_or(""),
            feature,
            target.provider_kind.unwrap_or(""),
        );
        let ctx = CellContext::new(
            feature,
            &self.config.capability,
            target.egress_kind,
            &target.upstream,
        );
        let is_dispensable = facts
            .req
            .is_some_and(|req| self.may_leave_out_search(target, req, feature));
        let ctx = if is_dispensable {
            ctx.dispensable()
        } else {
            ctx
        };
        let stage = resolve_operator(self.beta_pinned_for_target(target, feature), verdict, ctx);
        (ctx, stage)
    }

    /// Fail the request when some requested feature is refused outright on
    /// every target, before any re-probe slot is claimed.
    ///
    /// It runs ahead of the claiming pass and reads the registry without
    /// claiming: an error returned after a claim would leave that slot held
    /// with no dispatch to settle it, locking the lane out of its re-probe.
    /// A target counts as refusing only when the seam calls its cell
    /// [`Resolution::hard_exclusion_eligible`]. A lapsed negative whose slot
    /// is free makes the chain ineligible, so the claiming pass dispatches the
    /// probe; one whose slot another request holds still counts as refusing,
    /// so a burst of requests does not each send a known rejection. A target
    /// that need not support the feature never refuses it.
    ///
    /// count_tokens keeps the soft tail: it never fails here. Neither does an
    /// envelope-field key: a field negative is answered by repairing the
    /// field (the pre-flight and reactive repair paths), never by refusing
    /// the request. Nor does a restricted model: an account whose plan changed
    /// would stay refused until the restriction expires.
    fn refuse_if_excluded_everywhere(
        &self,
        chain: &[DispatchTarget],
        features: &[FeatureKey],
        facts: &RequestFacts<'_>,
        alias: &str,
        surface: DispatchSurface,
    ) -> Result<()> {
        if matches!(surface, DispatchSurface::CountTokens) {
            return Ok(());
        }
        let now = Instant::now();
        let Some(feature) = features.iter().find(|feature| {
            *feature != MODEL_ACCESS
                && !capability_key_is_field_verdict(feature)
                && chain.iter().all(|target| {
                    facts.needs(target, feature)
                        && self.cell_refuses_outright(target, feature, facts, now)
                })
        }) else {
            return Ok(());
        };
        Err(self.excluded_everywhere(feature, lanes_of(chain, feature), alias, surface))
    }

    /// Log and count a request no target of its chain can give `feature` to,
    /// and the error it ends in.
    fn excluded_everywhere(
        &self,
        feature: &str,
        lanes: Vec<String>,
        alias: &str,
        surface: DispatchSurface,
    ) -> Error {
        let lane_list = lanes
            .iter()
            .map(|lane| sanitize_for_log(lane))
            .collect::<Vec<_>>()
            .join(", ");
        tracing::warn!(
            event = "hard_exclusion",
            alias = %sanitize_for_log(alias),
            capability_key = %sanitize_for_log(feature),
            lanes = %lane_list,
            surface = surface.as_str(),
            "capability refused on every lane; request excluded before dispatch",
        );
        self.metrics.incr_capability_hard_excluded();
        Error::capability_unsupported_everywhere(feature, lanes)
    }

    /// Whether the seam calls this target's cell for `feature` refused
    /// outright, from a learned read that claims nothing.
    fn cell_refuses_outright(
        &self,
        target: &DispatchTarget,
        feature: &str,
        facts: &RequestFacts<'_>,
        now: Instant,
    ) -> bool {
        let Stage::Open(cell) = self.operator_cell(target, feature, facts).1 else {
            return false;
        };
        let learned = self.peeked_learned_input(target, feature, cell, now);
        resolve_open(learned, None, cell).hard_exclusion_eligible()
    }

    /// The learned read for one open feature that never claims a re-probe
    /// slot: a lapsed negative with a free slot reads as lapsed, one whose
    /// slot is held reads as still acting.
    fn peeked_learned_input(
        &self,
        target: &DispatchTarget,
        feature: &str,
        cell: OpenCell,
        now: Instant,
    ) -> Option<LearnedInput> {
        if !cell.reads_learned() {
            return None;
        }
        let provider_kind = target.provider_kind?;
        let learned_key = target.learned_key(feature)?;
        let (reading, _) = self.beta_reading_with_generation(
            learned_key,
            feature,
            provider_kind,
            ProbeClaim::Peek,
            now,
        );
        LearnedInput::from_reading(reading)
    }

    /// The claiming learned read for one open feature, or `None` when the
    /// learned tier cannot speak (kill switch off, no provider kind, no
    /// lane). A claimed re-probe is recorded in `admissions`.
    fn learned_input_for(
        &self,
        target: &DispatchTarget,
        feature: &str,
        ctx: CellContext,
        cell: OpenCell,
        admissions: &mut Vec<ProbeAdmission>,
        now: Instant,
    ) -> Option<LearnedInput> {
        if !cell.reads_learned() {
            return None;
        }
        let provider_kind = target.provider_kind?;
        let learned_key = target.learned_key(feature)?;
        let (reading, generation) = self.beta_reading_with_generation(
            learned_key,
            feature,
            provider_kind,
            ProbeClaim::Claim,
            now,
        );
        if let BetaLaneReading::ProbeAdmitted { claim, .. } = reading {
            let admission = self.probe_admission_at(generation);
            self.metrics.incr_probe_attempts();
            let normalized = normalize_capability_key(feature, provider_kind);
            if probe_bypasses_a_strip(ctx, cell) {
                tracing::warn!(
                    event = "strip",
                    state_key = %sanitize_for_log(&target.state_key),
                    capability_key = %normalized,
                    outcome = "probe_bypassed",
                    "capability_strip_decision",
                );
            }
            admissions.push(ProbeAdmission {
                state_key: target.state_key.clone(),
                learned_key: learned_key.to_string(),
                feature: normalized,
                provider_kind,
                // From the read that granted it, not a later sample.
                admission,
                claim,
            });
        }
        LearnedInput::from_reading(reading)
    }

    /// Whether an operator beta floor pins capability `feature` on this
    /// target, so the wire carries it whatever the router decides. A beta
    /// key is pinned when its flag is. A `Strip(BetaFlag)` capability's beta
    /// token can be pinned by a provider/model `header_extras`
    /// `anthropic-beta` contribution, which every Anthropic-vocabulary
    /// egress keeps on the wire via `operator_betas`. That makes the strip
    /// ineffective, so the caller must route away instead. Non-beta strips (e.g. a tool-shape
    /// strip) carry no beta token and are never pinned.
    pub(super) fn beta_pinned_for_target(&self, target: &DispatchTarget, feature: &str) -> bool {
        crate::capability_precedence::operator_pins_capability(
            &self.config,
            &target.provider_name,
            &target.model.header_extras,
            feature,
        )
    }

    /// Whether an operator `force_supported` override masks `feature` for
    /// this target, for the learn side (which suppresses the observe for a
    /// masked cell). It reads the same `(provider, nickname)` two-tier
    /// resolve the act side hands the precedence seam, so a mask is never
    /// honored on one side and missed on the other.
    pub(super) fn override_forces_supported(
        &self,
        target: &DispatchTarget,
        feature: &str,
        provider_kind: &str,
    ) -> bool {
        matches!(
            self.override_registry.resolve(
                &target.provider_name,
                target.nickname.as_deref().unwrap_or(""),
                feature,
                provider_kind,
            ),
            Some(crate::override_registry::OverrideVerdict::ForceSupported)
        )
    }

    /// Run the single request interceptor over one per-attempt clone and
    /// map its outcome to a loop-actionable [`StripDecision`], emitting the
    /// per-decision observability (a structured WARN per capability key
    /// plus the matching `RouterMetrics` counter).
    ///
    /// Called at all three dispatch paths immediately after
    /// `apply_layered_overlays` and before context reduction / auto-cache,
    /// so the bytes reduction, cache planning, and dispatch observe are the
    /// stripped bytes, and the strip runs downstream of the beta floor. The
    /// caller's original `req` is never passed here -- only `attempt_req`.
    ///
    /// `target.strip_capabilities` is consumed as-is: it is empty unless an
    /// acting learned negative resolved to a non-pinned droppable, so a
    /// disabled kill switch (or a probe-admitted / operator-pinned feature)
    /// leaves this inert by construction. The keys arrive already sorted
    /// and normalized.
    ///
    /// A hosted web search key is there only when the client's request runs
    /// without search on this target, or the operator's setting refuses it.
    /// The key-only interceptor never removes that tool; it is left out here,
    /// after the other strips. When those leave a choice only search can
    /// answer, the target is routed away from instead.
    pub(super) fn apply_strip_interceptor(
        &self,
        target: &DispatchTarget,
        attempt_req: &mut ChatRequest,
    ) -> StripDecision {
        if target.strip_capabilities.is_empty() {
            return StripDecision::Proceed;
        }
        let ctx = StripContext {
            keys: target.strip_capabilities.to_vec(),
        };
        let before = strip_before(target, attempt_req);
        let mut outcome = StripInterceptor.apply(attempt_req, &ctx);
        if let (Outcome::Stripped, Some(before)) = (&outcome, &before) {
            declare_learned_strip(attempt_req, before);
        }
        if !matches!(outcome, Outcome::Reject(_))
            && ctx.keys.iter().any(|key| names_a_search_key(key))
        {
            if requires_search(target, attempt_req) {
                outcome = Outcome::Reject(Error::Validation(
                    "capability strip left a tool_choice only web search can answer".to_string(),
                    RefusalReason::Unrepresentable,
                ));
            } else if leave_out_and_declare(target, attempt_req, EditSite::LearnedRepair) {
                outcome = Outcome::Stripped;
            }
        }
        let outcome_token = match &outcome {
            Outcome::Stripped => "applied",
            Outcome::Unchanged => "noop",
            Outcome::Reject(_) => "validation_rolled_back",
        };
        // One WARN per strip decision. `capability_key` names the verdict's
        // keys (already sorted + normalized); the outcome is the run-level
        // decision, so joining avoids misreporting a per-key outcome the
        // aggregate `Outcome` cannot distinguish. Capability TOKEN and
        // state_key only -- never request bodies (log hygiene).
        // `probe_bypassed` is emitted upstream at the verdict site (an
        // admitted feature never reaches this verdict -- it arrives empty).
        // `disabled` has no per-decision emission: a disabled kill switch
        // skips the verdict entirely, so no per-decision context exists to
        // name.
        tracing::warn!(
            event = "strip",
            state_key = %sanitize_for_log(&target.state_key),
            capability_key = %target.strip_capabilities.join(", "),
            outcome = outcome_token,
            "capability_strip_decision",
        );
        match outcome {
            Outcome::Stripped => {
                self.metrics.incr_strip();
                StripDecision::Proceed
            }
            Outcome::Unchanged => StripDecision::Proceed,
            Outcome::Reject(err) => {
                self.metrics.incr_strip_rollback();
                StripDecision::RouteAway(err)
            }
        }
    }
}

#[cfg(test)]
impl Router {
    /// [`Self::filter_chain_for_request`] for feature keys with no request
    /// behind them.
    pub(super) fn filter_chain_by_features(
        &self,
        chain: Vec<DispatchTarget>,
        features: &[String],
        alias: &str,
        surface: DispatchSurface,
        admissions: &mut Vec<ProbeAdmission>,
    ) -> Result<Vec<DispatchTarget>> {
        self.filter_chain_for_request(
            chain,
            features,
            RequestFacts::default(),
            alias,
            surface,
            admissions,
        )
    }

    /// [`Self::unsupported_feature_for_target_within`] for feature keys with
    /// no request behind them.
    fn unsupported_feature_for_target(
        &self,
        target: &DispatchTarget,
        features: &[FeatureKey],
        admissions: &mut Vec<ProbeAdmission>,
        strip_keys: &mut Vec<String>,
    ) -> Option<(FeatureKey, FilterSource)> {
        self.unsupported_feature_for_target_within(
            target,
            features,
            &RequestFacts::default(),
            admissions,
            strip_keys,
        )
    }
}

/// What the filter reads off the request beside its feature keys.
#[derive(Debug, Default)]
pub(super) struct RequestFacts<'r> {
    limit: Option<ExplicitLimit>,
    req: Option<&'r ChatRequest>,
    /// The freeform keys a usable target of the chain sends; see
    /// [`Router::freeform_keys_sent`].
    freeform_sent: Vec<&'static str>,
}

impl<'r> RequestFacts<'r> {
    pub(super) fn of(req: &'r ChatRequest) -> Self {
        Self {
            limit: ExplicitLimit::of(req),
            req: Some(req),
            freeform_sent: Vec::new(),
        }
    }

    /// Whether `target` must support `feature` to serve the request. A
    /// freeform tool it leaves out, or a choice left out with one, is not
    /// needed unless another target of the chain would send it.
    fn needs(&self, target: &DispatchTarget, feature: &str) -> bool {
        match self
            .req
            .and_then(|req| target.wire().left_out(req, feature))
        {
            None => true,
            Some(LeftOut::Search) => false,
            Some(LeftOut::Freeform) => self.freeform_sent.contains(&feature),
        }
    }

    /// Whether the request offers nothing but web search and `target` is not
    /// sent it.
    fn misses_its_only_tool(&self, target: &DispatchTarget) -> bool {
        self.req.is_some_and(|req| {
            target.wire().search_need(req) == Some(SearchNeed::Only)
                && !target.wire().sends_search(req)
        })
    }

    /// Whether `target` is not sent what `feature` stands for, so its answer
    /// cannot settle a re-probe.
    fn leaves_out(&self, target: &DispatchTarget, feature: &str) -> bool {
        self.req
            .is_some_and(|req| target.withholds_freeform(req, feature))
    }
}

/// What a lane's body leaves out of a request that then runs without it, so the
/// target need not support it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeftOut {
    /// A hosted web search.
    Search,
    /// A freeform tool, or a choice lost with one. The target must support it
    /// all the same while another target of the chain would send it.
    Freeform,
}

/// The wire one lane's requests go out on, for what is decided before a body
/// exists: dispatch reads it off its target, a read-only surface off the
/// lane's provider entry.
#[derive(Debug, Clone, Copy)]
pub(super) struct LaneWire<'a> {
    /// `None` when unknown; every tool is then taken to be carried.
    pub(super) egress: Option<EgressKind>,
    pub(super) upstream: &'a str,
}

impl LaneWire<'_> {
    /// How the lane's body delivers the hosted web search tools behind
    /// `feature`; see [`search_delivery`].
    pub(super) fn search_delivery(
        self,
        req: &ChatRequest,
        feature: &str,
    ) -> Option<SearchDelivery> {
        search_delivery(req, feature, |td| self.carries_tool(req, td))
    }

    /// What `req` needs of its hosted web search on the lane; see
    /// [`search_need`].
    pub(super) fn search_need(self, req: &ChatRequest) -> Option<SearchNeed> {
        search_need(req, |td| self.carries_tool(req, td))
    }

    /// Whether the lane's body carries a hosted web search tool of `req`.
    pub(super) fn sends_search(self, req: &ChatRequest) -> bool {
        sends_search(req, |td| self.carries_tool(req, td))
    }

    /// Whether the lane's body leaves out the freeform tools, or the
    /// `tool_choice` naming one, behind `feature`; see [`freeform_withheld`].
    pub(super) fn withholds_freeform(self, req: &ChatRequest, feature: &str) -> bool {
        let withholds_choice = || {
            self.egress.is_some_and(|egress| {
                routectl_providers::egress_withholds_choice(egress, self.upstream, req)
            })
        };
        freeform_withheld(
            req,
            feature,
            |td| self.carries_tool(req, td),
            withholds_choice,
        )
    }

    /// What the lane's body leaves out of `req` that `feature` stands for, where
    /// the turn runs without it; `None` when the target must support `feature`.
    pub(super) fn left_out(self, req: &ChatRequest, feature: &str) -> Option<LeftOut> {
        if self.search_delivery(req, feature) == Some(SearchDelivery::Withheld) {
            return Some(LeftOut::Search);
        }
        (self.withholds_freeform(req, feature) && self.loses_freeform_tool(req))
            .then_some(LeftOut::Freeform)
    }

    /// Whether the lane's body leaves out a freeform tool.
    fn loses_freeform_tool(self, req: &ChatRequest) -> bool {
        FreeformLoss::of(req, true, |td| self.carries_tool(req, td)).tools
    }

    /// Whether the lane's format can state that no tool may be called.
    pub(super) fn can_forbid_calls(self) -> bool {
        self.egress
            .is_none_or(routectl_providers::egress_can_forbid_calls)
    }

    pub(super) fn carries_tool(self, req: &ChatRequest, td: &ToolDef) -> bool {
        self.egress.is_none_or(|egress| {
            routectl_providers::egress_carries_tool(egress, self.upstream, req, td)
        })
    }
}

impl DispatchTarget {
    pub(super) fn wire(&self) -> LaneWire<'_> {
        LaneWire {
            egress: self.egress_kind,
            upstream: &self.upstream,
        }
    }

    /// [`LaneWire::search_delivery`] on this target.
    pub(super) fn search_delivery(
        &self,
        req: &ChatRequest,
        feature: &str,
    ) -> Option<SearchDelivery> {
        self.wire().search_delivery(req, feature)
    }

    /// [`LaneWire::withholds_freeform`] on this target.
    pub(super) fn withholds_freeform(&self, req: &ChatRequest, feature: &str) -> bool {
        self.wire().withholds_freeform(req, feature)
    }
}

/// The output limit a client request states explicitly, with the field key
/// a learned ceiling on it is stored under. Read once per request, before
/// any target is chosen, so it is the client's own value and never one an
/// egress fills.
#[derive(Debug, Clone)]
pub(super) struct ExplicitLimit {
    path: &'static str,
    key: String,
    value: u32,
}

impl ExplicitLimit {
    /// The explicit limit `req` carries, or `None` when the client sent none.
    pub(super) fn of(req: &ChatRequest) -> Option<Self> {
        Self::at(req.max_tokens?)
    }

    /// The limit the attempt `sent` puts on the wire, one its egress fills
    /// included.
    fn sent_in(sent: &ChatRequest) -> Option<Self> {
        Self::at(emitted_max_tokens(sent)?)
    }

    fn at(value: u32) -> Option<Self> {
        let path = max_tokens_path()?;
        let key = crate::field_capability::field_capability_key(path)?;
        Some(Self { path, key, value })
    }

    /// Whether `feature` is the key a learned ceiling on this limit is
    /// stored under.
    fn names(&self, feature: &str) -> bool {
        self.key == feature
    }
}

/// Whether an admitted re-probe skips a strip the cell would otherwise get:
/// an acting F1 negative strips a droppable feature key the operator does
/// not pin. An admitted probe sends the real capability (a stripped success
/// would falsely clear the negative), so the `probe_bypassed` strip outcome
/// is reported instead.
const fn probe_bypasses_a_strip(ctx: CellContext, cell: OpenCell) -> bool {
    !ctx.beta_flag() && ctx.droppable() && !cell.pinned()
}

/// Map each open feature's [`Resolution`] onto the filter's outputs. Only
/// the learned tier demotes an open cell, so the first tail feature in
/// request order names the demotion.
fn map_resolutions(
    resolved: &[(&FeatureKey, Resolution)],
    provider_kind: Option<&'static str>,
    strip_keys: &mut Vec<String>,
) -> Option<(FeatureKey, FilterSource)> {
    let mut tails = resolved
        .iter()
        .filter(|(_, resolution)| resolution.routing() == Routing::Tail)
        .map(|(feature, _)| *feature);
    let demoted = tails
        .next()
        .map(|feature| (feature.clone(), FilterSource::Learned));
    // The router adds the model key last, so it leads only when it is alone.
    if demoted
        .as_ref()
        .is_some_and(|(feature, _)| feature != MODEL_ACCESS)
    {
        let by_operator: Vec<_> = resolved
            .iter()
            .copied()
            .filter(|(_, resolution)| resolution.layer() == Some(Layer::Override))
            .collect();
        *strip_keys = stripped_keys(&by_operator, provider_kind);
        return demoted;
    }
    *strip_keys = stripped_keys(resolved, provider_kind);
    demoted
}

/// The learned lane each target of `chain` keys `feature` on, each once.
fn lanes_of(chain: &[DispatchTarget], feature: &str) -> Vec<String> {
    let mut lanes: Vec<String> = Vec::with_capacity(chain.len());
    for lane in chain
        .iter()
        .filter_map(|target| target.learned_key(feature))
    {
        if !lanes.iter().any(|seen| seen == lane) {
            lanes.push(lane.to_string());
        }
    }
    lanes
}

/// The capabilities `resolved` strips in place, normalized and sorted.
fn stripped_keys(
    resolved: &[(&FeatureKey, Resolution)],
    provider_kind: Option<&'static str>,
) -> Vec<String> {
    let mut strip: Vec<String> = resolved
        .iter()
        .filter(|(_, resolution)| resolution.wire() == Wire::Strip)
        .map(|(feature, _)| normalize_capability_key(feature, provider_kind.unwrap_or("")))
        .collect();
    strip.sort_unstable();
    strip.dedup();
    strip
}

/// Emit the stable FeatureUnsupported observability event at a dispatch
/// error arm. Fired only when the classifier lifted the failure to
/// [`FailureClass::FeatureUnsupported`](routectl_core::failure_class::FailureClass::FeatureUnsupported).
/// Carries only safe, structured dimensions -- NEVER a body, prompt, header,
/// token, or the error's Display/Debug text. `capability` is the upstream token
/// the classifier matched, already best-effort and non-sensitive.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_feature_unsupported(
    provider: &str,
    provider_kind: Option<&str>,
    model: &str,
    capability: &str,
    facts: &UpstreamFacts<'_>,
    matched_by: MatchedBy,
    surface: DispatchSurface,
    is_forwarded: bool,
) {
    tracing::debug!(
        target: "routectl::feature_unsupported",
        provider,
        provider_kind = provider_kind.unwrap_or(""),
        model,
        capability,
        status = facts.status.unwrap_or(0),
        upstream_type = &*routectl_core::upstream_label_for_log(facts.upstream_type.unwrap_or("")),
        upstream_code = &*routectl_core::upstream_label_for_log(facts.upstream_code.unwrap_or("")),
        matched_by = matched_by_label(matched_by),
        surface = surface.as_str(),
        is_forwarded,
        "upstream reported an unsupported capability",
    );
}

#[cfg(test)]
#[path = "feature_filter_tests.rs"]
mod feature_filter_tests;

#[cfg(test)]
#[path = "capability_override_filter_tests.rs"]
mod capability_override_filter_tests;

#[cfg(test)]
#[path = "strip_interceptor_dispatch_tests.rs"]
mod strip_interceptor_dispatch_tests;

#[cfg(test)]
#[path = "strip_wire_egress_tests.rs"]
mod strip_wire_egress_tests;

#[cfg(test)]
#[path = "capability_precedence_matrix_tests.rs"]
mod capability_precedence_matrix_tests;

#[cfg(test)]
#[path = "capability_precedence_walk_tests.rs"]
mod capability_precedence_walk_tests;

#[cfg(test)]
#[path = "feature_filter_read_tests.rs"]
mod feature_filter_read_tests;

#[cfg(test)]
#[path = "computer_tool_key_tests.rs"]
mod computer_tool_key_tests;

#[cfg(test)]
#[path = "hard_exclusion_tests.rs"]
mod hard_exclusion_tests;

#[cfg(all(
    test,
    feature = "bedrock",
    feature = "gemini",
    feature = "openai-responses"
))]
#[path = "hosted_search_routing_tests.rs"]
mod hosted_search_routing_tests;
