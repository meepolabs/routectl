//! A model one Codex account may not use: recognizing the refusal, learning
//! it for that account and model, and forgetting it.
//!
//! The fact is an ordinary learned negative under the lane (provider entry
//! plus upstream model) and the constant key [`MODEL_ACCESS`], with two
//! differences. It lives in memory only: no ledger row is written for it, its
//! clear or its purge, and boot replay skips the key. And it describes the
//! login behind the entry rather than the entry, so it is dropped whenever
//! that login may have changed.
//!
//! Every change an answer makes runs under [`Router::under_current_login`],
//! and every forget holds the same account lock after the change it follows,
//! so an answer from a replaced login never outlives the forget. The exception
//! is a credentials reload whose rebuild fails: the login's generation does not
//! advance then, and a late answer about the old login can still teach.

use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

use routectl_auth::{CredentialRef, SecretRef};
use routectl_core::capability::{FailurePhase, MODEL_ACCESS, SignalTier};
use routectl_core::{Error, sanitize_for_log};

use super::capability_learn::{LearnDedupeKey, LearnedMint, ProbeRejection};
use super::credential_park::changed_provider_entries;
use super::{DispatchMeta, DispatchTarget, LearnedProbeGuard, Router};
use crate::config::{Config, ProviderEntry};
use crate::learned_capability::{GenerationOutcome, LearningAdmission, NegativeState};
use crate::seat_pool::{account_id_is_bearers_own, seat_identity};
use crate::state_key::StateKey;

/// The OAuth provider id of a stored Codex login.
const CODEX_LOGIN: &str = "codex";

const REFUSAL_STATUS: u16 = 400;
const REFUSAL_TYPE: &str = "invalid_request_error";
const REFUSAL_CODE: &str = "model_not_found";

/// The sentence Codex refuses `model` with, in full.
fn refusal_sentence(model: &str) -> String {
    format!("The '{model}' model is not supported when using Codex with a ChatGPT account.")
}

/// Whether `err` is Codex's refusal of `model` for the account that asked.
/// Matched whole: the status, type and code alone also describe a model that
/// does not exist, and the sentence must stand in both places Codex puts it.
fn is_refusal_of(err: &Error, model: &str) -> bool {
    let Error::Upstream {
        status: REFUSAL_STATUS,
        upstream_type: Some(kind),
        upstream_code: Some(code),
        ..
    } = err
    else {
        return false;
    };
    if &**kind != REFUSAL_TYPE || &**code != REFUSAL_CODE {
        return false;
    }
    let Some(body) = err.parsed_body() else {
        return false;
    };
    let sentence = refusal_sentence(model);
    ["/error/message", "/detail"].iter().all(|pointer| {
        body.value().pointer(pointer).and_then(|text| text.as_str()) == Some(sentence.as_str())
    })
}

/// The stored Codex login `entry` sends, when the account id sent with it is
/// that login's own. `None` when the entry sends any other credential or
/// names another source for the account id, since the refusal then says
/// nothing about one known login.
pub(super) fn own_codex_login(entry: &ProviderEntry) -> Option<SecretRef> {
    if !entry.is_chatgpt_oauth_responses() {
        return None;
    }
    let Ok(CredentialRef::Secret(bearer @ SecretRef::OAuth { .. })) =
        CredentialRef::parse(&entry.credential)
    else {
        return None;
    };
    let is_codex = matches!(&bearer, SecretRef::OAuth { provider, .. } if provider == CODEX_LOGIN);
    let named = entry
        .account_id_ref
        .as_deref()
        .map(SecretRef::parse)
        .transpose()
        .ok()?;
    (is_codex && account_id_is_bearers_own(&bearer, named.as_ref())).then_some(bearer)
}

impl Router {
    /// Whether `err` is Codex refusing `target`'s model for the account that
    /// asked, which says nothing about another account on the endpoint.
    pub(super) fn is_model_refusal(&self, target: &DispatchTarget, err: &Error) -> bool {
        self.config
            .providers
            .get(&target.provider_name)
            .is_some_and(ProviderEntry::is_chatgpt_oauth_responses)
            && is_refusal_of(err, &target.upstream)
    }

    /// Whether `target` sends a stored Codex login with that login's own
    /// account id, the only target a model restriction is learned for.
    pub(super) fn can_learn_model_access(&self, target: &DispatchTarget) -> bool {
        self.config
            .providers
            .get(&target.provider_name)
            .is_some_and(|entry| own_codex_login(entry).is_some())
    }

    /// Run `f` while an attempt admitted under credential `generation` still
    /// speaks for `target`'s login: no reload replaced the login, and this
    /// Router is still the published one. The second check covers an entry
    /// repointed at another login, which advances no login's generation.
    fn under_current_login<R>(
        &self,
        target: &DispatchTarget,
        generation: u64,
        f: impl FnOnce() -> R,
    ) -> Option<R> {
        self.under_current_generation(target.account.as_deref()?, generation, || {
            self.is_published().then(f)
        })
        .flatten()
    }

    /// Learn that `target`'s account may not use its model, from a refusal
    /// [`Self::is_model_refusal`] recognized on an attempt admitted under
    /// credential `generation`. A held re-probe settles instead of learning
    /// again.
    pub(super) fn learn_model_refusal(
        &self,
        target: &DispatchTarget,
        generation: u64,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        if !self.config.capability.enabled || !self.can_learn_model_access(target) {
            return;
        }
        let (Some(provider_kind), Some(lane)) =
            (target.provider_kind, target.learned_key(MODEL_ACCESS))
        else {
            return;
        };
        if self.suppress_masked_learn(target, lane, MODEL_ACCESS, provider_kind, dedupe) {
            return;
        }
        let settled = self.under_current_login(target, generation, || {
            let rejection = ProbeRejection {
                learned_key: lane,
                feature_key: MODEL_ACCESS,
                provider_kind,
                upstream_status: REFUSAL_STATUS,
                request_features: &[],
            };
            if self.settle_probe_rejection(&rejection, dedupe, meta, probe_guard) {
                return;
            }
            // Its WARN is written with the account locked: once per learned
            // restriction, so not worth a second learning path.
            self.mint_learned_negative(
                LearnedMint {
                    learned_key: lane.to_string(),
                    feature_key: MODEL_ACCESS.to_string(),
                    state_key: &target.state_key,
                    provider_kind,
                    tier: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F2,
                    upstream_status: REFUSAL_STATUS,
                    upstream_code: Some(REFUSAL_CODE),
                    upstream_param: None,
                    request_features: Vec::new(),
                },
                dedupe,
                meta,
            );
        });
        if settled.is_none() {
            probe_guard.release_refused(MODEL_ACCESS, "same_capability");
        }
    }

    /// Clear the restriction on `target`'s account and model after an attempt
    /// admitted under credential `generation` was served, whether or not the
    /// attempt held the re-probe. `admission` is the learning permission taken
    /// when the work on the target began.
    pub(super) fn clear_model_access_on_success(
        &self,
        admission: LearningAdmission,
        target: &DispatchTarget,
        generation: u64,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        if !self.can_learn_model_access(target) {
            return;
        }
        let (Some(provider_kind), Some(lane)) =
            (target.provider_kind, target.learned_key(MODEL_ACCESS))
        else {
            return;
        };
        let served = self.under_current_login(target, generation, || {
            let resident = self.learned_capabilities.negative_state_in_generation(
                self.registry_generation(),
                lane,
                MODEL_ACCESS,
                provider_kind,
                Instant::now(),
            );
            // The removal reserves a version of the key, so a target with
            // nothing to clear never reaches it.
            if matches!(resident, Some((NegativeState::Absent, _))) {
                return Some(false);
            }
            match self.learned_capabilities.remove_keyed_admitted(
                admission,
                lane,
                MODEL_ACCESS,
                provider_kind,
            ) {
                Ok(GenerationOutcome::Applied { value, .. }) => Some(value),
                _ => None,
            }
        });
        let Some(is_removed) = served.flatten() else {
            probe_guard.release_refused(MODEL_ACCESS, "success");
            return;
        };
        probe_guard.release_served(MODEL_ACCESS);
        if is_removed {
            log_cleared(lane, "served");
        }
    }

    /// Forget every model restriction learned under one of the stored logins
    /// `seats`, whatever the learning switch says. Call it once the store
    /// serves the changed login, and again after the reload has started each
    /// login's next credential generation.
    pub fn forget_model_access_of_seats<'a>(&self, seats: impl IntoIterator<Item = &'a str>) {
        let seats: BTreeSet<&str> = seats.into_iter().collect();
        self.forget_model_access(|lane| {
            self.config
                .providers
                .get(lane.provider_entry())
                .and_then(own_codex_login)
                .and_then(|login| seat_identity(Some(&login)))
                .is_some_and(|seat| seats.contains(seat.as_str()))
        });
    }

    /// Forget every model restriction learned through a `[providers]` entry
    /// that differs between `previous` and `next`, whatever the learning
    /// switch says. Call it on the published Router: publication is what
    /// refuses an answer still in flight on the outgoing one.
    pub fn forget_model_access_of_changed_entries(&self, previous: &Config, next: &Config) {
        let changed: BTreeSet<&str> = changed_provider_entries(previous, next).collect();
        self.forget_model_access(|lane| changed.contains(lane.provider_entry()));
    }

    fn forget_model_access(&self, is_affected: impl Fn(&StateKey) -> bool) {
        let mut forgotten = Vec::new();
        let accounts = self.credential_accounts.lock();
        for recorded in self.learned_capabilities.recorded_snapshot() {
            let entry = &recorded.entry;
            if entry.feature_key != MODEL_ACCESS
                || !StateKey::parse(&entry.state_key).is_some_and(|lane| is_affected(&lane))
            {
                continue;
            }
            let outcome = self.learned_capabilities.remove_recorded_in_generation(
                self.registry_generation(),
                &entry.state_key,
                &entry.feature_key,
                &recorded.provider_kind,
            );
            if matches!(outcome, GenerationOutcome::Applied { value: true, .. }) {
                forgotten.push(recorded.entry.state_key);
            }
        }
        // Every admission takes the account lock, and a log write can block.
        drop(accounts);
        for lane in forgotten {
            log_cleared(&lane, "login_changed");
        }
    }
}

fn log_cleared(lane: &str, reason: &'static str) {
    tracing::info!(
        event = "model_access_clear",
        state_key = %sanitize_for_log(lane),
        capability_key = MODEL_ACCESS,
        reason,
        "model restriction cleared for one account and model",
    );
}
