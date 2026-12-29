//! Notes on the request's observation slot why a reply could not be read to
//! its end: an event routectl cannot parse, or bytes that stopped arriving.
//!
//! Only the reason is noted, never what was read. A stop of routectl's own (a
//! size cap, tool calls it cannot pair) and an error the provider reports are
//! not read failures and are noted by nobody.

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
