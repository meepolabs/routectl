//! The contract for whoever keeps a history of accepted meter readings.
//!
//! The history lives in a crate this one does not depend on, so the trait is
//! declared here, where readings are accepted, and implemented there.

use super::view::AcceptedReading;

/// Receives every reading the account meter accepts, from response headers
/// and the usage poll alike.
///
/// Called on the request path, with no meter or credential lock held, so an
/// implementation must not block or wait. Concurrent requests call it at
/// once, in no particular order.
pub trait ReadingRecorder: Send + Sync {
    /// Record one accepted reading of `account` (a credential account key).
    fn record(&self, account: &str, reading: &AcceptedReading);

    /// `account`'s readings were forgotten because its login changed: hold
    /// back nothing on the strength of what was recorded before.
    fn forget(&self, account: &str);
}
