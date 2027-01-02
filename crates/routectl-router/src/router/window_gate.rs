//! Proactive context-window gate: the second chain filter pass.
//!
//! Runs after the capability pre-filter and skips a chain target whose
//! context window cannot hold the estimated request plus its output reserve
//! and fixed headroom, so an oversized request never spends a doomed knock
//! on a small-window fallback. The reactive `context-window` failure class remains the
//! backstop for whatever the estimate lets through.
//!
//! Contract difference from `feature_filter`: this pass has NO empty-chain
//! error path. The estimate is approximate and a filter pass cannot prove a
//! survivor is dynamically dispatchable (the breaker / rpm gate consumes
//! budget when consulted), so the gate must never be the reason a request
//! has nowhere to go.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use routectl_core::ChatRequest;

use crate::calibration::Factor;

use super::{DispatchTarget, Router};

/// Fixed slack, in tokens, added on top of the estimate and the output
/// reserve before a target counts as too small.
///
/// Absolute rather than a fraction of the window, deliberately: a fractional
/// margin sized for a 200k window reserves hundreds of thousands of tokens on
/// a 1M window and skips targets that hold the request comfortably. 1024 is
/// small enough not to decide a skip on its own even on an 8k window. The
/// estimator's remaining error is left to the reactive `context-window`
/// backstop, where a miss costs one round trip before the request falls
/// onward.
///
/// Not an operator knob: a margin tuned per deployment turns a routing
/// decision into a support surface.
const HEADROOM_TOKENS: u64 = 1_024;

/// Minimum seconds between two skip WARNs in one process. A broken or
/// hostile client sending repeated oversized input must not turn correct
/// routing into an unbounded warning stream; the counter stays exact
/// regardless.
const SKIP_WARN_INTERVAL_SECS: u64 = 60;

/// Whether a target with `window` tokens of total context is too small for
/// `estimate` input tokens plus `reserve` output tokens plus
/// [`HEADROOM_TOKENS`].
///
/// The one decision site for the margin. Integer arithmetic throughout, so a
/// routing decision never hinges on a float comparison; saturating, so a
/// corrected estimate near `u64::MAX` reads as too large rather than wrapping.
const fn exceeds_window(estimate: u64, reserve: u64, window: u64) -> bool {
    estimate
        .saturating_add(reserve)
        .saturating_add(HEADROOM_TOKENS)
        > window
}

/// The output tokens the target's context window must leave room for: the
/// request's own `max_tokens`, else the target's configured output ceiling,
/// else the default the egress itself sends when it must fill `max_tokens`,
/// else `0` for an egress that forwards an omitted limit as omitted.
///
/// The configured window is TOTAL context, so the upstream reserves the
/// output limit from it before any input fits. A learned ceiling can lower
/// what is sent at dispatch; this reserve does not see it and so may
/// overstate the output, which only makes the gate more conservative.
fn output_reserve(req: &ChatRequest, target: &DispatchTarget) -> u64 {
    if let Some(max_tokens) = req.max_tokens {
        return u64::from(max_tokens);
    }
    if target.max_output_tokens > 0 {
        return u64::from(target.max_output_tokens);
    }
    let egress_fills = target
        .egress_kind
        .is_some_and(routectl_providers::anthropic_api::egress_fills_max_tokens);
    if egress_fills {
        u64::from(routectl_providers::anthropic_api::DEFAULT_MAX_OUTPUT_TOKENS)
    } else {
        0
    }
}

/// Epoch-second stamp of the last emitted skip WARN.
struct SkipWarnThrottle {
    last_warn_epoch_secs: AtomicU64,
}

impl SkipWarnThrottle {
    const fn new() -> Self {
        Self {
            last_warn_epoch_secs: AtomicU64::new(0),
        }
    }

    /// Claim the right to emit one WARN at `now_secs`, or refuse because the
    /// interval has not elapsed. One compare-and-swap, so concurrent
    /// claimants yield exactly one winner. `saturating_sub` makes a
    /// backwards clock jump suppress rather than re-open the window.
    fn claim(&self, now_secs: u64) -> bool {
        let last = self.last_warn_epoch_secs.load(Ordering::Relaxed);
        if now_secs.saturating_sub(last) < SKIP_WARN_INTERVAL_SECS {
            return false;
        }
        self.last_warn_epoch_secs
            .compare_exchange(last, now_secs, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }
}

/// The process-wide throttle the production call site shares. A per-process
/// stamp, not a per-record item cap: the stream this bounds is repeats across
/// REQUESTS, which no within-record sampler can see.
///
/// Deliberately process-wide rather than per-`Router`, unlike the skip
/// counter it accompanies: `RouterMetrics` carries across a hot-reload via
/// `carry_over_metrics_from`, so the two stay in agreement about whether a
/// skip happened -- neither resets independently of the other on a reload.
static SKIP_WARN_THROTTLE: SkipWarnThrottle = SkipWarnThrottle::new();

/// Seconds since the Unix epoch, `0` on a pre-epoch clock (which then
/// suppresses rather than emits, the safe direction for a bounded WARN).
fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// What one skipped target contributes to the WARN line: routectl-internal
/// identifiers and the configured window only.
struct SkipReport {
    state_key: String,
    nickname: String,
    window: u64,
    corrected_tokens: u64,
    reserve_tokens: u64,
}

impl Router {
    /// The learned per-lane correction to apply to this target's estimate,
    /// or `None` to compare the raw estimate exactly as the static gate does.
    ///
    /// Every refusal collapses here: a target that forms no lane (no
    /// provider kind), an unseen lane, one with too little or too old
    /// evidence, and one whose reduced ratio fell outside the sane band.
    /// One `None`, so there is one fallback path.
    ///
    /// The lane's model dimension is the wire upstream through
    /// [`super::wire_upstream`], the same derivation the recorded dispatch
    /// metadata uses; `requested_model` is the client's pre-rewrite model,
    /// which a forwarded-credential target sends verbatim.
    fn calibration_factor(
        &self,
        target: &DispatchTarget,
        requested_model: &str,
        now: SystemTime,
    ) -> Option<Factor> {
        let upstream = super::wire_upstream(
            target.use_forwarded_credential,
            requested_model,
            &target.upstream,
        );
        self.lane_calibration_factor(target.provider_kind?, upstream, now)
    }

    /// Skip chain targets whose context window cannot hold the estimated
    /// request plus its output reserve plus [`HEADROOM_TOKENS`].
    ///
    /// Never returns an empty chain and never returns an error: a chain of
    /// one is returned untouched before any estimate is computed, a target
    /// whose `[models.X] context_window` is unset is kept, and a chain whose
    /// every target overflows is returned unchanged so the caller still
    /// sees exactly today's upstream error rather than a routectl-invented
    /// one.
    pub(super) fn filter_chain_by_window(
        &self,
        chain: Vec<DispatchTarget>,
        req: &ChatRequest,
    ) -> Vec<DispatchTarget> {
        self.filter_chain_by_window_with(chain, req, &SKIP_WARN_THROTTLE)
    }

    /// The gate's body with the WARN throttle passed in. Split from
    /// `filter_chain_by_window` only so a test can bound the WARN stream
    /// against a throttle no sibling test has already claimed.
    fn filter_chain_by_window_with(
        &self,
        chain: Vec<DispatchTarget>,
        req: &ChatRequest,
        throttle: &SkipWarnThrottle,
    ) -> Vec<DispatchTarget> {
        // Kill switch plus the FIRST never-skip-the-last layer. Both return
        // before an estimate exists, so a disabled gate (or a chain with
        // nothing to fall to) computes nothing, reorders nothing, counts
        // nothing, and logs nothing.
        if !self.config.window_gate.enabled || chain.len() <= 1 {
            return chain;
        }
        // Decide first, act second: neither the counter nor the WARN may
        // move for a skip the layers below go on to refuse.
        let mut estimate: Option<u64> = None;
        let mut overflowing: Vec<bool> = vec![false; chain.len()];
        let mut first_skipped: Option<SkipReport> = None;
        // One clock read for the whole pass, so every target's evidence is
        // aged against the same instant.
        let now = SystemTime::now();
        for (idx, target) in chain.iter().enumerate() {
            // A target whose `[models.X] context_window` is unset is KEPT:
            // skipping is the aggressive behavior here, and an
            // unknown fact never enables it. The accessor is shared with the
            // `/v1/models` discovery read, so the two surfaces cannot report
            // different windows for one target.
            let Some(window) = target.model.context_window_tokens() else {
                continue;
            };
            // Serializing the request is the expensive part, so it happens
            // once and only for a chain that has a window to compare
            // against.
            let estimated_tokens =
                *estimate.get_or_insert_with(|| crate::token_estimate::estimate_total_tokens(req));
            // The corrected figure is a LOCAL, deliberately. Each target is
            // its own lane, so one raw serialization feeds a per-target
            // corrected value here -- and no other estimate consumer can
            // adopt this number, which is what keeps the persisted
            // estimate columns meaning exactly what they meant before.
            let corrected_tokens = self
                .calibration_factor(target, &req.model, now)
                .map_or(estimated_tokens, |factor| factor.apply(estimated_tokens));
            let window = u64::from(window);
            let reserve_tokens = output_reserve(req, target);
            if !exceeds_window(corrected_tokens, reserve_tokens, window) {
                continue;
            }
            overflowing[idx] = true;
            if first_skipped.is_none() {
                first_skipped = Some(SkipReport {
                    state_key: target.state_key.clone(),
                    nickname: target.nickname.clone().unwrap_or_default(),
                    window,
                    corrected_tokens,
                    reserve_tokens,
                });
            }
        }
        let skips = overflowing.iter().filter(|over| **over).count();
        // SECOND never-skip-the-last layer: a skip is realized only while
        // another candidate remains. Every target overflowing means there is
        // nothing to fall to, so the resolved chain stands unchanged and no
        // skip is counted, no WARN emitted.
        if skips == 0 || skips == chain.len() {
            return chain;
        }
        let (Some(estimated_tokens), Some(report)) = (estimate, first_skipped) else {
            return chain;
        };
        // One `incr_` per skip so the counter is the authoritative skip
        // count, not a per-request event count; the last increment's return
        // is the running total the WARN reports.
        let mut skips_total = 0;
        for _ in 0..skips {
            skips_total = self.metrics.incr_window_gate_skip();
        }
        // One line per interval per process, naming the first skipped
        // target. routectl-internal identifiers (state key, model nickname)
        // and window / estimate figures ONLY -- never anything from the
        // request body, its tools, its attachments, or the session key.
        //
        // Both figures are reported: the raw estimate, and the corrected one
        // the decision actually used. They are equal on an uncorrected lane,
        // and their divergence is the only way an operator can see a learned
        // correction move a skip.
        if throttle.claim(now_epoch_secs()) {
            tracing::warn!(
                event = "window_gate_skip",
                state_key = %routectl_core::sanitize_for_log(&report.state_key),
                model = %routectl_core::sanitize_for_log(&report.nickname),
                estimated_tokens,
                corrected_tokens = report.corrected_tokens,
                reserve_tokens = report.reserve_tokens,
                window_tokens = report.window,
                skips_total,
                "target context window cannot hold the estimated request; \
                 skipped before dispatch",
            );
        }
        let mut kept: Vec<DispatchTarget> = Vec::with_capacity(chain.len() - skips);
        let mut skipped: Vec<DispatchTarget> = Vec::with_capacity(skips);
        for (target, over) in chain.into_iter().zip(overflowing) {
            if over {
                skipped.push(target);
            } else {
                kept.push(target);
            }
        }
        // THIRD never-skip-the-last layer: an empty result is refused, and
        // `skipped` is the original chain in its original order in exactly
        // that case. There is no empty-chain error path in this module.
        //
        // Deliberately redundant: the all-overflow refusal above already
        // guarantees a survivor, so this cannot fire today. It stays because
        // the never-empty guarantee must not rest on a single condition --
        // a future edit to either layer above leaves this one standing. Do
        // not strip it as dead code.
        if kept.is_empty() {
            return skipped;
        }
        kept
    }
}

#[cfg(test)]
#[path = "window_gate_tests.rs"]
mod window_gate_tests;
