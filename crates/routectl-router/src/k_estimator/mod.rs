//! Per-session cache-reuse tracker.
//!
//! Exposes a `KEstimator` trait that, given a (session, provider_kind, model)
//! triple, returns a confidence-bracketed estimate of how many times a
//! freshly-written cache prefix will be re-read before it ages out. Only
//! a calibrated estimate is evidence to act on; a cold or thinly sampled one
//! is not.
//!
//! This module holds the contract (trait and types). `store` keeps the
//! session-keyed samples, `default_impl` estimates from them, and `rebuild`
//! refills them from ledger rows.

pub mod default_impl;
pub mod rebuild;
pub mod store;

pub use default_impl::LedgerBackedK;
pub use rebuild::{LedgerReader, LedgerSampleRow, rebuild_into};
pub use store::{K_SESSION_CAPACITY, KSessionKey, KSessionStore, KSessionWindow, Sample};

use std::time::{Duration, SystemTime};

/// Query parameters for a single K estimation. Borrowed so the call site
/// never pays an allocation on the hot path.
///
/// `session_key` is optional: a request that arrives without a session
/// identifier (a one-shot count_tokens probe, an unauthenticated dev call)
/// still gets a `Cold` estimate, just keyed only by (provider_kind, model).
///
/// `ttl` is the cache prefix's expected lifetime as configured for the
/// served target; `now` is the dispatch-time wall clock. Both are passed in
/// rather than read inside the estimator so tests can pin them.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct KQuery<'a> {
    /// Inbound session identifier (typically the conversation-scoped token
    /// that also keys `crate::seat_pool::StickyPins`). `None` for one-shot
    /// requests that carry no session.
    pub session_key: Option<&'a str>,
    /// Stable provider-kind token of the served target (`anthropic-api` |
    /// `openai-compat` | `bedrock` | `openai-responses`).
    pub provider_kind: &'a str,
    /// Served model nickname -- the operator-facing label, not the upstream
    /// wire id.
    pub model: &'a str,
    /// Configured TTL of the cache prefix being priced. Also bounds
    /// the age of the samples an estimate may count: evidence older than
    /// `now - ttl` predates the cache period being priced and is discarded.
    pub ttl: Duration,
    /// Dispatch-time wall clock used to age live ledger samples.
    pub now: SystemTime,
}

/// A bracketed estimate of expected cache re-reads for a single (session,
/// provider_kind, model) triple.
///
/// Three bounds rather than a bare point estimate: the floor is the only
/// bound a caller may act on; the point estimate and the ceiling are
/// informational.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct KEstimate {
    /// Lower confidence bound, the only bound a caller may act on.
    pub k_floor: f64,
    /// Best point estimate. Informational only.
    pub k_point: f64,
    /// Upper confidence bound. Informational only.
    pub k_ceiling: f64,
    /// Number of live samples that fed the estimate. Zero for a cold
    /// default.
    pub samples: u32,
    /// Confidence class. Only `Calibrated` may be acted on.
    pub confidence: Confidence,
    /// Provenance: where the numbers came from, telling a learned
    /// estimate from a cold default.
    pub source: EstimateSource,
}

/// Confidence class for a [`KEstimate`].
///
/// `#[non_exhaustive]` because additive ranks (e.g. `Stale` for a session
/// whose ledger samples are older than the TTL) will land without bumping
/// a major version.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Confidence {
    /// No samples observed for this triple. The floor is a hard 0; the
    /// point and ceiling fall back to a conservative default.
    Cold,
    /// Some samples, but below the calibration threshold. Must not be
    /// acted on.
    Low,
    /// Enough samples to set a defensible floor that a caller may act on.
    Calibrated,
}

/// Provenance of the estimate. Surfaced for diagnostic display only.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EstimateSource {
    /// Derived from the live ledger window for this triple.
    LiveLedger,
    /// Derived from a longer-window rebuild (snapshot) when the live
    /// window held too few samples.
    RebuildOnly,
    /// No samples available; cold default.
    ColdDefault,
}

/// Abstract K estimator. The default implementation reads the usage ledger;
/// tests substitute a stub. `Send + Sync` so the router can hold one behind
/// an `Arc` and share it across dispatch tasks.
pub trait KEstimator: Send + Sync {
    /// Return an estimate for `q`. Implementations must be cheap on the
    /// hot path (no IO, no allocation in the steady state) and must never
    /// panic on a query that names an unknown triple -- a cold default is
    /// always a valid answer.
    fn estimate(&self, q: &KQuery<'_>) -> KEstimate;
}
