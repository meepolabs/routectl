//! What a reader does about a reply it cannot read as sent.
//!
//! [`event_stream_error`] is the error a stream ends in when the event stream
//! itself failed. A wrong shape a reader tolerates is no failure: the reply
//! goes on, and [`ToleratedDefects`] logs what was wrong.

#[cfg(any(feature = "anthropic-api", feature = "openai-responses"))]
use std::collections::BTreeSet;

use routectl_core::{Error, ReplyDefect};

use crate::event_stream::ReadError;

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
