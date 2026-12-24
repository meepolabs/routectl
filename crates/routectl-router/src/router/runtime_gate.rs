//! Breaker/RPM gate + probe-slot admission RAII guards.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use routectl_core::{
    ChatRequest, EligibilityReason, Error,
    failure_class::{FailureClass, LastOutcome},
};

use crate::config::RetryPolicy;
use crate::learned_capability::{AppliedMutation, ProbeRefusal, RefusedNegative};
use crate::runtime_state::{
    AdmissionKind, CircuitPhase, GateAdmission, GateDecision, ProviderState,
};

use super::Router;
use super::breaker_transition;
use super::outcome_rule::BreakerOutcome;

#[cfg(test)]
type AdmissionHook = Box<dyn FnOnce()>;

#[cfg(test)]
thread_local! {
    static AFTER_ADMISSION: std::cell::RefCell<Option<AdmissionHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `hook` once, on the next admission made by this thread, after the
/// `ProviderState` critical section has released and before the ownership guard
/// is built. Lets a test interpose a breaker transition into the window a
/// re-derived ownership check would be exposed to. Thread-local, so it needs a
/// current-thread runtime and cannot leak into concurrently running tests.
#[cfg(test)]
pub(super) fn set_after_admission_hook(hook: impl FnOnce() + 'static) {
    AFTER_ADMISSION.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
fn run_after_admission_hook() {
    let hook = AFTER_ADMISSION.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// The gate kind and error a credential-unusable refusal answers with.
const fn unusable_refusal() -> (&'static str, Error) {
    (
        super::credential_park::CREDENTIAL_UNUSABLE_GATE_KIND,
        super::credential_park::unusable_seat_error(),
    )
}

impl Router {
    /// Trip the circuit breaker for the state slot keyed by `state_key`
    /// (a model nickname or a per-seat `nickname#label`), returning `false`
    /// when no such slot exists. Test seam for the hot-reload carry-over
    /// assertions; gated to test builds so it cannot widen the production
    /// surface.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn force_open_breaker(&self, state_key: &str, cooldown: std::time::Duration) -> bool {
        match self.state.get(state_key) {
            Some(slot) => {
                slot.lock().force_open(std::time::Instant::now(), cooldown);
                true
            }
            None => false,
        }
    }

    /// The current breaker epoch for `state_key`, 0 when no slot exists. Test
    /// seam for a settlement modelling the owner of the breaker's state.
    #[cfg(test)]
    pub(super) fn breaker_epoch_for_tests(&self, state_key: &str) -> u64 {
        self.state
            .get(state_key)
            .map_or(0, |slot| slot.lock().epoch())
    }

    /// Whether the breaker for `state_key` currently reads open (parked).
    /// `None` when no state slot exists for the key. Companion test seam to
    /// `force_open_breaker` for the carry-over tests.
    #[cfg(test)]
    pub fn breaker_open_for(&self, state_key: &str) -> Option<bool> {
        self.state.get(state_key).map(|slot| {
            matches!(
                slot.lock().try_dispatch(std::time::Instant::now()),
                GateDecision::CircuitOpen { .. }
            )
        })
    }

    /// Run RPM bucket + circuit breaker and discard the ownership token.
    /// Returns `Some((kind, err))` if the gate refuses this dispatch. The
    /// `kind` tag is a stable string (`"rate_limit"` or `"circuit_breaker"`).
    ///
    /// MUTATING: it charges an RPM token and can claim the half-open probe
    /// slot, and it DISARMS the returned guard, so the claim outlives this call
    /// with nothing left to release it. Test seam only -- every production
    /// caller uses `admit_dispatch` and carries the guard.
    #[cfg(test)]
    pub(super) fn gate_check(&self, state_key: &str) -> Option<(&'static str, Error)> {
        let (refusal, mut guard) = self.admit_dispatch(state_key);
        guard.disarm();
        refusal
    }

    /// [`Self::admit_client`] with the account resolved from `state_key`.
    /// Test seam: dispatch carries the account on its target.
    #[cfg(test)]
    pub(super) fn admit_dispatch(
        &self,
        state_key: &str,
    ) -> (Option<(&'static str, Error)>, ProbeSlotGuard) {
        let account = self.account_for_state_key_in_tests(state_key);
        self.admit_client(state_key, account.as_deref())
    }

    /// [`Self::admit_probe`] with the account resolved from `state_key`.
    /// Test seam.
    #[cfg(test)]
    pub(super) fn admit_probe_dispatch(
        &self,
        state_key: &str,
    ) -> (Option<(&'static str, Error)>, ProbeSlotGuard) {
        let account = self.account_for_state_key_in_tests(state_key);
        self.admit_probe(state_key, account.as_deref())
    }

    /// Run the account gate, then the RPM bucket + circuit breaker for
    /// `state_key`, and return both the refusal (if any) and a guard that OWNS
    /// whatever half-open claim this admission took.
    ///
    /// The guard is armed only when THIS admission set the half-open bit, as
    /// reported by the single `ProviderState` critical section that set it.
    /// That is the whole reason this API exists: the bit is SHARED, so a caller
    /// that admits and then reads it back can observe a claim a different
    /// caller took in between and release what it never owned -- freeing that
    /// caller's claim and admitting a second concurrent probe past the
    /// single-probe invariant. Ownership is carried, never re-derived.
    ///
    /// A refusal, and an admission through a CLOSED breaker, both yield an
    /// inert guard whose drop is a no-op.
    pub(super) fn admit_client(
        &self,
        state_key: &str,
        account: Option<&str>,
    ) -> (Option<(&'static str, Error)>, ProbeSlotGuard) {
        self.admit(state_key, account, AdmissionKind::ClientDispatch)
    }

    /// Admit a BACKGROUND PROBE, which defers a half-open-ready lane instead of
    /// taking its recovery attempt, and is refused outright on a parked
    /// account.
    ///
    /// The deferral happens inside `ProviderState`'s critical section, before
    /// the half-open claim and before the RPM debit, so a declined probe leaves
    /// the recovery attempt available to the next real request and spends none
    /// of the operator's rate budget. Deciding it here rather than in the
    /// caller is what makes that true: a caller that admitted and then declined
    /// would already have spent the token, which no later path refunds.
    ///
    /// The returned guard is always inert -- a probe never claims -- but it is
    /// returned rather than elided so the worker's release path stays a single
    /// `Drop` on every exit.
    pub(super) fn admit_probe(
        &self,
        state_key: &str,
        account: Option<&str>,
    ) -> (Option<(&'static str, Error)>, ProbeSlotGuard) {
        self.admit(state_key, account, AdmissionKind::BackgroundProbe)
    }

    fn admit(
        &self,
        state_key: &str,
        account: Option<&str>,
        kind: AdmissionKind,
    ) -> (Option<(&'static str, Error)>, ProbeSlotGuard) {
        let now = Instant::now();
        let Some(state) = self.state.get(state_key).cloned() else {
            let (refusal, credential_generation) = self.admit_slotless_account(account, now);
            return (refusal, ProbeSlotGuard::new(None, 0, credential_generation));
        };
        let (admission, credential_generation) = self.admit_locked(&state, account, now, kind);
        #[cfg(test)]
        run_after_admission_hook();
        let claimed = admission.claimed_half_open.then_some(state);
        let guard = ProbeSlotGuard::new(claimed, admission.epoch, credential_generation);
        let refusal = match admission.decision {
            GateDecision::Allow => None,
            GateDecision::RateLimited { retry_in } => Some((
                "rate_limit",
                Error::LocallyUnavailable {
                    reason: EligibilityReason::RateLimited,
                    retry_after: retry_in,
                },
            )),
            GateDecision::CircuitOpen { retry_in } => Some((
                "circuit_breaker",
                Error::LocallyUnavailable {
                    reason: EligibilityReason::BreakerOpen,
                    retry_after: retry_in,
                },
            )),
            GateDecision::CredentialParked { until, .. } => Some((
                super::credential_park::CREDENTIAL_PARKED_GATE_KIND,
                super::credential_park::parked_seat_error(until, now),
            )),
            GateDecision::CredentialUnusable { .. } => Some(unusable_refusal()),
        };
        (refusal, guard)
    }

    /// The account gate for a target with no model slot: an unusable mark and
    /// a park belong to the account, not the slot, so either refuses here
    /// exactly as it does on the slotted path. Only a usable, unparked or
    /// absent account keeps the slotless allow. Like [`Self::admit_locked`]
    /// it registers the account and reads the generation in the same critical
    /// section as the decision, so the attempt's later settlement is fenced
    /// by any reset after it.
    fn admit_slotless_account(
        &self,
        account: Option<&str>,
        now: Instant,
    ) -> (Option<(&'static str, Error)>, u64) {
        let Some(account) = account else {
            return (None, 0);
        };
        let record = *self
            .credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default();
        if record.unusable().is_some() {
            return (Some(unusable_refusal()), record.generation());
        }
        let refusal = record
            .park()
            .filter(|park| park.is_live_at(now))
            .map(|park| {
                (
                    super::credential_park::CREDENTIAL_PARKED_GATE_KIND,
                    super::credential_park::parked_seat_error(park.until, now),
                )
            });
        (refusal, record.generation())
    }

    /// The account gate, then the model gate, in the lock order the
    /// credential-park module documents: the account map, then the slot.
    ///
    /// An unusable mark, then a live account park, refuses before the slot
    /// is locked, so no RPM token is charged and no half-open slot claimed.
    /// The mark is re-read here, under the account lock, even though a
    /// snapshot read it moments before: a mark landing between the two is
    /// still honored. The generation is read in the
    /// same critical section as the admission: a reload landing between two
    /// acquisitions would hand this attempt the post-reload generation and let
    /// its rejection re-park. The account's record is created here, so a
    /// reload's reset always has a generation to advance under an attempt in
    /// flight.
    fn admit_locked(
        &self,
        state: &Mutex<ProviderState>,
        account: Option<&str>,
        now: Instant,
        kind: AdmissionKind,
    ) -> (GateAdmission, u64) {
        let Some(account) = account else {
            return (state.lock().admit_under_park(now, kind, None), 0);
        };
        let mut accounts = self.credential_accounts.lock();
        let record = *accounts.entry(account.to_string()).or_default();
        if let Some(mark) = record.unusable() {
            return (
                GateAdmission::refused(GateDecision::CredentialUnusable { cause: mark.cause }),
                record.generation(),
            );
        }
        if let Some(park) = record.park()
            && park.is_live_at(now)
        {
            return (GateAdmission::refused(park.refusal()), record.generation());
        }
        let admission = state.lock().admit_under_park(now, kind, record.park());
        (admission, record.generation())
    }

    /// Debit one breaker failure for `state_key` from an attempt admitted
    /// under breaker `epoch`, returning whether this debit moved a closed or
    /// half-open circuit to open, and logging that transition. A further
    /// debit on a circuit that is already open returns `false`. A no-op once
    /// `epoch` is stale.
    pub(super) fn record_failure_opened(
        &self,
        state_key: &str,
        outcome: LastOutcome,
        epoch: u64,
    ) -> bool {
        let Some(state) = self.state.get(state_key) else {
            return false;
        };
        let debit = state
            .lock()
            .record_failure_debit(Instant::now(), outcome, epoch);
        if debit.opened {
            breaker_transition::log_opened(state_key);
        }
        debit.opened
    }

    /// Park the provider's breaker open for `cooldown`, bypassing the
    /// consecutive-failure threshold. Used when an upstream sent an
    /// explicit rate-limit reset hint larger than the in-loop sleep cap:
    /// a single such signal opens the circuit at once so the chain skips
    /// this seat until it actually resets, rather than re-probing on the
    /// flat schedule. The caller MUST have already clamped `cooldown` to
    /// `RetryPolicy::max_honored_retry_after` (see `rate_limit_reset_hint`).
    /// An applied park clears the half-open slot, so this is a leak-safe
    /// substitute for the debit it replaces. A no-op, logging nothing, once
    /// the attempt's breaker `epoch` is stale.
    pub(super) fn park_provider(&self, state_key: &str, cooldown: Duration, epoch: u64) {
        let Some(state) = self.state.get(state_key) else {
            return;
        };
        let parked = state
            .lock()
            .force_open_in_epoch(Instant::now(), cooldown, epoch);
        if parked {
            breaker_transition::log_parked(state_key, cooldown);
        }
    }

    /// Apply a failed attempt's [`BreakerOutcome`] to the seat's breaker,
    /// returning the `breaker_effect` label (`none` / `opened` / `parked`)
    /// the retry decision log reports. `epoch` is the attempt's admission
    /// epoch. Probe-slot settlement stays with the caller.
    pub(super) fn apply_breaker_outcome(
        &self,
        state_key: &str,
        outcome: BreakerOutcome,
        class: &FailureClass,
        epoch: u64,
    ) -> &'static str {
        match outcome {
            BreakerOutcome::None => "none",
            BreakerOutcome::Debit => {
                let opened = self.record_failure_opened(
                    state_key,
                    LastOutcome::from_failure_class(class),
                    epoch,
                );
                if opened { "opened" } else { "none" }
            }
            BreakerOutcome::Park(cooldown) => {
                self.park_provider(state_key, cooldown, epoch);
                "parked"
            }
        }
    }

    /// Whether the breaker for `state_key` refuses a dispatch right now,
    /// whoever opened it, read without claiming the half-open slot: a circuit
    /// whose window has lapsed with no probe in flight would admit the next
    /// dispatch, so it does not read open. A caller holding the half-open
    /// claim settles it first, or its own claim reads as open. `false` when
    /// no state slot exists for the key.
    pub(super) fn breaker_reads_open(&self, state_key: &str) -> bool {
        self.state.get(state_key).is_some_and(|state| {
            state
                .lock()
                .capacity_snapshot_under(Instant::now(), None, None)
                .circuit
                == CircuitPhase::Open
        })
    }
}

/// RAII backstop that releases a half-open circuit-breaker probe slot if the
/// dispatch future is dropped before any outcome settles it.
///
/// `admit_dispatch` claims the single half-open probe slot
/// (`half_open_in_flight = true`) BEFORE the dispatch awaits the upstream, and
/// hands the claim back as this guard.
/// Every synchronous outcome arm already settles the slot (a breaker success,
/// debit, `park_provider`, or [`ProbeSlotGuard::release`]). The gap
/// this guards is async CANCELLATION: if the future is dropped while awaiting a
/// hung upstream (client disconnect or client-side timeout), none of those
/// arms run and the slot stays claimed forever -- every later probe then sees
/// `CircuitOpen` and the breaker latches open until process restart.
///
/// Held across the upstream `.await`(s); on drop it frees the slot unless an
/// outcome already settled it (`disarm`, mirroring `BreakerAccounting`'s
/// `settled` flag). Freeing -- rather than recording a failure -- is
/// deliberate: a cancelled probe is no evidence of upstream health, so we free
/// the slot while leaving `circuit_opened_at` + the cooldown intact; the next
/// post-cooldown request becomes the probe and the breaker recovers.
///
/// A failed attempt settles through `settle()`, which takes the
/// [`BreakerOutcome`] just applied and picks `disarm()` or `release()` from
/// it; other sites call those two directly. A breaker success, debit or
/// `park_provider` already clears `half_open_in_flight` internally, so
/// disarm after them only suppresses a redundant drop-time
/// release. Sites that settle WITHOUT a breaker outcome call `release()`,
/// which frees the slot only when this guard's admission claimed it, and
/// every release carries the admission's breaker epoch, so a release after
/// the slot moved on to a newer claim frees nothing. A NEW settle site calls
/// `settle()`, `disarm()` or `release()`.
pub(super) struct ProbeSlotGuard {
    /// `Some` while armed; `None` once an outcome settled the slot or the
    /// dispatch never claimed it.
    state: Option<Arc<Mutex<ProviderState>>>,
    /// The breaker epoch the admission captured. Outlives `disarm`: every
    /// breaker settlement of the attempt carries it.
    breaker_epoch: u64,
    /// The seat's credential generation at admission. Outlives `disarm`:
    /// the terminal park sites run after the breaker settle disarmed.
    credential_generation: u64,
}

impl ProbeSlotGuard {
    /// Arm a guard for a dispatch that claimed the half-open probe slot. Pass
    /// `None` for a dispatch that did not (closed breaker): the guard is then
    /// inert and its drop is a no-op.
    const fn new(
        state: Option<Arc<Mutex<ProviderState>>>,
        breaker_epoch: u64,
        credential_generation: u64,
    ) -> Self {
        Self {
            state,
            breaker_epoch,
            credential_generation,
        }
    }

    /// The breaker epoch this attempt was admitted under; every breaker
    /// settlement of the attempt applies only while it is still current.
    pub(super) const fn breaker_epoch(&self) -> u64 {
        self.breaker_epoch
    }

    /// The credential generation this attempt was admitted under; a
    /// credential rejection parks the seat only while it is still current.
    pub(super) const fn credential_generation(&self) -> u64 {
        self.credential_generation
    }

    /// Whether this guard still holds the half-open claim its admission took.
    /// Read before any settle site disarms it.
    pub(super) const fn owns_slot(&self) -> bool {
        self.state.is_some()
    }

    /// An outcome has settled the slot; drop must not touch it.
    pub(super) fn disarm(&mut self) {
        self.state = None;
    }

    /// Settle the slot by the breaker outcome just applied: an outcome that
    /// recorded nothing frees the slot ([`Self::release`]); a debit or park
    /// already cleared it ([`Self::disarm`]).
    pub(super) fn settle(&mut self, outcome: BreakerOutcome) {
        match outcome {
            BreakerOutcome::None => self.release(),
            BreakerOutcome::Debit | BreakerOutcome::Park(_) => self.disarm(),
        }
    }

    /// Settle without recording a breaker outcome (a path the router chose not
    /// to count against the breaker). Frees the half-open slot only if this
    /// guard's admission claimed it, then disarms; an inert guard leaves the
    /// shared flag untouched.
    pub(super) fn release(&mut self) {
        if let Some(state) = self.state.take() {
            state.lock().release_probe_slot_in_epoch(self.breaker_epoch);
        }
    }
}

impl Drop for ProbeSlotGuard {
    fn drop(&mut self) {
        if let Some(state) = &self.state {
            state.lock().release_probe_slot_in_epoch(self.breaker_epoch);
        }
    }
}

/// A lapsed learned negative whose single re-probe slot a request claimed
/// while filtering its chain. `feature` is the NORMALIZED capability key, so
/// settling it targets the exact registry entry `acting_negative_for`
/// claimed. Carried out of the filter so the dispatch path can settle the
/// probe.
pub(super) struct ProbeAdmission {
    /// Runtime `state_key` of the target that settles this admission; groups
    /// the admission with its target, never addresses the registry.
    pub(super) state_key: String,
    /// The learned-registry key the admission claimed its slot under
    /// (`DispatchTarget::learned_key`). Every settlement addresses it.
    pub(super) learned_key: String,
    pub(super) feature: String,
    pub(super) provider_kind: &'static str,
    /// The generation the guarded feature-filter read GRANTED this admission
    /// under.
    ///
    /// Carried on the admission rather than sampled when the guard is built: the
    /// chain resolve sits between the two, and a boundary completing there would
    /// have the settlement validated against a generation that never admitted
    /// it. The learning lifetime rides with it: a settlement after a
    /// publication that disabled learning only releases the slot.
    pub(super) admission: crate::learned_capability::LearningAdmission,
    /// The claim the read granted. Every settlement presents it, so a slot
    /// claimed again after an expiry or a replacement is not released here.
    pub(super) claim: crate::learned_capability::ProbeClaimId,
}

/// What a same-capability rejection did to the held admission.
///
/// Distinct outcomes, not a boolean. The retired `bool` conflated APPLIED with
/// STALE, so a settlement refused for staleness still made its caller bump the
/// probe-failure metric, record the cross-lane F1Seen marker, and insert the
/// request-local dedupe key -- observable consequences of a settlement that
/// recorded nothing. The admission is released in both cases (the slot is
/// request-local; leaking it would latch the pair forever), which is exactly why
/// the caller cannot infer "something happened" from release alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SameCapabilitySettlement {
    /// Recorded against the live generation: backoff refreshed, event emitted.
    /// Only this outcome earns the caller's failure metric.
    Applied,
    /// Refused as stale: the admission was released, nothing was recorded, and
    /// no event or metric may follow.
    Stale,
    /// The request no longer held the re-probe: an override change dropped its
    /// hold, or the entry was replaced since. The entry is unchanged and no
    /// event or failure metric may follow, but the rejection is consumed: the
    /// caller's marker and dedupe still apply, so this request does not teach
    /// it as a new observation, on a retry either.
    HoldLost,
    /// This guard held no admission for the `(learned_key, feature, provider_kind)`
    /// triple, so the rejection is not a probe settlement at all and falls
    /// through to the ordinary observe path.
    NoMatch,
}

/// Settles the learned-capability re-probes a target's dispatch was admitted
/// to run -- the [`ProbeSlotGuard`] pattern applied to the learned registry's
/// `in_flight` slots rather than the breaker's.
///
/// A single target can be admitted to re-probe several distinct learned
/// negatives at once (one admission per `(state_key, feature)`), so the guard
/// holds EVERY admission that target owns and settles each on the dispatch
/// outcome. Held across the whole chain-iteration (including same-provider
/// retries, which stay within the iteration). A 2xx settles all of them:
/// [`settle_success`](Self::settle_success) clears every held entry (proof the
/// capability is not rejected). [`settle_refused`](Self::settle_refused)
/// refreshes the one matching entry with capped backoff and drops it from the
/// held set. Any other way of leaving the target -- fallback, terminal error,
/// gate block, cancellation -- drops the guard, which records `OtherError` for
/// each still-held admission: the `in_flight` slot is released and the entry
/// stays expired so the next request re-probes (a transient must never clear a
/// valid negative).
pub(super) struct LearnedProbeGuard {
    /// `Some` while any held admission is unsettled; `None` once every
    /// admission settled or the target was never a re-probe admission.
    registry: Option<Arc<crate::learned_capability::LearnedCapabilityRegistry>>,
    /// The still-unsettled admissions this target owns, each self-describing
    /// its `(state_key, feature, provider_kind)`.
    probes: Vec<ProbeAdmission>,
    /// Dispatch surface for the settlement observability event
    /// (`complete` | `stream`); every reached-target settlement emits under it.
    surface: &'static str,
}

impl LearnedProbeGuard {
    /// Arm a guard for a target admitted to re-probe one or more negatives.
    pub(super) const fn armed(
        registry: Arc<crate::learned_capability::LearnedCapabilityRegistry>,
        probes: Vec<ProbeAdmission>,
        surface: &'static str,
    ) -> Self {
        Self {
            registry: Some(registry),
            probes,
            surface,
        }
    }

    /// An inert guard for a target that was not a re-probe admission; its
    /// drop is a no-op.
    pub(super) const fn inert() -> Self {
        Self {
            registry: None,
            probes: Vec::new(),
            surface: "",
        }
    }

    /// [`settle_success_except`](Self::settle_success_except) with nothing
    /// withheld.
    #[cfg(test)]
    pub(super) fn settle_success(&mut self) -> Vec<super::CapabilityClearedEvent> {
        self.settle_success_except(|_| false)
    }

    /// The dispatch succeeded (2xx): clear every held entry except those
    /// whose capability `withheld` names, then disarm once nothing is held.
    /// Returns one [`CapabilityClearedEvent`](super::CapabilityClearedEvent)
    /// per cleared entry so the caller can ride the clears out on the dispatch
    /// meta; this is the ONLY settlement arm that clears a resident negative
    /// (a same-capability rejection refreshes with backoff, a drop records a
    /// transient error -- neither clears), so it is the ONLY arm that emits a
    /// cleared event.
    ///
    /// A withheld capability never reached the upstream, so the 2xx is no
    /// evidence it is accepted and must not clear its negative. Its admission
    /// stays held and the guard stays armed, so the drop releases its
    /// `in_flight` slot as a transient and a later request re-probes.
    pub(super) fn settle_success_except(
        &mut self,
        withheld: impl Fn(&str) -> bool,
    ) -> Vec<super::CapabilityClearedEvent> {
        let mut cleared = Vec::new();
        let (kept, settled): (Vec<_>, Vec<_>) = std::mem::take(&mut self.probes)
            .into_iter()
            .partition(|probe| withheld(&probe.feature));
        self.probes = kept;
        let registry = if self.probes.is_empty() {
            self.registry.take()
        } else {
            self.registry.clone()
        };
        if let Some(registry) = registry {
            let now = Instant::now();
            for probe in settled {
                let settled = registry.record_probe_outcome_admitted(
                    probe.admission,
                    probe.claim,
                    &probe.learned_key,
                    &probe.feature,
                    probe.provider_kind,
                    crate::learned_capability::ProbeOutcome::Success,
                    now,
                );
                let Ok(settled) = settled else {
                    emit_closed_probe_settlement(&probe, self.surface, "success");
                    continue;
                };
                // The generation comes FROM the settlement, under its guard: a
                // separately-sampled value could straddle a boundary and stamp
                // the cleared row with a generation that does not match the
                // removal it describes.
                let crate::learned_capability::GenerationOutcome::Applied {
                    generation: persistence_generation,
                    incarnation,
                    ..
                } = settled
                else {
                    // A reload landed between admission and settlement: mutate
                    // nothing, emit nothing, ride no cleared event out.
                    emit_stale_probe_settlement(&probe, self.surface, "success");
                    continue;
                };
                emit_probe_settlement(&probe, self.surface, "success", true, "success");
                cleared.push(super::CapabilityClearedEvent {
                    persistence_generation,
                    incarnation,
                    state_key: probe.learned_key,
                    capability_key: probe.feature,
                    provider_kind: probe.provider_kind.to_string(),
                });
            }
        }
        cleared
    }

    /// Remove and return every still-held beta-flag admission
    /// (`capability_key_is_beta`) whose key is not in `reported`, leaving every
    /// other admission in the held set.
    ///
    /// A beta admission the provider's repair report did not name was SENT and
    /// ACCEPTED: that is a positive transition, not the clear `settle_success`
    /// records, so the caller takes these out before `settle_success` and
    /// records each as a positive against the generation its admission was
    /// granted under. A guard with no registry (inert, or already settled)
    /// holds nothing and returns empty.
    pub(super) fn take_unreported_beta_admissions(
        &mut self,
        reported: &[String],
    ) -> Vec<ProbeAdmission> {
        if self.registry.is_none() {
            return Vec::new();
        }
        let (taken, kept) = std::mem::take(&mut self.probes)
            .into_iter()
            .partition(|probe| {
                crate::beta_capability::capability_key_is_beta(&probe.feature)
                    && !reported.contains(&probe.feature)
            });
        self.probes = kept;
        taken
    }

    /// Let go of every held envelope-field re-probe as a transient: each slot
    /// is freed and its entry left as it was, so a later request re-probes.
    pub(super) fn release_fields(&mut self) {
        let Some(registry) = self.registry.clone() else {
            return;
        };
        let (fields, kept) = std::mem::take(&mut self.probes)
            .into_iter()
            .partition(|probe| {
                crate::field_capability::capability_key_is_field_verdict(&probe.feature)
            });
        self.probes = kept;
        drop(Self::armed(registry, fields, self.surface));
    }

    /// Let go of the held admission for `feature` after a served attempt whose
    /// caller already cleared the entry itself, or found none. Changes nothing
    /// in the registry: the claim went with the entry.
    pub(super) fn release_served(&mut self, feature: &str) {
        if let Some(probe) = self.take_held(feature) {
            emit_probe_settlement(&probe, self.surface, "success", true, "success");
        }
    }

    /// Let go of the held admission for `feature` when the caller refused to
    /// settle it as `attempted`. Frees the slot of an entry that is still
    /// there, so a later request re-probes, and records nothing else.
    pub(super) fn release_refused(&mut self, feature: &str, attempted: &str) {
        let Some(probe) = self.take_held(feature) else {
            return;
        };
        if let Some(registry) = &self.registry {
            let _ = registry.record_probe_outcome_admitted(
                probe.admission,
                probe.claim,
                &probe.learned_key,
                &probe.feature,
                probe.provider_kind,
                crate::learned_capability::ProbeOutcome::OtherError,
                Instant::now(),
            );
        }
        emit_refused_probe_settlement(&probe, self.surface, attempted);
    }

    fn take_held(&mut self, feature: &str) -> Option<ProbeAdmission> {
        let held = self.probes.iter().position(|p| p.feature == feature)?;
        Some(self.probes.remove(held))
    }

    /// [`settle_refused`](Self::settle_refused) without the negative it
    /// updated.
    #[cfg(test)]
    pub(super) fn settle_same_capability(
        &mut self,
        learned_key: &str,
        feature: &str,
        provider_kind: &str,
    ) -> SameCapabilitySettlement {
        self.settle_refused(learned_key, feature, provider_kind).0
    }

    /// The dispatch hit the same capability rejection for one held probe:
    /// refresh that entry with capped backoff and drop it from the held set.
    ///
    /// The second value is the negative that was backed off, stamped by the
    /// guarded mutation. It is `None` beside
    /// [`SameCapabilitySettlement::Applied`] too, when the entry is gone or a
    /// purge holds its lease: nothing was updated, so nothing may be persisted.
    /// A probe that lost its hold is [`SameCapabilitySettlement::HoldLost`].
    pub(super) fn settle_refused(
        &mut self,
        learned_key: &str,
        feature: &str,
        provider_kind: &str,
    ) -> (
        SameCapabilitySettlement,
        Option<AppliedMutation<RefusedNegative>>,
    ) {
        if self.registry.is_none() {
            return (SameCapabilitySettlement::NoMatch, None);
        }
        let Some(pos) = self.probes.iter().position(|probe| {
            probe.learned_key == learned_key
                && probe.feature == feature
                && probe.provider_kind == provider_kind
        }) else {
            return (SameCapabilitySettlement::NoMatch, None);
        };
        // The admission is RELEASED either way -- for a stale settlement too,
        // because the slot is request-local coordination and leaking it would
        // latch the pair forever. What differs is whether anything was recorded.
        let probe = self.probes.remove(pos);
        let mut outcome = SameCapabilitySettlement::NoMatch;
        let mut refused = None;
        if let Some(registry) = &self.registry {
            match registry.refuse_probe_admitted(
                probe.admission,
                probe.claim,
                &probe.learned_key,
                &probe.feature,
                probe.provider_kind,
                Instant::now(),
            ) {
                Err(_) => {
                    emit_closed_probe_settlement(&probe, self.surface, "same_capability");
                    outcome = SameCapabilitySettlement::Stale;
                }
                Ok(settled) if settled.is_stale() => {
                    emit_stale_probe_settlement(&probe, self.surface, "same_capability");
                    outcome = SameCapabilitySettlement::Stale;
                }
                Ok(settled) => {
                    let applied = settled.applied();
                    if applied.is_some_and(|applied| applied.value == ProbeRefusal::HoldLost) {
                        emit_lost_probe_settlement(&probe, self.surface, "same_capability");
                        outcome = SameCapabilitySettlement::HoldLost;
                    } else {
                        emit_probe_settlement(
                            &probe,
                            self.surface,
                            "same_capability",
                            true,
                            "same_capability",
                        );
                        outcome = SameCapabilitySettlement::Applied;
                    }
                    refused = applied.and_then(|applied| match applied.value {
                        ProbeRefusal::BackedOff(value) => Some(AppliedMutation {
                            value,
                            incarnation: applied.incarnation,
                            generation: applied.generation,
                        }),
                        ProbeRefusal::HoldLost | ProbeRefusal::NoNegative => None,
                    });
                }
            }
        }
        // Once the last held admission settles, disarm so drop is a no-op.
        if self.probes.is_empty() {
            self.registry = None;
        }
        (outcome, refused)
    }
}

impl Drop for LearnedProbeGuard {
    fn drop(&mut self) {
        if let Some(registry) = &self.registry {
            let now = Instant::now();
            for probe in &self.probes {
                if matches!(
                    registry.record_probe_outcome_admitted(
                        probe.admission,
                        probe.claim,
                        &probe.learned_key,
                        &probe.feature,
                        probe.provider_kind,
                        crate::learned_capability::ProbeOutcome::OtherError,
                        now,
                    ),
                    Ok(crate::learned_capability::GenerationOutcome::Stale)
                ) {
                    emit_stale_probe_settlement(probe, self.surface, "other_error");
                    continue;
                }
                emit_probe_settlement(probe, self.surface, "other_error", true, "terminal");
            }
        }
    }
}

/// Request-scoped owner of the re-probe admissions a chain filter staged,
/// grouped by the target that must settle them. Declared before the chain
/// loop in `run_walk`; holds every admission the filter recorded until the
/// loop either reaches a target (transfer) or the request leaves dispatch
/// (settle-on-drop).
///
/// Transfer semantics: [`take`](Self::take) MOVES a target's admissions out
/// of the set into that target's [`LearnedProbeGuard`] when the loop reaches
/// it -- from that point the guard owns them and settles each on the dispatch
/// outcome (Success / SameCapabilityRejection / drop=OtherError). Whatever is
/// still held when the set drops -- an earlier target already returned success,
/// a terminal non-fallbackable error, a `break 'chain` under disable_fallbacks,
/// `?` propagation, or a client disconnect mid-dispatch -- was NEVER reached,
/// so its `in_flight` slot would otherwise latch forever; the drop settles
/// each held admission as `OtherError`, which releases only `in_flight` (it
/// neither confirms nor extends the negative) so the next request re-probes.
///
/// The move is what makes settlement exact-once STRUCTURAL: an admission is
/// owned by the set OR a target guard, never both, so no admission is ever
/// settled twice.
pub(super) struct ProbeAdmissionSet {
    /// Still-held admissions, grouped by the `state_key` of the target that
    /// would settle them once reached.
    pending: HashMap<String, Vec<ProbeAdmission>>,
    registry: Arc<crate::learned_capability::LearnedCapabilityRegistry>,
    /// Dispatch surface for the settlement observability event
    /// (`complete` | `stream`).
    pub(super) surface: &'static str,
}

impl ProbeAdmissionSet {
    /// Group the filter's flat admission list by settling `state_key`.
    pub(super) fn new(
        registry: Arc<crate::learned_capability::LearnedCapabilityRegistry>,
        admissions: Vec<ProbeAdmission>,
        surface: &'static str,
    ) -> Self {
        let mut pending: HashMap<String, Vec<ProbeAdmission>> = HashMap::new();
        for admission in admissions {
            pending
                .entry(admission.state_key.clone())
                .or_default()
                .push(admission);
        }
        Self {
            pending,
            registry,
            surface,
        }
    }

    /// Move this target's admissions out of the set into its
    /// [`LearnedProbeGuard`]. Once taken the set no longer owns them, so the
    /// set's drop cannot settle them a second time.
    pub(super) fn take(&mut self, state_key: &str) -> Option<Vec<ProbeAdmission>> {
        self.pending.remove(state_key)
    }
}

impl Drop for ProbeAdmissionSet {
    fn drop(&mut self) {
        let now = Instant::now();
        for admissions in self.pending.values() {
            for admission in admissions {
                if matches!(
                    self.registry.record_probe_outcome_admitted(
                        admission.admission,
                        admission.claim,
                        &admission.learned_key,
                        &admission.feature,
                        admission.provider_kind,
                        crate::learned_capability::ProbeOutcome::OtherError,
                        now,
                    ),
                    Ok(crate::learned_capability::GenerationOutcome::Stale)
                ) {
                    emit_stale_probe_settlement(admission, self.surface, "other_error");
                    continue;
                }
                emit_probe_settlement(admission, self.surface, "other_error", false, "unreached");
            }
        }
    }
}

/// Record that a settlement was refused because its admission generation is
/// stale. DEBUG: routine per-request bookkeeping like its sibling, and it
/// deliberately does NOT emit the ordinary settlement event -- a stale
/// settlement mutated nothing, so claiming a disposition would misreport it.
fn emit_stale_probe_settlement(probe: &ProbeAdmission, surface: &str, attempted: &str) {
    tracing::debug!(
        event = "probe_settlement_stale",
        surface,
        state_key = %routectl_core::sanitize_for_log(&probe.state_key),
        capability_key = %probe.feature,
        attempted_outcome = attempted,
        "probe settlement refused: its admission predates the live capability generation"
    );
}

/// Record that a settlement was refused because what the attempt was admitted
/// under no longer stands, though the capability generation may.
fn emit_refused_probe_settlement(probe: &ProbeAdmission, surface: &str, attempted: &str) {
    tracing::debug!(
        event = "probe_settlement_stale",
        surface,
        state_key = %routectl_core::sanitize_for_log(&probe.state_key),
        capability_key = %probe.feature,
        attempted_outcome = attempted,
        "probe settlement refused: its login or configuration was replaced, or a purge holds the entry"
    );
}

/// Record that a refused re-probe settled nothing because its request no
/// longer held the re-probe.
fn emit_lost_probe_settlement(probe: &ProbeAdmission, surface: &str, attempted: &str) {
    tracing::debug!(
        event = "probe_settlement_stale",
        surface,
        state_key = %routectl_core::sanitize_for_log(&probe.state_key),
        capability_key = %probe.feature,
        attempted_outcome = attempted,
        "probe settlement ignored: the request no longer holds the re-probe"
    );
}

/// Record that a settlement was refused because learning was disabled after
/// the admission was granted. The slot was released; nothing else moved, so
/// the ordinary settlement event is not emitted.
fn emit_closed_probe_settlement(probe: &ProbeAdmission, surface: &str, attempted: &str) {
    tracing::debug!(
        event = "probe_settlement_closed",
        surface,
        state_key = %routectl_core::sanitize_for_log(&probe.state_key),
        capability_key = %probe.feature,
        attempted_outcome = attempted,
        "probe settlement refused: learning was disabled after the admission was granted"
    );
}

/// Emit the probe-settlement observability event for one admission. DEBUG
/// level: routine per-request bookkeeping, not an operator-actionable signal.
/// Capability TOKEN + state_key only -- never a request body. `outcome` is the
/// settlement disposition (`success` | `same_capability` | `other_error`) and
/// `reason` its settlement cause (`success` | `same_capability` | `terminal` |
/// `unreached`); `reached_target` is false only for a never-reached admission.
fn emit_probe_settlement(
    admission: &ProbeAdmission,
    surface: &str,
    outcome: &str,
    reached_target: bool,
    reason: &str,
) {
    tracing::debug!(
        event = "probe_settlement",
        state_key = %routectl_core::sanitize_for_log(&admission.state_key),
        capability_key = %admission.feature,
        provider_kind = admission.provider_kind,
        surface,
        outcome,
        reached_target,
        reason,
        "learned re-probe admission settled",
    );
}

/// True when `req` is an availability/quota probe: its `max_tokens`
/// is set and at or below the configured `probe_max_tokens` threshold.
/// Claude Code sends `max_tokens=1` probes to `/v1/messages` whose tiny
/// output is never read; the failure decision never retries one and keeps
/// it in its own run of seats (see `outcome_rule::decide`).
/// `probe_max_tokens = 0` disables detection (no request is a probe);
/// a request with no `max_tokens` is never a probe.
pub(super) fn is_probe_request(req: &ChatRequest, policy: &RetryPolicy) -> bool {
    policy.probe_max_tokens > 0 && req.max_tokens.is_some_and(|m| m <= policy.probe_max_tokens)
}

#[cfg(test)]
#[path = "probe_detection_tests.rs"]
mod probe_detection_tests;

#[cfg(test)]
#[path = "probe_seat_failover_tests.rs"]
mod probe_seat_failover_tests;

#[cfg(test)]
#[path = "retry_preserves_upstream_error_tests.rs"]
mod retry_preserves_upstream_error_tests;

#[cfg(test)]
#[path = "gate_error_does_not_mask_real_error_tests.rs"]
mod gate_error_does_not_mask_real_error_tests;

#[cfg(test)]
#[path = "breaker_park_preserves_upstream_error_tests.rs"]
mod breaker_park_preserves_upstream_error_tests;

#[cfg(test)]
#[path = "circuit_breaker_slot_release_tests.rs"]
mod circuit_breaker_slot_release_tests;

#[cfg(test)]
#[path = "probe_admission_settlement_tests.rs"]
mod probe_admission_settlement_tests;
