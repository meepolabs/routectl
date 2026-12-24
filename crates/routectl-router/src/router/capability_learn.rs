//! Learned-capability observation, expiry, and snapshot.

use std::collections::HashSet;
use std::time::Instant;

use routectl_core::capability::{
    EvidenceSource, FailurePhase, MODEL_ACCESS, RECHECK_REFUSED, SignalTier,
};
use routectl_core::failure_class::{ClassifiedFailure, FailureClass};
use routectl_core::{ChatRequest, Error};

use super::capability_observe::UntranslatedCapabilities;
use super::field_repair::UnresolvedFieldRejection;
use super::{DispatchMeta, DispatchTarget, LearnedProbeGuard, Router};
use crate::field_verdict_value::VerdictValue;
use crate::learned_capability::{LearnKey, NegativeEvidence};

/// The native AWS Bedrock provider `kind` string; the only kind whose flat
/// `ValidationException` envelope the drift observer inspects.
const BEDROCK_PROVIDER_KIND: &str = routectl_core::provider_kind::config::BEDROCK;

/// Per-request dedupe key for the learn path. The capability arm dedupes on
/// `(learned_key, feature_key)`; the drift signals dedupe on `state_key` alone;
/// the F1-seen marker keys on `feature_key` alone (cross-lane -- it records
/// that ANY lane in this attempt chain already minted an F1 negative for that
/// capability). Distinct enum variants keep the namespaces disjoint by TYPE
/// rather than by a whitespace-bearing sentinel string, so no key can collide
/// with a token-shaped capability key regardless of what an upstream names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum LearnDedupeKey {
    /// One capability observation per `(learned key, capability)` per
    /// request: two targets sharing a lane share one registry entry, so a
    /// second rejection on that lane in the same request must not corroborate
    /// it.
    Capability {
        /// Learned-registry key of the rejecting target.
        learned_key: String,
        /// Normalized capability key the rejection named.
        feature_key: String,
    },
    /// One Bedrock validation-drift signal per target per request.
    BedrockDrift {
        /// Breaker state key of the rejecting target.
        state_key: String,
    },
    /// One feature-naming drift signal per target per request.
    FeatureNamingDrift {
        /// Breaker state key of the rejecting target.
        state_key: String,
    },
    /// One field-parser blindness signal per target per request.
    FieldParserUnlocalized {
        /// Breaker state key of the rejecting target.
        state_key: String,
    },
    /// One located-path-with-no-repair-row signal per target per request.
    FieldNamedNoRow {
        /// Breaker state key of the rejecting target.
        state_key: String,
    },
    /// Marks that an F1 negative for this capability was minted earlier in
    /// this attempt chain. Keys on `feature_key` ALONE (cross-lane): a later
    /// F2 candidate for the same capability -- on any lane -- is suppressed
    /// rather than blind-minted. Riding the existing dedupe set threads the
    /// cross-lane signal through both dispatch arms with no extra parameter.
    F1Seen {
        /// Normalized capability key the F1 negative named.
        feature_key: String,
    },
    /// Dedupes the same-chain-F1 F2-suppression WARN + counter. Keys on
    /// `feature_key` ALONE (cross-lane): the suppression is a per-chain signal,
    /// so N demoted lanes surface exactly one WARN + one counter bump per
    /// request regardless of how many lanes rejected the capability.
    F2Suppressed {
        /// Normalized capability key the suppressed F2 candidate named.
        feature_key: String,
    },
}

/// A single learned-capability observation captured on a dispatch error
/// arm, riding out on [`DispatchMeta`] to the usage-capture layer. The
/// router does not depend on the ledger writer, so learn events travel
/// on the dispatch meta rather than being written here.
///
/// `capability_key` is already normalized (via `normalize_capability_key`),
/// so the writer and any future warm-rebuild replayer key off identical
/// strings. `remapped` is always `false`: no class is remapped at dispatch,
/// and the field stays so the ledger column and a replay of historical rows
/// keep their shape. No request body, prompt, or upstream message text
/// ever enters this struct -- only the classifier's structured facts.
#[derive(Debug, Clone)]
pub struct CapabilityLearnEvent {
    /// The EFFECTIVE persistence generation this event must be stamped with.
    ///
    /// Taken from the registry operation that produced the event, atomically
    /// under the same guard as its read or mutation -- never sampled before or
    /// after. A separate read could be taken across a boundary and stamp the
    /// event with a generation that does not describe the state it reports. A
    /// single request legitimately spans a boundary, so events on one request
    /// may carry DIFFERENT generations.
    pub persistence_generation: u64,
    /// The INCARNATION of the key's state this event describes, from the same
    /// guarded mutation.
    ///
    /// What the generation cannot express: a purge and a later relearn of ONE key
    /// both happen inside one generation, so a stale event queued before the
    /// purge and a genuine post-purge relearn are indistinguishable by generation
    /// alone. The writer compares this against the key's purge floor and drops
    /// only the superseded one.
    pub incarnation: u64,

    /// Learned-registry key of the rejecting target, persisted verbatim as
    /// the ledger `lane_key`: the serialized lane (`provider_entry#upstream`)
    /// for a catalog capability, the runtime state key for a field verdict.
    pub state_key: String,
    /// Normalized capability key the rejection named.
    pub capability_key: String,
    /// Stable provider-kind token of the rejecting target.
    pub provider_kind: String,
    /// Whether the evidence was self-identifying or inferred.
    pub signal_tier: SignalTier,
    /// Observation count on the entry after this observation.
    pub observations: u32,
    /// The upstream request-fault status (400 or 422) that carried the
    /// rejection.
    pub upstream_status: u16,
    /// Always `false`; persisted so historical ledger rows keep reading.
    pub remapped: bool,
    /// The request's derived feature set at capture time. Replay verifies
    /// the learned capability was actually in flight.
    pub request_features: Vec<String>,
    /// The detection phase that attributed this negative. In-memory
    /// ride-along only -- no `capability_learn_events` column.
    pub phase: FailurePhase,
    /// Whether the evidence came from live traffic or an out-of-band probe:
    /// `Live` for an ordinary refusal, the resident entry's own source for a
    /// refused re-probe.
    pub source: EvidenceSource,
    /// The value a committed field verdict applies: `Some` only for a rewrite
    /// commit, and persisted encoded in the ledger row's `upstream_token`.
    /// `None` for a drop and for every non-field event.
    pub value: Option<VerdictValue>,
    /// The evidence class the ledger row carries: [`RECHECK_REFUSED`] when a
    /// refused re-probe backed a resident negative off, `None` for every other
    /// negative.
    pub evidence_class: Option<&'static str>,
    /// When a refused re-probe was settled, which is the time its ledger row
    /// carries: replay backs off only for a re-probe later than the last
    /// refusal it has seen. `None` for every other negative, whose row carries
    /// the time it was written.
    pub settled_at: Option<Instant>,
}

/// One rejection to settle against a held re-probe, for
/// [`Router::settle_probe_rejection`].
pub(super) struct ProbeRejection<'a> {
    /// Learned-registry key of the rejecting target.
    pub learned_key: &'a str,
    /// Normalized capability key the rejection named.
    pub feature_key: &'a str,
    /// Stable provider-kind token of the rejecting target.
    pub provider_kind: &'static str,
    /// The request-fault status that carried the rejection.
    pub upstream_status: u16,
    /// The request's derived in-flight feature set.
    pub request_features: &'a [String],
}

/// Ride `event` out on `meta` for the ledger, unless its key is kept in memory
/// only. Every learned negative this module reports leaves through here, a
/// first refusal and a refused re-probe alike.
fn ride_out(event: CapabilityLearnEvent, meta: &mut DispatchMeta) {
    if event.capability_key == MODEL_ACCESS {
        return;
    }
    meta.learned_capabilities.push(event);
}

/// One learned negative ready for [`Router::mint_learned_negative`]: the
/// capability and lane it names plus the structured facts the WARN and the
/// [`CapabilityLearnEvent`] carry.
pub(super) struct LearnedMint<'a> {
    /// Learned-registry key of the rejecting target.
    pub learned_key: String,
    /// Normalized capability key the rejection named.
    pub feature_key: String,
    /// Breaker state key of the rejecting target, for the WARN only.
    pub state_key: &'a str,
    /// Stable provider-kind token of the rejecting target.
    pub provider_kind: &'static str,
    /// Evidence tier of the rejection.
    pub tier: SignalTier,
    /// Detection phase that attributed the rejection.
    pub phase: FailurePhase,
    /// The request-fault status that carried the rejection.
    pub upstream_status: u16,
    /// The upstream's `error.code`, when it sent one.
    pub upstream_code: Option<&'a str>,
    /// The upstream's `error.param`, only when safe to log verbatim.
    pub upstream_param: Option<String>,
    /// The request's derived in-flight feature set.
    pub request_features: Vec<String>,
}

impl Router {
    /// After a config-only carry-over, lapse into a single re-probe every
    /// learned negative whose EFFECTIVE operator override verdict changed
    /// across the reload for EVERY nickname on its lane -- a `force_supported`
    /// mask (or any override cell) added, removed, or flipped at the provider
    /// tier, or for each of the lane's models. The operator's intent for the
    /// whole lane moved, so the resident learned verdict is re-verified against
    /// live upstream behavior rather than trusted; the entry is expired (decay
    /// clock reset), NOT dropped, so its observation history and backoff
    /// survive.
    ///
    /// A change for only some of the lane's nicknames leaves the entry alone.
    /// The lane is shared, and the override already applies per dispatch target
    /// at the filter, so the changed nickname gets the operator's verdict while
    /// a sibling whose intent did not move keeps acting on the learned one.
    /// Lapsing the lane would instead hand every sibling a re-probe of a fact
    /// nothing about its own configuration questioned. Entries whose override
    /// resolution is unchanged ride across intact -- this never clears the
    /// whole registry (that stays keyed to catalog / overlay changes).
    pub(super) fn expire_learned_on_override_change(&self, previous: &Self) {
        let now = Instant::now();
        for entry in self.learned_capability_snapshot() {
            let identities = self.override_identities_for_entry(&entry.state_key);
            let changed = !identities.is_empty()
                && identities.iter().all(|(provider_name, nickname)| {
                    let provider_kind = self
                        .config
                        .providers
                        .get(provider_name)
                        .map_or("", |p| p.kind_str());
                    let before = previous.override_registry.resolve(
                        provider_name,
                        nickname,
                        &entry.feature_key,
                        provider_kind,
                    );
                    let after = self.override_registry.resolve(
                        provider_name,
                        nickname,
                        &entry.feature_key,
                        provider_kind,
                    );
                    before != after
                });
            if !changed {
                continue;
            }
            let provider_kind = identities.first().map_or("", |(provider_name, _)| {
                self.config
                    .providers
                    .get(provider_name)
                    .map_or("", |p| p.kind_str())
            });
            // Through the guarded registry door, like every keyed mutation,
            // so the purge-lease check and the incarnation stamp apply here
            // too rather than depending on where this is called from.
            if matches!(
                self.learned_capabilities.expire_keyed_in_generation(
                    self.registry_generation(),
                    &entry.state_key,
                    &entry.feature_key,
                    provider_kind,
                    now,
                ),
                crate::learned_capability::GenerationOutcome::Stale
            ) {
                continue;
            }
            tracing::debug!(
                state_key = %routectl_core::sanitize_for_log(&entry.state_key),
                capability_key = %entry.feature_key,
                "override cell changed across reload; lapsed learned negative into a re-probe",
            );
        }
    }

    /// Every `(provider_name, nickname)` pair whose override resolution governs
    /// the learned entry keyed `(registry_key, feature_key)`, in the shape a
    /// live `DispatchTarget` hands the override registry.
    ///
    /// Every capability namespace keys on a lane (`provider_entry#upstream`),
    /// which several nicknames can share, so every one of them is returned: the
    /// operator's intent for the shared entry moved only when it moved for all
    /// of them. A key that is not a lane resolves through
    /// [`Self::override_identity_for`].
    fn override_identities_for_entry(&self, registry_key: &str) -> Vec<(String, String)> {
        match crate::state_key::StateKey::parse(registry_key) {
            Some(lane) => self.override_identities_for_lane(&lane),
            None => vec![self.override_identity_for(registry_key)],
        }
    }

    /// The `(provider_name, nickname)` pair of every model that dispatches to
    /// `lane`, read off the resolved models (seat targets carry the member
    /// entry as their provider, exactly as `chain::dispatch_target_for_seat`
    /// mints them), then any CONFIGURED model the resolved table lacks -- a
    /// cold boot before installation, or a provider that failed to build.
    /// With no model on the lane, the provider entry alone, so a provider-tier
    /// override still resolves.
    pub(super) fn override_identities_for_lane(
        &self,
        lane: &crate::state_key::StateKey,
    ) -> Vec<(String, String)> {
        let entry = lane.provider_entry();
        let upstream = lane.upstream();
        let mut out: Vec<(String, String)> = Vec::new();
        for model in self.resolved_models.values() {
            if model.upstream != upstream {
                continue;
            }
            let on_lane = model
                .seats
                .as_ref()
                .map_or(model.provider_name == entry, |seats| {
                    seats.iter().any(|seat| seat.provider_name == entry)
                });
            if on_lane {
                out.push((entry.to_string(), model.nickname.clone()));
            }
        }
        for (nickname, model) in &self.config.models {
            if model.upstream != upstream || self.resolved_models.contains_key(nickname) {
                continue;
            }
            let on_lane = model.provider == entry
                || self
                    .config
                    .pools
                    .get(&model.provider)
                    .is_some_and(|pool| pool.members.iter().any(|member| member == entry));
            if on_lane {
                out.push((entry.to_string(), nickname.clone()));
            }
        }
        if out.is_empty() {
            out.push((entry.to_string(), String::new()));
        }
        out
    }

    /// Map a learned-registry `state_key` to the `(provider_name, nickname)`
    /// pair the override registry resolves against. A per-model target keys
    /// by nickname; a pooled seat keys by `nickname#label`, whose LABEL is the
    /// member `[providers]` entry the seat dispatches and whose base is the
    /// model; a legacy / direct-construction target keys by the provider
    /// name itself (no model scope). Enables comparing a learned entry's
    /// effective override verdict across a reload.
    ///
    /// The member label outranks the base model's `provider_name` for a pooled
    /// seat, and the ORDER is load-bearing: a pool-backed model's
    /// `provider_name` is the POOL, which is not a `[providers]` entry at all
    /// (`validate_pools` refuses a pool name that collides with one), so
    /// resolving through it yields a name no provider lookup can answer -- and
    /// every decision keyed on the pair then falls through to a default. A live
    /// `DispatchTarget` for the seat carries the MEMBER as its `provider_name`
    /// (see `chain::dispatch_target_for_seat`), so the member is what keeps this
    /// resolution and the dispatch path naming one identity.
    ///
    /// The CONFIGURED-model arm behind the resolved one is not a nicety: it is what
    /// a cold boot resolves in, before the resolved table is installed, and what a
    /// Router whose provider build failed leaves behind permanently. The learn path
    /// keys entries on such a target either way, so an identity that resolved only
    /// through the resolved table would return an empty nickname for every one of
    /// them -- and an empty nickname can never match a model-scoped override or
    /// opt-in tier, so the operator's own `provider:model` entry would read as
    /// absent on exactly the boot that restored the verdict.
    pub(super) fn override_identity_for(&self, state_key: &str) -> (String, String) {
        if let Some(model) = self.resolved_models.get(state_key) {
            return (model.provider_name.clone(), state_key.to_string());
        }
        if let Some((base, label)) = crate::seat_pool::split_seat_state_key(state_key) {
            // The member entry when the label names one, the base model's own
            // provider otherwise -- a `#`-suffixed key whose label resolves nothing
            // still has a base that does. Resolved table first, then the config, so
            // a reload that repointed a nickname is honoured over the static tables.
            let base_provider = self
                .resolved_models
                .get(base)
                .map(|model| model.provider_name.clone())
                .or_else(|| self.config.models.get(base).map(|m| m.provider.clone()));
            if let Some(base_provider) = base_provider {
                let provider_name = if self.config.providers.contains_key(label) {
                    label.to_string()
                } else {
                    base_provider
                };
                return (provider_name, base.to_string());
            }
        }
        (state_key.to_string(), String::new())
    }

    /// The provider-kind token for a learned-registry `state_key`.
    ///
    /// THE single owner of this resolution. Two surfaces need it -- restating
    /// a survivor's persisted row across a reload boundary, and removing a
    /// keyed entry on operator purge -- and both must agree exactly, because
    /// the kind feeds `normalize_capability_key`: two call sites disagreeing
    /// would compute different registry keys for the same target and each
    /// would silently miss the other's rows.
    ///
    /// Resolves through the same shared `override_identity_for` map the
    /// override comparison uses, so a pooled seat key resolves through its
    /// base model exactly as it does there. An unresolvable key yields the empty string
    /// rather than a guess: an empty kind is INERT in the normalization
    /// (only the exact `bedrock` token reduces a key), so it reconstructs the
    /// identical key instead of corrupting it.
    pub fn provider_kind_for_state_key(&self, state_key: &str) -> &str {
        // A learned lane names its egressing provider entry outright, and every
        // learned key is one, so the entry's kind is the answer whenever the
        // key parses to a configured entry. The runtime-key readings below
        // remain for a key that is not a lane.
        if let Some(kind) = crate::state_key::StateKey::parse(state_key)
            .and_then(|lane| self.kind_of_provider(lane.provider_entry()))
        {
            return kind;
        }
        // Resolved identity first: a live row is the truth a dispatch would use,
        // so a reload that repointed a nickname is honoured over the config
        // tables.
        let (provider_name, nickname) = self.override_identity_for(state_key);
        if !nickname.is_empty()
            && let Some(kind) = self.kind_of_provider(&provider_name)
        {
            return kind;
        }
        // A model CONFIGURED but absent from the resolved table -- what a
        // provider that failed to build leaves behind. The learn path still keys
        // entries on such a target, so its kind must still resolve: falling
        // through to the provider-name lookup below would yield the empty kind,
        // which silently changes the registry key on any provider whose
        // normalization is not the identity (only `bedrock` today).
        //
        // A `#`-suffixed key tries its MEMBER label before its base, matching
        // `override_identity_for`'s order above: the two are read together for
        // one key (the pair names the target, the kind normalizes its capability
        // token), so a kind drawn from the base while the name came from the
        // member would describe two different provider entries as one identity.
        let seat_halves = crate::seat_pool::split_seat_state_key(state_key);
        if let Some(kind) = self
            .configured_model_kind(state_key)
            .or_else(|| seat_halves.and_then(|(_base, label)| self.kind_of_provider(label)))
            .or_else(|| seat_halves.and_then(|(base, _label)| self.configured_model_kind(base)))
        {
            return kind;
        }
        // A provider-scoped key (legacy or direct construction, no model scope).
        // Last, so a model shape never resolves through a same-named provider.
        self.kind_of_provider(state_key).unwrap_or("")
    }

    /// The kind of the provider a CONFIGURED model names, or `None` when the
    /// nickname is not in `[models]` or its provider is not in `[providers]`.
    fn configured_model_kind(&self, nickname: &str) -> Option<&str> {
        let model = self.config.models.get(nickname)?;
        self.kind_of_provider(&model.provider)
    }

    /// The stable kind token of a configured provider, or `None` when absent.
    fn kind_of_provider(&self, provider_name: &str) -> Option<&str> {
        self.config
            .providers
            .get(provider_name)
            .map(|p| p.kind_str())
    }

    /// Record a learned negative through the generation barrier.
    ///
    /// THE entry point for the learn path. Submits this Router's generation as
    /// the persistence stamp; no key is catalog-scoped, so an observation is
    /// accepted regardless of the generation it arrives through, and the
    /// shared registry means it lands in the store the published Router reads.
    /// A refusal ([`crate::learned_capability::GenerationOutcome::Stale`] once
    /// this Router's learning is closed) means the caller emits no ledger
    /// event and bumps no metric.
    ///
    /// A key that is, or normalizes into, the envelope-field namespace is
    /// refused with [`crate::learned_capability::GenerationOutcome::FieldNamespace`]
    /// and nothing is recorded: field verdicts are written only by the
    /// field-repair guard, through its own identity.
    ///
    /// Also reports `Stale`, with nothing recorded, when this Router has
    /// learning disabled or a later publication that disabled learning closed
    /// the learning lifetime this Router was published at.
    pub fn observe_learned_capability(
        &self,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> crate::learned_capability::GenerationOutcome<crate::learned_capability::ObserveOutcome>
    {
        self.learning_admission()
            .and_then(|admission| {
                self.observe_learned_capability_in(admission, key, evidence, now)
                    .ok()
            })
            .unwrap_or(crate::learned_capability::GenerationOutcome::Stale)
    }

    /// [`Self::observe_learned_capability`] under a caller-held `admission`
    /// instead of this Router's current one, for evidence whose scope was
    /// taken earlier and may have outlived a reload.
    pub(super) fn observe_learned_capability_in(
        &self,
        admission: crate::learned_capability::LearningAdmission,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Result<
        crate::learned_capability::GenerationOutcome<crate::learned_capability::ObserveOutcome>,
        crate::learned_capability::LearningClosed,
    > {
        self.learned_capabilities
            .observe_admitted(admission, key, evidence, now)
    }

    /// Record a verified positive through the generation barrier, with the same
    /// staleness rule as [`Self::observe_learned_capability`], including its
    /// `Stale` answer for a disabled or closed learning lifetime.
    pub fn observe_verified_capability(
        &self,
        state_key: &str,
        feature_key: &str,
        provider_kind: &str,
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> crate::learned_capability::GenerationOutcome<crate::learned_capability::PositiveOutcome>
    {
        let key = LearnKey {
            state_key,
            feature_key_raw: feature_key,
            provider_kind,
        };
        self.learning_admission()
            .and_then(|admission| {
                self.observe_verified_capability_in(admission, key, source, evidence_class, now)
                    .ok()
            })
            .unwrap_or(crate::learned_capability::GenerationOutcome::Stale)
    }

    /// [`Self::observe_verified_capability`] under a caller-held `admission`,
    /// with the same staleness rule.
    pub(super) fn observe_verified_capability_in(
        &self,
        admission: crate::learned_capability::LearningAdmission,
        key: LearnKey<'_>,
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> Result<
        crate::learned_capability::GenerationOutcome<crate::learned_capability::PositiveOutcome>,
        crate::learned_capability::LearningClosed,
    > {
        self.learned_capabilities.observe_positive_admitted(
            admission,
            key,
            source,
            evidence_class,
            now,
        )
    }

    /// The act-side routing decision, through the generation barrier.
    ///
    /// `None` means the guarded read was refused (a purge holds the key's
    /// lease); the generation alone never refuses, since no key is
    /// catalog-scoped. The caller treats it as no verdict.
    /// Reached only from tests today: the production read path wants the
    /// generation and the verified bit alongside the decision and calls
    /// `beta_reading_with_generation`. Kept because it is the narrowest read
    /// and the barrier tests assert on it directly.
    #[cfg(test)]
    pub(crate) fn acting_negative_for_generation(
        &self,
        state_key: &str,
        feature_key: &str,
        provider_kind: &str,
        now: Instant,
    ) -> Option<crate::learned_capability::RoutingDecision> {
        self.learned_capabilities
            .acting_negative_in_generation(
                self.registry_generation(),
                state_key,
                feature_key,
                provider_kind,
                now,
            )
            .map(|(decision, _generation)| decision)
    }

    /// Clear a keyed entry (the probe settlement) through the generation
    /// barrier. A clear on a Router with learning disabled, or after a
    /// publication that disabled learning closed this Router's learning
    /// lifetime, is a clear of learned state like any other: it reports
    /// `Stale` with nothing removed, so no cleared event rides out to the
    /// ledger.
    pub fn clear_learned_capability(
        &self,
        state_key: &str,
        feature_key: &str,
        provider_kind: &str,
    ) -> crate::learned_capability::GenerationOutcome<bool> {
        self.learning_admission()
            .and_then(|admission| {
                self.learned_capabilities
                    .remove_keyed_admitted(admission, state_key, feature_key, provider_kind)
                    .ok()
            })
            .unwrap_or(crate::learned_capability::GenerationOutcome::Stale)
    }

    /// Whether the capability is verified-working, or `false` when the
    /// guarded read is refused.
    ///
    /// `false` falls through to the ordinary no-positive path. Reached
    /// only from tests: the feature filter takes the verified bit from its one
    /// `beta_reading_with_generation` read.
    #[cfg(test)]
    pub(crate) fn is_verified_working_or_false(
        &self,
        state_key: &str,
        feature_key: &str,
        provider_kind: &str,
        now: Instant,
    ) -> bool {
        self.learned_capabilities
            .is_verified_working_in_generation(
                self.registry_generation(),
                state_key,
                feature_key,
                provider_kind,
                now,
            )
            .unwrap_or(false)
    }

    /// The act-side routing decision AND the effective persistence generation it
    /// was read under.
    ///
    /// The generation is paired with the read under one guard, so a probe
    /// admission derived from this decision settles against the generation that
    /// GRANTED it -- not one sampled later, which a boundary could have moved.
    /// A stale read yields `Allow` and the live generation: there is no verdict
    /// to act on, so nothing will be admitted from it. Reached only from tests:
    /// the dispatch path reads through `beta_reading_with_generation`.
    #[cfg(test)]
    pub(crate) fn acting_negative_with_generation(
        &self,
        state_key: &str,
        feature_key: &str,
        provider_kind: &str,
        now: Instant,
    ) -> (crate::learned_capability::RoutingDecision, u64) {
        match self.learned_capabilities.acting_negative_in_generation(
            self.registry_generation(),
            state_key,
            feature_key,
            provider_kind,
            now,
        ) {
            Some((decision, generation)) => (decision, generation),
            None => (
                crate::learned_capability::RoutingDecision::Allow,
                self.registry_generation(),
            ),
        }
    }

    /// A beta flag's or feature key's learned verdict AND the effective
    /// persistence generation it was read under, through the generation
    /// barrier in one acquisition. A stale or purge-held read yields
    /// `NoVerdict` and the live generation: nothing will be admitted from it.
    pub(crate) fn beta_reading_with_generation(
        &self,
        state_key: &str,
        feature_key: &str,
        provider_kind: &str,
        claim: crate::learned_capability::ProbeClaim,
        now: Instant,
    ) -> (crate::learned_capability::BetaLaneReading, u64) {
        self.learned_capabilities
            .beta_reading_in_generation(
                self.registry_generation(),
                state_key,
                feature_key,
                provider_kind,
                claim,
                now,
            )
            .unwrap_or((
                crate::learned_capability::BetaLaneReading::NoVerdict,
                self.registry_generation(),
            ))
    }

    /// Read-only snapshot of the learned-capability registry in the fixed
    /// contract shape: every resident entry recorded under the kind this
    /// Router's config gives its lane. `&self` delegate over the private
    /// `learned_capabilities` registry so the status surface can surface
    /// learned entries without reaching into the field.
    ///
    /// A version another kind wrote (an outgoing Router's late write after a
    /// kind-flip reload) is left out: it never acts for this Router, and the
    /// next owner sweep removes it.
    ///
    /// Each row carries the value its verdict applies at the incarnation the
    /// row was captured at (see [`Router::with_restated_value`]); a value the
    /// store holds for a later lifecycle is never attributed to it.
    pub fn learned_capability_snapshot(
        &self,
    ) -> Vec<crate::learned_capability::LearnedRegistryEntry> {
        self.learned_capabilities
            .owned_recorded_snapshot(|state_key| self.provider_kind_for_state_key(state_key))
            .into_iter()
            .map(|recorded| self.with_restated_value(recorded).into_entry())
            .collect()
    }

    /// Read-only snapshot of every resident seed-clear marker, in key order.
    /// `&self` delegate over the private `learned_capabilities` registry, as
    /// [`Router::learned_capability_snapshot`] is, so the status surface can
    /// render cleared seed cells without holding the registry itself.
    pub fn learned_seed_clear_snapshot(&self) -> Vec<crate::learned_capability::SeedClearMarker> {
        self.learned_capabilities.seed_clear_snapshot()
    }

    /// The reasoning-replay lifecycle riding on the learned-capability
    /// registry. `&self` delegate over the private field, so the dispatch
    /// arm claims a carry slot and settles it without reaching inside.
    pub(crate) fn learned_replay(&self) -> &crate::learned_replay::ReplayLearnRegistry {
        &self.learned_replay
    }

    /// The envelope-field verdict lifecycle riding on the SAME
    /// learned-capability registry. `&self` delegate over the private field,
    /// exactly as [`Router::learned_replay`] is, so the repair arm admits and
    /// settles without reaching inside.
    ///
    /// Sharing the registry is what makes a field verdict carry across a hot
    /// reload, reach the doctor surfaces, and replay from the ledger on the
    /// same terms as every other capability key -- this type owns only the
    /// in-flight coordination.
    pub(crate) fn field_verdicts(&self) -> &crate::field_verdict::FieldVerdictRegistry {
        &self.field_verdicts
    }

    /// Acknowledge that the capability event describing a field verdict's
    /// observation has DURABLY LANDED, so its count may back pre-flight
    /// eligibility.
    ///
    /// THE production entry point for the live acknowledgment, and the reason the
    /// feature does not need a restart: a reactive repair mints a verdict and rides
    /// a [`CapabilityLearnEvent`] out, the daemon commits that row through the
    /// ACKNOWLEDGED batch path, and on the commit it calls this -- so the next
    /// request on that lane plans pre-flight against evidence that is actually on
    /// disk.
    ///
    /// `state_key`, `capability_key`, `provider_kind`, `generation`, and
    /// `incarnation` are the event's OWN fields, carried verbatim from the guarded
    /// mutation that produced it. Nothing is re-derived: a caller that re-read the
    /// live incarnation would be acknowledging whatever lifecycle is resident now
    /// rather than the one whose row committed, which is exactly the
    /// stale-acknowledgment case the generation and incarnation checks exist to
    /// refuse.
    ///
    /// `false` when the acknowledgment was refused and nothing moved: the identity
    /// is no longer acting under that generation, or its lifecycle was superseded
    /// while the write was in flight. A caller has nothing to do about either --
    /// the verdict it describes is gone -- so the boolean is for diagnostics and
    /// for tests, not for control flow.
    ///
    /// Takes only a normalized capability key, not a raw field path: the key is
    /// read off the event the registry itself produced, so re-minting it from a
    /// path here could only ever disagree with the check that admitted it.
    pub fn acknowledge_durable_field_confirmation(
        &self,
        state_key: &str,
        capability_key: &str,
        provider_kind: &str,
        generation: u64,
        incarnation: u64,
        observations: u32,
    ) -> bool {
        let Some(lane) = crate::state_key::StateKey::parse(state_key) else {
            return false;
        };
        let key = crate::field_verdict::FieldVerdictKey::from_capability_key(
            lane,
            capability_key.to_string(),
            provider_kind.to_string(),
        );
        self.field_verdicts.acknowledge_durable_confirmation(
            &key,
            generation,
            incarnation,
            observations,
            Instant::now(),
        )
    }

    /// Learn-path capture, called from both dispatch error arms beside
    /// [`Router::emit_class_observability`]. On an eligible, deduped
    /// capability rejection it records a learned negative in the registry,
    /// emits a structured WARN, and (once the entry is acting) rides a
    /// [`CapabilityLearnEvent`] out on `meta`.
    ///
    /// Every gate short-circuits, so a common (non-capability) failure
    /// pays only the cheap early checks. The full eligibility gate (all
    /// must hold): the kill switch is on; the upstream fault is a request
    /// fault (400/422); the target does not dispatch on a forwarded credential; the resolver attributes the fault
    /// to a canonical capability; and the capability is a member of
    /// the request's derived feature set
    /// (`super::field_repair::request_feature_keys`'s catalog+field
    /// vocabulary). The resolver keys on the request-capability namespace, so this final
    /// membership check learns a negative ONLY for a capability the request
    /// actually carried -- a misbehaving upstream naming an off-request
    /// param never plants a routing entry.
    ///
    /// `dedupe` carries one [`LearnDedupeKey`] per deduped signal for the
    /// life of a single request: the error arm fires per attempt, so a
    /// same-request retry (or a per-target re-entry) must never manufacture
    /// a second observation and falsely confirm an inferred signal.
    ///
    /// A capability in `untranslated` never learns: the attempt's egress kept
    /// it off the wire, so the rejection cannot be about it.
    ///
    /// `resolved` is the resolver's attribution of `err`, made once by the
    /// learning engine's arbitration; `None` routes to the drift observers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_for_learning(
        &self,
        err: &Error,
        cf: &ClassifiedFailure,
        target: &DispatchTarget,
        req: &ChatRequest,
        untranslated: &UntranslatedCapabilities,
        resolved: Option<(String, SignalTier, FailurePhase)>,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        if !self.config.capability.enabled {
            return;
        }
        let Error::Upstream {
            status: status @ (400 | 422),
            upstream_code,
            ..
        } = err
        else {
            return;
        };
        let upstream_status = *status;
        if target.use_forwarded_credential {
            return;
        }
        let Some(provider_kind) = target.provider_kind else {
            return;
        };
        // BEFORE the capability resolver, and deliberately independent of it:
        // the two questions are orthogonal. A rejection can resolve to a catalog
        // capability and still name no field of the envelope, so hanging this on
        // the resolver's `None` branch (where the two matcher-drift observers
        // sit) would under-count exactly the traffic where the parser is blind
        // while the matcher is not.
        self.observe_unlocalized_field_rejection(err, cf, target, dedupe);
        let Some(resolved) = resolved else {
            self.observe_bedrock_validation_drift(provider_kind, err, target, dedupe);
            self.observe_feature_naming_drift(provider_kind, cf, target, req, dedupe);
            return;
        };
        if untranslated.names(&resolved.0) {
            return;
        }
        self.commit_learned_observation(
            resolved,
            &cf.class,
            err,
            upstream_status,
            upstream_code.as_deref(),
            provider_kind,
            target,
            req,
            dedupe,
            meta,
            probe_guard,
        );
    }

    /// Given a resolved `(capability, tier, phase)` for an eligible upstream
    /// request fault, apply the remaining mint gates and -- when they all hold
    /// -- record the learned negative, emit the structured WARN, and ride a
    /// [`CapabilityLearnEvent`] out on `meta`.
    ///
    /// Beyond the request-membership, mask, probe-settle, and per-request
    /// dedupe gates shared with the F1 wire-token path, an F2 feature-naming
    /// candidate mints ONLY when both hold: the evidence is self-identifying of
    /// a deterministic request fault (an inferred or transient-derived F2 never
    /// mints -- [`f2_evidence_is_mintable`]), and no F1 negative for the same
    /// capability was already observed earlier in this attempt chain (a
    /// cross-lane fallback must not blind-mint an F2 after an F1 strip on a
    /// sibling lane; the reverse ordering self-heals -- no deferred-commit
    /// state machine). Every F1 mint records an [`LearnDedupeKey::F1Seen`]
    /// marker so a later same-chain F2 candidate is suppressed with a dedicated
    /// WARN + counter.
    ///
    /// Split from [`Router::observe_for_learning`] so the mint pipeline can be
    /// driven with a provisional F2 resolution in tests -- the production F2
    /// tables ship empty, so the real resolver never returns F2 on live input.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_learned_observation(
        &self,
        resolved: (String, SignalTier, FailurePhase),
        class: &FailureClass,
        err: &Error,
        upstream_status: u16,
        upstream_code: Option<&str>,
        provider_kind: &'static str,
        target: &DispatchTarget,
        req: &ChatRequest,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        let (feature_key, tier, phase) = resolved;
        // A field-namespace key is minted only through the field-repair guard,
        // from a validated field path: a closed-table row's, or a carried
        // client member's the generic arm removed. Here it could only have
        // come from upstream text echoing a client-chosen token (a tool type
        // spelled in the namespace), and the membership gate below would
        // admit it because the same client put it in the request. The
        // NORMALIZED key is checked too: that is what the registry stores,
        // and Bedrock reduces a dotted key to one of its segments.
        if crate::field_capability::learned_key_enters_field_namespace(&feature_key, provider_kind)
        {
            return;
        }
        // Request-membership gate: learn a negative ONLY for a capability the
        // request actually carried. `request_features` is the act-side lookup
        // vocabulary (`super::field_repair::request_feature_keys`'s
        // catalog+field output); the resolver now emits
        // canonical act-side keys, so a genuine rejection is a member by
        // construction -- `response_format` -> `structured_output` for a
        // request whose `output_config.format` was set, and a tool-type
        // passthrough for a request that carried that tool type. A resolved
        // key the request never sent (a poisoned or spurious upstream param,
        // or a capability with no act-side derivation -- an inferred `prefill`,
        // a paramless geo-block token) fails the check and never learns, so a
        // misbehaving upstream cannot plant a routing entry the act side could
        // never look up. This is the gate the original cross-namespace check
        // meant to be: correct now that both sides meet on identical keys.
        let request_features =
            super::field_repair::request_feature_keys(self.field_repair_table(), req);
        if !request_features.contains(&feature_key) {
            return;
        }
        let state_key = target.state_key.clone();
        let Some(learned_key) = target.learned_key(&feature_key).map(str::to_string) else {
            return;
        };
        if self.suppress_masked_learn(target, &learned_key, &feature_key, provider_kind, dedupe) {
            return;
        }
        // If this target was admitted as the single re-probe for this same
        // capability, the rejection SETTLES the probe instead of feeding the
        // observe path.
        if self.settle_probe_rejection(
            &ProbeRejection {
                learned_key: &learned_key,
                feature_key: &feature_key,
                provider_kind,
                upstream_status,
                request_features: &request_features,
            },
            dedupe,
            meta,
            probe_guard,
        ) {
            return;
        }
        // F2 mint gates. A feature-naming negative is minted only on
        // self-identifying evidence of a deterministic request fault, and never
        // when an ACTING F1 negative for this same capability was already
        // observed earlier in this attempt chain -- otherwise a later cross-lane
        // 400 could blind-mint an F2 for a capability an F1 strip on a sibling
        // lane already handled. The suppression WARN dedupes on the capability
        // alone (the signal is per-chain, not per-lane), so N demoted lanes
        // surface exactly one WARN + counter bump per request.
        if phase == FailurePhase::F2 {
            if !f2_evidence_is_mintable(tier, class) {
                return;
            }
            if dedupe.contains(&LearnDedupeKey::F1Seen {
                feature_key: feature_key.clone(),
            }) {
                if dedupe.insert(LearnDedupeKey::F2Suppressed {
                    feature_key: feature_key.clone(),
                }) {
                    self.metrics.incr_f2_same_chain_suppressed();
                    tracing::warn!(
                        event = "suppression",
                        state_key = %routectl_core::sanitize_for_log(&state_key),
                        capability_key = %feature_key,
                        phase = FailurePhase::F2.as_str(),
                        "f2 feature-naming negative suppressed: same-chain f1 already observed for this capability",
                    );
                }
                return;
            }
        }
        let upstream_param = crate::capability_matcher::upstream_param(err);
        self.mint_learned_negative(
            LearnedMint {
                learned_key,
                feature_key,
                state_key: &state_key,
                provider_kind,
                tier,
                phase,
                upstream_status,
                upstream_code,
                upstream_param,
                request_features,
            },
            dedupe,
            meta,
        );
    }

    /// Whether an operator `force_supported` override masks `feature_key` on
    /// this target, so its rejection must not be learned. The act side already
    /// short-circuits both the routing verdict and the probe admission for a
    /// masked cell, so it never claims a re-probe slot; here the learn is
    /// suppressed too, and the resident entry keeps decaying on its own clock.
    ///
    /// The upstream still rejected what the operator forced on, so the
    /// contradiction is surfaced once per request with its own counter.
    /// Capability token and state key only, never a request body.
    pub(super) fn suppress_masked_learn(
        &self,
        target: &DispatchTarget,
        learned_key: &str,
        feature_key: &str,
        provider_kind: &'static str,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) -> bool {
        if !self.override_forces_supported(target, feature_key, provider_kind) {
            return false;
        }
        if dedupe.insert(LearnDedupeKey::Capability {
            learned_key: learned_key.to_string(),
            feature_key: feature_key.to_string(),
        }) {
            self.metrics.incr_mask_suppressed();
            tracing::warn!(
                event = "suppression",
                state_key = %routectl_core::sanitize_for_log(&target.state_key),
                capability_key = %feature_key,
                "force_supported override contradicted: masked capability still rejected upstream",
            );
        }
        true
    }

    /// Settle a rejection of `feature_key` against this target's held
    /// re-probe for the same capability. Returns `true` when the rejection
    /// was consumed by the probe (applied, stale or its hold lost) and the
    /// caller must not observe or mint it.
    ///
    /// An applied settlement refreshes the entry with capped backoff, which
    /// owns the observation bump and expiry, and inserts the dedupe key so a
    /// same-request retry that hits this capability again does not re-observe
    /// the entry the probe refreshed. A settlement whose hold was lost leaves
    /// the entry alone and inserts the same key. When a resident negative was really
    /// backed off, one [`CapabilityLearnEvent`] of class [`RECHECK_REFUSED`]
    /// rides out on `meta`, so a restart reaches the same deadline.
    pub(super) fn settle_probe_rejection(
        &self,
        rejection: &ProbeRejection<'_>,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) -> bool {
        let &ProbeRejection {
            learned_key,
            feature_key,
            provider_kind,
            upstream_status,
            request_features,
        } = rejection;
        let (settlement, refused) =
            probe_guard.settle_refused(learned_key, feature_key, provider_kind);
        if let Some(refused) = refused {
            ride_out(
                CapabilityLearnEvent {
                    persistence_generation: refused.generation,
                    incarnation: refused.incarnation,
                    state_key: learned_key.to_string(),
                    capability_key: feature_key.to_string(),
                    provider_kind: provider_kind.to_string(),
                    signal_tier: refused.value.tier,
                    observations: refused.value.observations,
                    upstream_status,
                    remapped: false,
                    request_features: request_features.to_vec(),
                    phase: refused.value.phase,
                    source: refused.value.source,
                    value: None,
                    evidence_class: Some(RECHECK_REFUSED),
                    settled_at: Some(refused.value.settled_at),
                },
                meta,
            );
        }
        match settlement {
            // A STALE settlement released its admission but recorded nothing, so
            // none of the consequences below may follow: no probe-failure metric
            // (no probe failure was booked), no F1Seen marker (nothing was
            // reconfirmed), and no dedupe key (there is no refreshed entry for a
            // retry to avoid re-observing). It still stops the caller: the
            // observe path would mint against a generation the daemon left.
            super::runtime_gate::SameCapabilitySettlement::Stale => true,
            super::runtime_gate::SameCapabilitySettlement::NoMatch => false,
            settled @ (super::runtime_gate::SameCapabilitySettlement::Applied
            | super::runtime_gate::SameCapabilitySettlement::HoldLost) => {
                // The upstream did reject the capability, so both arms leave
                // the request-local keys below. Only a held re-probe booked a
                // failure on the entry.
                if settled == super::runtime_gate::SameCapabilitySettlement::Applied {
                    self.metrics.incr_probe_failures();
                }
                // A re-probe that reconfirms an F1 negative is F1 evidence for this
                // capability earlier in this attempt chain (criterion (c) reads
                // "no F1 seen", not "no F1 freshly minted"): record F1Seen so a
                // later cross-lane F2 candidate is suppressed rather than
                // blind-minted past the reconfirmed F1. Phase-conditional -- a
                // reconfirmed F2 must NOT set it, or a sibling lane's own F2 would
                // be wrongly suppressed.
                if self.settled_negative_phase(learned_key, feature_key, provider_kind)
                    == Some(FailurePhase::F1)
                {
                    dedupe.insert(LearnDedupeKey::F1Seen {
                        feature_key: feature_key.to_string(),
                    });
                }
                dedupe.insert(LearnDedupeKey::Capability {
                    learned_key: learned_key.to_string(),
                    feature_key: feature_key.to_string(),
                });
                true
            }
        }
    }

    /// Record one learned negative through the generation barrier, deduped per
    /// request on `(learned key, capability)`, emit the structured learn WARN,
    /// and -- when the entry acts -- ride a [`CapabilityLearnEvent`] out on
    /// `meta`, except for [`MODEL_ACCESS`], which is kept in memory only. Every
    /// caller has already applied its own eligibility gates.
    pub(super) fn mint_learned_negative(
        &self,
        mint: LearnedMint<'_>,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
    ) {
        let LearnedMint {
            learned_key,
            feature_key,
            state_key,
            provider_kind,
            tier,
            phase,
            upstream_status,
            upstream_code,
            upstream_param,
            request_features,
        } = mint;
        // The generic mint never writes the field namespace: only the
        // field-repair guard mints there, through its own registry calls. The
        // stored key is the NORMALIZED one, so that is the one tested.
        if crate::field_capability::learned_key_enters_field_namespace(&feature_key, provider_kind)
        {
            return;
        }
        // One observation per request per (learned key, feature): a retry, a
        // per-target re-entry, or a sibling target on the same lane that hits
        // this arm again is dropped here.
        if !dedupe.insert(LearnDedupeKey::Capability {
            learned_key: learned_key.clone(),
            feature_key: feature_key.clone(),
        }) {
            return;
        }

        // Through this Router's learning lifetime: a negative after a
        // publication that disabled learning is refused, so it neither lands
        // in the shared registry nor rides an event out.
        let Some(admission) = self.learning_admission() else {
            dedupe.remove(&LearnDedupeKey::Capability {
                learned_key,
                feature_key,
            });
            return;
        };
        let outcome = self.learned_capabilities.observe_counted_admitted(
            admission,
            crate::learned_capability::LearnKey {
                state_key: &learned_key,
                feature_key_raw: &feature_key,
                provider_kind,
            },
            crate::learned_capability::NegativeEvidence {
                tier,
                phase,
                source: EvidenceSource::Live,
                // An ordinary refusal carries no evidence class; a refused
                // re-probe and the positive-detection verdicts do.
                evidence_class: None,
            },
            Instant::now(),
        );
        // The generation, the outcome, and the observation count all come FROM
        // the mutation under one guard. Reading the count separately (a second
        // snapshot after this guard releases) could straddle a sibling
        // observation on the same key and stamp this event with a count it never
        // captured. Both refusals return without an event: a stale observation
        // describes a catalog revision the daemon left, and a lease-refused one
        // would refresh an entry a purge already captured. Neither may leave the
        // dedupe entry installed either -- the mutation this request attempted
        // never happened, so the entry must not block a same-request retry once
        // the refusal condition clears (a released lease, a caught-up
        // generation, a beta lane with an unleased entry again); undo the
        // speculative insert above on every refusal arm.
        let (observe_outcome, observations, persistence_generation, incarnation) = match outcome {
            Ok(crate::learned_capability::GenerationOutcome::Applied {
                value: (observe_outcome, observations),
                generation,
                incarnation,
            }) if observe_outcome != crate::learned_capability::ObserveOutcome::Refused => {
                (observe_outcome, observations, generation, incarnation)
            }
            _ => {
                dedupe.remove(&LearnDedupeKey::Capability {
                    learned_key,
                    feature_key,
                });
                return;
            }
        };
        let acting = matches!(
            observe_outcome,
            crate::learned_capability::ObserveOutcome::Acting
        );
        // An F1 negative records the cross-lane marker ONLY once it ACTS: a
        // self-identifying F1 acts on its first observation, an inferred F1 only
        // once corroborated. A still-pending inferred F1 must not suppress a
        // later same-chain self-identifying F2 -- weak evidence must never mask
        // strong. This mirrors the probe-settle path, which treats a
        // reconfirmed RESIDENT (already-acting) F1 as F1-seen.
        if acting && phase == FailurePhase::F1 {
            dedupe.insert(LearnDedupeKey::F1Seen {
                feature_key: feature_key.clone(),
            });
        }
        // Emit `upstream_param` ONLY when the sanitizer deemed it safe to log
        // verbatim (bounded, single-token, no whitespace/control bytes). An
        // adversarial or buggy upstream can put arbitrary text in `error.param`;
        // dropping the field entirely -- rather than logging a blank or the raw
        // string -- keeps injected content out of the operator log while the
        // closed-set `capability_key` and `upstream_code` still record.
        match upstream_param.as_deref() {
            Some(param) => tracing::warn!(
                event = "learn",
                state_key = %routectl_core::sanitize_for_log(state_key),
                lane = %routectl_core::sanitize_for_log(&learned_key),
                capability_key = %feature_key,
                provider_kind,
                upstream_status,
                upstream_code = upstream_code.unwrap_or(""),
                upstream_param = %param,
                signal_tier = tier.as_str(),
                phase = phase.as_str(),
                observations,
                acting,
                "learned-capability negative observed",
            ),
            None => tracing::warn!(
                event = "learn",
                state_key = %routectl_core::sanitize_for_log(state_key),
                lane = %routectl_core::sanitize_for_log(&learned_key),
                capability_key = %feature_key,
                provider_kind,
                upstream_status,
                upstream_code = upstream_code.unwrap_or(""),
                signal_tier = tier.as_str(),
                phase = phase.as_str(),
                observations,
                acting,
                "learned-capability negative observed",
            ),
        }

        if acting {
            self.metrics.incr_learned_negatives(phase);
            ride_out(
                CapabilityLearnEvent {
                    persistence_generation,
                    incarnation,
                    state_key: learned_key,
                    capability_key: feature_key,
                    provider_kind: provider_kind.to_string(),
                    signal_tier: tier,
                    observations,
                    upstream_status,
                    remapped: false,
                    request_features,
                    phase,
                    source: EvidenceSource::Live,
                    value: None,
                    evidence_class: None,
                    settled_at: None,
                },
                meta,
            );
        }
    }

    /// The detection phase of the resident learned negative for `(learned_key,
    /// feature_key)`, or `None` when no entry resides. Read at the probe-settle
    /// site to decide whether a reconfirmed negative is F1 evidence that must
    /// suppress a later cross-lane F2 candidate in the same attempt chain.
    fn settled_negative_phase(
        &self,
        learned_key: &str,
        feature_key: &str,
        provider_kind: &str,
    ) -> Option<FailurePhase> {
        let normalized =
            routectl_core::capability::normalize_capability_key(feature_key, provider_kind);
        self.learned_capabilities
            .recorded_snapshot()
            .into_iter()
            .find(|recorded| {
                recorded.provider_kind == provider_kind
                    && recorded.entry.state_key == learned_key
                    && recorded.entry.feature_key == normalized
            })
            .map(|recorded| recorded.entry.phase)
    }

    /// Drift observability for the Bedrock validation matcher. When the
    /// shared resolver attributed no capability yet the rejection IS a flat
    /// Bedrock `ValidationException`, the anchored-template table missed a
    /// real 400: emit a structured WARN and bump a dedicated counter so
    /// wording drift is visible instead of silently reintroducing repeat
    /// rejections. Deduped to once per request per target; only a
    /// capability-token-free signal (state_key + provider_kind) reaches the
    /// log -- never a request body or the upstream message text.
    fn observe_bedrock_validation_drift(
        &self,
        provider_kind: &str,
        err: &Error,
        target: &DispatchTarget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) {
        if provider_kind != BEDROCK_PROVIDER_KIND {
            return;
        }
        if !crate::capability_matcher::is_bedrock_validation_exception(err) {
            return;
        }
        if !dedupe.insert(LearnDedupeKey::BedrockDrift {
            state_key: target.state_key.clone(),
        }) {
            return;
        }
        self.metrics.incr_bedrock_validation_unmatched();
        tracing::warn!(
            event = "bedrock_validation_unmatched",
            state_key = %routectl_core::sanitize_for_log(&target.state_key),
            provider_kind,
            "bedrock validation rejection matched no capability template",
        );
    }

    /// Drift observability for the F2 feature-naming matcher. When the shared
    /// resolver attributed no capability yet the rejection is a deterministic
    /// request fault on a feature-carrying request against a provider that HAS
    /// a feature-naming table, the shipped-empty template table missed a real
    /// rejection shape: emit a structured DEBUG line and bump a dedicated counter so
    /// wording drift is visible instead of silently dropping the signal --
    /// exactly the discipline the Bedrock-validation drift observer applies to
    /// the wire-token table. Gated to providers that carry an F2 table so it
    /// never fires on every unresolved rejection on every provider. Deduped to
    /// once per request per target; only a capability-token-free signal
    /// (state_key + provider_kind) reaches the log -- never a request body,
    /// prompt, or the upstream message text.
    fn observe_feature_naming_drift(
        &self,
        provider_kind: &str,
        cf: &ClassifiedFailure,
        target: &DispatchTarget,
        req: &ChatRequest,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) {
        if !crate::capability_matcher::has_feature_naming_table(provider_kind) {
            return;
        }
        if !f2_class_is_deterministic(&cf.class) {
            return;
        }
        let request_features = crate::feature_keys::derive_feature_keys(
            req.tools.as_deref().unwrap_or(&[]),
            req.provider_extras.as_ref(),
            req.response_format.as_ref(),
        );
        if request_features.is_empty() {
            return;
        }
        if !dedupe.insert(LearnDedupeKey::FeatureNamingDrift {
            state_key: target.state_key.clone(),
        }) {
            return;
        }
        self.metrics.incr_feature_naming_unmatched();
        tracing::debug!(
            event = "feature_naming_unmatched",
            state_key = %routectl_core::sanitize_for_log(&target.state_key),
            provider_kind,
            "deterministic feature-carrying rejection matched no feature-naming template",
        );
    }

    /// The parser-blindness observation with its own eligibility gates, for a
    /// walk that reaches a field-eligible rejection without the learn path.
    ///
    /// The gates are the learn path's: the kill switch, a request-fault status
    /// (400/422), a target that does not dispatch on a
    /// forwarded credential, and a known provider kind. A rejection failing any
    /// of them is not one this build could have attributed, so it says nothing
    /// about the parser either.
    pub(super) fn observe_unlocalized_field_rejection(
        &self,
        err: &Error,
        cf: &ClassifiedFailure,
        target: &DispatchTarget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) {
        let Some(provider_kind) = self.field_rejection_provider_kind(err, target) else {
            return;
        };
        self.observe_field_parser_blindness(provider_kind, cf, err, target, dedupe);
    }

    /// The provider kind of a rejection the field parser could have been
    /// asked to localize, or `None` when one of the learn path's eligibility
    /// gates refuses it (see [`Self::observe_unlocalized_field_rejection`]).
    pub(super) fn field_rejection_provider_kind(
        &self,
        err: &Error,
        target: &DispatchTarget,
    ) -> Option<&'static str> {
        if !self.config.capability.enabled || target.use_forwarded_credential {
            return None;
        }
        if !matches!(
            err,
            Error::Upstream {
                status: 400 | 422,
                ..
            }
        ) {
            return None;
        }
        target.provider_kind
    }

    /// Blindness observability for the envelope-field rejection parser. When a
    /// rejection's CLASS could have named a field of the request envelope and
    /// it resolved no repair row, count why: the parser located no path at all
    /// (`parser_unlocalized`, blindness), or it located a path the lane's
    /// repair table has no row for (`field_named_no_row`). Without the split, a
    /// rejection naming a field routectl simply does not repair would read as
    /// a parser that cannot see.
    ///
    /// Modeled on the two matcher-drift observers above, and deduped the same
    /// way -- once per request per target per counter, so a same-request retry
    /// or a per-target re-entry cannot inflate the rate.
    ///
    /// COUNTED BUT NOT LOGGED AT ALL, unlike `observe_bedrock_validation_drift`
    /// (WARN) and `observe_feature_naming_drift` (DEBUG). Those fire only when a
    /// rejection shape a table was built for went unmatched, which is rare and
    /// actionable per occurrence. This one is the ORDINARY case on real traffic
    /// -- most caller-shaped 4xxs are not field rejections at all -- so a WARN
    /// per occurrence would be noise an operator learns to ignore, and the
    /// signal is the ratio against the localized counts rather than any single
    /// line. The status surface reports the counters the ratio is derived from.
    ///
    /// Only the count leaves this function: no state key, no provider, no
    /// upstream text, so nothing about a rejection's content can reach a log
    /// through it.
    fn observe_field_parser_blindness(
        &self,
        provider_kind: &str,
        cf: &ClassifiedFailure,
        err: &Error,
        target: &DispatchTarget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) {
        match Self::unresolved_field_rejection(
            self.field_repair_table(),
            &cf.class,
            err,
            provider_kind,
            target.egress_kind,
        ) {
            Some(UnresolvedFieldRejection::Unlocated) => {
                self.count_parser_unlocalized(target, dedupe);
            }
            Some(UnresolvedFieldRejection::NamedNoRow) => {
                self.count_field_named_no_row(target, dedupe);
            }
            None => {}
        }
    }

    /// Count one rejection the field parser did not localize, at most once
    /// per request per target. Also fed by a rejection laid to a defective
    /// transcript, which no field verdict may be drawn from whatever path it
    /// names.
    pub(super) fn count_parser_unlocalized(
        &self,
        target: &DispatchTarget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) {
        if dedupe.insert(LearnDedupeKey::FieldParserUnlocalized {
            state_key: target.state_key.clone(),
        }) {
            self.metrics.incr_parser_unlocalized();
        }
    }

    /// Count one rejection whose located field path resolved no repair row,
    /// at most once per request per target.
    fn count_field_named_no_row(
        &self,
        target: &DispatchTarget,
        dedupe: &mut HashSet<LearnDedupeKey>,
    ) {
        if dedupe.insert(LearnDedupeKey::FieldNamedNoRow {
            state_key: target.state_key.clone(),
        }) {
            self.metrics.incr_field_named_no_row();
        }
    }
}

/// True when a resolved F2 feature-naming candidate is eligible to mint a
/// learned negative on its evidence alone: self-identifying tier (an inferred
/// F2 never mints) of a deterministic request-fault class. This is the
/// F2-specific half of the mint gate; the request-membership, mask,
/// probe-settle, and same-chain-F1 gates are applied separately at the mint
/// site.
pub(super) fn f2_evidence_is_mintable(tier: SignalTier, class: &FailureClass) -> bool {
    tier == SignalTier::SelfIdentifying && f2_class_is_deterministic(class)
}

/// True when `class` is a deterministic request fault an F2 feature-naming
/// negative may be minted from: `BadRequest` or `FeatureUnsupported`. Every
/// transient or server-side class returns `false`, so a transient can never
/// plant an F2 negative. A new `#[non_exhaustive]` `FailureClass` variant defaults to
/// rejected (the safe side) until it is explicitly admitted here.
pub(super) const fn f2_class_is_deterministic(class: &FailureClass) -> bool {
    matches!(
        class,
        FailureClass::BadRequest | FailureClass::FeatureUnsupported { .. }
    )
}

#[cfg(test)]
#[path = "learn_capture_tests.rs"]
mod learn_capture_tests;

#[cfg(test)]
#[path = "capability_learn_forwarded_gate_tests.rs"]
mod capability_learn_forwarded_gate_tests;
