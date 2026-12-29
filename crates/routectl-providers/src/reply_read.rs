//! Notes on the request's observation slot why a reply could not be read to
//! its end: an event routectl cannot parse, or bytes that stopped arriving.
//!
//! Only the reason is noted, never what was read. A stop of routectl's own (a
//! size cap, tool calls it cannot pair) and an error the provider reports are
//! not read failures and are noted by nobody.
//!
//! A wrong shape a reader tolerates is no failure either: the reply goes on,
//! and [`ToleratedDefects`] logs what was wrong.

#[cfg(any(feature = "anthropic-api", feature = "openai-responses"))]
use std::collections::BTreeSet;

use routectl_core::{Error, ReplyDefect, ReplyReadFailure, RequestObservation};

use crate::event_stream::ReadError;

/// Note `failure` on `slot`, when the request carries one.
pub fn note(slot: Option<&RequestObservation>, failure: ReplyReadFailure) {
    if let Some(slot) = slot {
        slot.note_reply_read_failure(failure);
    }
}

/// Note why the event stream itself failed with `error`.
pub fn note_event_error(slot: Option<&RequestObservation>, error: &ReadError) {
    let failure = match error {
        ReadError::Stopped(_) => ReplyReadFailure::Interrupted,
        ReadError::Unreadable(_) => ReplyReadFailure::Unreadable,
    };
    note(slot, failure);
}

/// The error a stream ends in when the event stream itself failed with
/// `error`. A client may read `text`.
pub fn event_stream_error(text: String, error: &ReadError) -> Error {
    match error {
        ReadError::Stopped(_) => Error::stream_cut(text),
        ReadError::Unreadable(_) => {
            Error::stream_rejected(text, ReplyDefect::whole("not valid UTF-8"))
        }
    }
}

/// Lines one reply may log about shapes it was not refused for.
#[cfg(any(feature = "anthropic-api", feature = "openai-responses"))]
const MAX_TOLERATED_LINES: usize = 16;

/// The defects of one reply that a reader tolerated and logged.
#[cfg(any(feature = "anthropic-api", feature = "openai-responses"))]
#[derive(Debug, Default)]
pub struct ToleratedDefects(BTreeSet<String>);

#[cfg(any(feature = "anthropic-api", feature = "openai-responses"))]
impl ToleratedDefects {
    /// Log that an event of `event_type` has `defect`, at its first
    /// occurrence in this reply.
    pub fn warn(&mut self, provider_id: &str, event_type: &str, defect: &ReplyDefect) {
        if self.0.len() >= MAX_TOLERATED_LINES || !self.0.insert(format!("{event_type} {defect}")) {
            return;
        }
        tracing::warn!(
            provider = provider_id,
            event_type,
            reason = %defect,
            "upstream stream event has a wrong member; what it held may be lost"
        );
    }
}

#[cfg(all(test, any(feature = "anthropic-api", feature = "openai-responses")))]
#[path = "reply_read_tests.rs"]
mod tests;
