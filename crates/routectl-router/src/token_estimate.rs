//! Rough whole-request token estimates from serialized JSON byte length.
//!
//! One floor value for gating and persistence, one display value for clients,
//! both derived from the same bytes and the same divisor.

use routectl_core::schema::ChatRequest;

/// Bytes-per-token divisor for the rough token estimate. Matches
/// `routectl_core::context_reduction`'s `BYTES_PER_TOKEN_ESTIMATE` so request
/// estimates and reduction savings are in the same unit (an operator-facing
/// signal, not a billing figure). Also the denominator of every floor estimate
/// [`estimate_total_tokens`] persists, so a caller measuring a different byte
/// stream with the same rule divides by this rather than restating it.
pub const BYTES_PER_TOKEN_ESTIMATE: u64 = 4;

/// Rough token estimate for the whole request: serialized byte length / 4.
///
/// The FLOOR division is load-bearing: this value keys the window gate, the
/// trim trigger, calibration evidence and the persisted `calib_estimated_tokens`
/// / `would_trim_*` columns, whose meaning must stay comparable across
/// deploys. A client-facing display reads [`estimate_meter_tokens`] instead.
pub fn estimate_total_tokens(req: &ChatRequest) -> u64 {
    serialized_len(req) / BYTES_PER_TOKEN_ESTIMATE
}

/// Client-facing context-meter estimate for the whole request: the same
/// serialized byte length as `estimate_total_tokens`, with the one
/// display rule that a request serializing to any bytes never shows zero.
///
/// Display only: never feed this into a persisted column or a gating
/// decision -- those stay on the floor value.
#[must_use]
pub fn estimate_meter_tokens(req: &ChatRequest) -> u64 {
    meter_tokens_from_bytes(serialized_len(req))
}

/// Both whole-request estimates from one serialization of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestEstimate {
    /// Exactly [`estimate_total_tokens`]: the persisted, gating floor.
    pub total: u64,
    /// Exactly [`estimate_meter_tokens`]: the client-facing display value.
    pub meter: u64,
}

/// [`estimate_total_tokens`] and [`estimate_meter_tokens`] of `req`,
/// serializing it once instead of twice.
#[must_use]
pub fn estimate_request(req: &ChatRequest) -> RequestEstimate {
    let bytes = serialized_len(req);
    RequestEstimate {
        total: bytes / BYTES_PER_TOKEN_ESTIMATE,
        meter: meter_tokens_from_bytes(bytes),
    }
}

/// Minimum-nonzero bytes/4: zero bytes show zero, any nonzero byte count
/// shows at least one token, otherwise the floor quotient.
const fn meter_tokens_from_bytes(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else if bytes < BYTES_PER_TOKEN_ESTIMATE {
        1
    } else {
        bytes / BYTES_PER_TOKEN_ESTIMATE
    }
}

/// Serialized JSON byte length of any serializable value. A serialize failure
/// (not expected for canonical types) contributes 0 rather than panicking.
pub fn serialized_len<T: serde::Serialize>(value: &T) -> u64 {
    serde_json::to_string(value).map_or(0, |s| s.len() as u64)
}

#[cfg(test)]
#[path = "token_estimate_tests.rs"]
mod tests;
