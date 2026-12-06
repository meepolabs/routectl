//! Learned real/raw input ratios for the context meter's opening count.
//!
//! A ratio is the upstream's cache-inclusive input total for a settled turn
//! over that turn's raw estimate (`estimate_request(req).total`, bytes/4 of
//! the inbound request), in integer permille. Two tiers learn it: the
//! (session, requested model) pair keeps its latest sample, and the
//! requested model keeps a moving average. All arithmetic saturates.
//!
//! The constants come from replaying 48 hours of usage-ledger rows through
//! candidate estimators: "pair ratio, else model average at weight 0.2"
//! was the estimator scored, and in those rows every real/raw ratio above
//! 2.56 came from a request under 1024 raw tokens.

/// Weight of a new sample in the per-model moving average, in permille.
pub const MODEL_RATIO_WEIGHT_PERMILLE: u64 = 200;

/// Smallest raw estimate a sample may come from, in tokens. Small side
/// requests share a session with the main conversation and carry ratios
/// far from it.
pub const RATIO_SAMPLE_FLOOR_TOKENS: u64 = 1024;

/// Lowest ratio the per-model average accepts, in permille. A sample
/// outside the band is refused, not clamped; the pair ratio has no band.
pub const MODEL_RATIO_MIN_PERMILLE: u64 = 500;

/// Highest ratio the per-model average accepts, in permille.
pub const MODEL_RATIO_MAX_PERMILLE: u64 = 2_000;

/// A ratio of one.
pub const IDENTITY_PERMILLE: u64 = 1_000;

/// Bound on the number of requested models holding an average.
pub const MODEL_RATIO_CAPACITY: usize = 256;

/// One admitted sample: a raw estimate at or above the floor and a nonzero
/// upstream input total. Only constructible through [`RatioSample::admit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RatioSample {
    permille: u64,
}

impl RatioSample {
    /// Admit a sample, or `None` when `raw_total` is under
    /// [`RATIO_SAMPLE_FLOOR_TOKENS`] or `terminal_input` is zero.
    pub fn admit(raw_total: u64, terminal_input: u64) -> Option<Self> {
        if raw_total < RATIO_SAMPLE_FLOOR_TOKENS || terminal_input == 0 {
            return None;
        }
        Some(Self {
            permille: scaled(terminal_input, IDENTITY_PERMILLE, raw_total),
        })
    }

    /// `terminal_input / raw_total` in permille, floored and saturating.
    pub const fn permille(self) -> u64 {
        self.permille
    }

    /// The permille the per-model average may take, or `None` when it falls
    /// outside [`MODEL_RATIO_MIN_PERMILLE`]..=[`MODEL_RATIO_MAX_PERMILLE`].
    pub const fn model_permille(self) -> Option<u64> {
        if self.permille >= MODEL_RATIO_MIN_PERMILLE && self.permille <= MODEL_RATIO_MAX_PERMILLE {
            Some(self.permille)
        } else {
            None
        }
    }
}

/// One step of the per-model moving average. With no prior average the
/// sample seeds it exactly.
pub fn model_average_step(prior: Option<u64>, sample_permille: u64) -> u64 {
    let Some(prior) = prior else {
        return sample_permille;
    };
    let kept = u128::from(prior) * u128::from(IDENTITY_PERMILLE - MODEL_RATIO_WEIGHT_PERMILLE);
    let added = u128::from(sample_permille) * u128::from(MODEL_RATIO_WEIGHT_PERMILLE);
    saturate((kept + added) / u128::from(IDENTITY_PERMILLE))
}

/// `raw_total` scaled by `permille`, saturating. A nonzero raw estimate
/// never scales to zero, matching the meter's one-token minimum for a
/// non-empty request.
pub fn apply_ratio(raw_total: u64, permille: u64) -> u64 {
    if raw_total == 0 {
        return 0;
    }
    scaled(raw_total, permille, IDENTITY_PERMILLE).max(1)
}

/// `value * numerator / denominator`, floored, saturating at `u64::MAX`.
/// `denominator` is never zero at a call site.
fn scaled(value: u64, numerator: u64, denominator: u64) -> u64 {
    saturate(u128::from(value) * u128::from(numerator) / u128::from(denominator))
}

fn saturate(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "ratio_tests.rs"]
mod tests;
