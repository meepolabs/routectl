//! Contract types and the diff engine for comparing what a client sent with
//! what routectl sent upstream on the same attempt.
//!
//! Everything here is content-free by construction: a [`WirePath`] carries
//! only sanitized key names and indices, the closed enums label findings,
//! and the carriage types that do hold body bytes never render them through
//! `Debug`. A [`RequestOutline`] describes the form of one request without its
//! content. Nothing in this module performs I/O.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

mod assemble;
mod carriage;
mod change;
mod diff;
mod edits;
mod lane;
mod outline;
mod path;

pub use assemble::{Assembled, IncompleteReason, SseFrame, StreamAssembler, StreamExit};
pub use carriage::{AttemptRecord, IngressWire, TapContents, WireTap};
pub(crate) use change::merge_findings;
pub use change::{MAX_CHANGE_PATTERNS, WireChange, WirePattern};
pub use diff::{DiffOutcome, Finding, MAX_DIFF_DEPTH, MAX_DIFF_NODES, diff};
pub use edits::{
    DeclaredEdit, EditKind, EditPatternError, EditSite, PathClass, RejectionProvenance,
};
pub use lane::{
    EgressKind, IngressDialect, Lane, LaneClass, Leg, captures_stream_unknowns, forwards_unknowns,
};
pub use outline::{
    MAX_OUTLINE_BODY_LEN, MAX_OUTLINE_DEPTH, MAX_OUTLINE_LEN, MAX_OUTLINE_NODES, OutlineError,
    RequestOutline, outline,
};
#[cfg(any(test, feature = "test-utils"))]
pub use outline::{
    bodies as outline_bodies, planting as outline_planting, reader as outline_reader,
};
pub(crate) use path::{KeyScope, keyword_scope};
pub use path::{MAX_WIRE_PATH_DEPTH, MAX_WIRE_PATH_LEN, WILDCARD_SEGMENT, WirePath};
