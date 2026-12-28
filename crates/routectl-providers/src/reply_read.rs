//! Notes on the request's observation slot why a reply could not be read to
//! its end: an event routectl cannot parse, or bytes that stopped arriving.
//!
//! Only the reason is noted, never what was read. A stop of routectl's own (a
//! size cap, tool calls it cannot pair) and an error the provider reports are
//! not read failures and are noted by nobody.

use eventsource_stream::EventStreamError;
use routectl_core::{Error, ReplyDefect, ReplyReadFailure, RequestObservation};

/// Note `failure` on `slot`, when the request carries one.
pub fn note(slot: Option<&RequestObservation>, failure: ReplyReadFailure) {
    if let Some(slot) = slot {
        slot.note_reply_read_failure(failure);
    }
}

/// Note why the event stream itself failed with `error`.
pub fn note_event_error<E>(slot: Option<&RequestObservation>, error: &EventStreamError<E>) {
    let failure = match event_defect(error) {
        None => ReplyReadFailure::Interrupted,
        Some(_) => ReplyReadFailure::Unreadable,
    };
    note(slot, failure);
}

/// The error a stream ends in when the event stream itself failed with
/// `error`. A client may read `text`.
pub fn event_stream_error<E>(text: String, error: &EventStreamError<E>) -> Error {
    match event_defect(error) {
        None => Error::stream_cut(text),
        Some(defect) => Error::stream_rejected(text, defect),
    }
}

/// What was wrong with the bytes `error` is about, or none when they stopped
/// arriving.
fn event_defect<E>(error: &EventStreamError<E>) -> Option<ReplyDefect> {
    match error {
        EventStreamError::Transport(_) => None,
        // The bytes ended inside a character: a cut, not a bad byte.
        EventStreamError::Utf8(e) if e.utf8_error().error_len().is_none() => None,
        EventStreamError::Utf8(_) => Some(ReplyDefect::whole("not valid UTF-8")),
        EventStreamError::Parser(_) => Some(ReplyDefect::whole("not a valid event stream")),
    }
}
