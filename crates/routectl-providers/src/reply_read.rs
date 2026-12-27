//! Notes on the request's observation slot why a reply could not be read to
//! its end: an event routectl cannot parse, or bytes that stopped arriving.
//!
//! Only the reason is noted, never what was read. A stop of routectl's own (a
//! size cap, tool calls it cannot pair) and an error the provider reports are
//! not read failures and are noted by nobody.

use eventsource_stream::EventStreamError;
use routectl_core::{ReplyReadFailure, RequestObservation};

/// Note `failure` on `slot`, when the request carries one.
pub fn note(slot: Option<&RequestObservation>, failure: ReplyReadFailure) {
    if let Some(slot) = slot {
        slot.note_reply_read_failure(failure);
    }
}

/// Note why the event stream itself failed with `error`.
pub fn note_event_error<E>(slot: Option<&RequestObservation>, error: &EventStreamError<E>) {
    let failure = match error {
        EventStreamError::Transport(_) => ReplyReadFailure::Interrupted,
        // The bytes ended inside a character: a cut, not a bad byte.
        EventStreamError::Utf8(e) if e.utf8_error().error_len().is_none() => {
            ReplyReadFailure::Interrupted
        }
        EventStreamError::Utf8(_) | EventStreamError::Parser(_) => ReplyReadFailure::Unreadable,
    };
    note(slot, failure);
}
