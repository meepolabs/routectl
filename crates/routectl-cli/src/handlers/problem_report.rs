//! What a finished request leaves for the problem list, and when: the usage
//! row decides what is listed, and the outline is made only once the client
//! has the whole answer, because a large body takes a while to outline.
//!
//! The client's body stays on the task that answers the request and is
//! dropped with the [`ProblemReport`] that reads it.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::response::Response;
use http_body::{Frame, SizeHint};
use parking_lot::Mutex;
use routectl_core::wire_check::{IngressDialect, IngressWire, MAX_OUTLINE_BODY_LEN, outline};
use routectl_core::{ObservationSnapshot, ReplyReadFailure};
use routectl_usage::{Harness, UsageRecord};

use super::usage_capture::epoch_ms_now;
use crate::server::problems::{
    Ended, Found, HarnessVersion, ModelNote, NoOutline, ProblemKind, ProblemStore, Sighting,
};

/// What a request needs to be listed, held from its start to its usage row.
/// Holds the client's body by reference count, and none over the size limit.
pub(super) struct ReportSeed {
    store: Arc<ProblemStore>,
    client_format: IngressDialect,
    body: Option<Bytes>,
    version: Option<HarnessVersion>,
}

impl ReportSeed {
    pub(super) fn new(store: Arc<ProblemStore>, wire: &IngressWire, harness: Harness) -> Self {
        let version = match harness {
            Harness::ClaudeCode | Harness::CodexCli => wire.client_version.as_deref(),
            Harness::Other => None,
        };
        Self {
            store,
            client_format: wire.dialect,
            body: (wire.bytes.len() <= MAX_OUTLINE_BODY_LEN).then(|| wire.bytes.clone()),
            version: version.and_then(HarnessVersion::parse),
        }
    }

    /// The report of the request `row` records, or none when it ended with
    /// nothing to list; the body is then dropped here.
    pub(super) fn into_report(
        self,
        row: &UsageRecord,
        snapshot: &ObservationSnapshot,
        failure: Option<FinalFailure>,
    ) -> Option<Box<ProblemReport>> {
        let found = found_in(snapshot, failure);
        if snapshot.probe || found.is_empty() {
            return None;
        }
        Some(Box::new(ProblemReport {
            seed: self,
            ended: Ended {
                at: Instant::now(),
                epoch_ms: epoch_ms_now(),
            },
            streamed: row.stream,
            found,
            harness: row.harness,
            fell_back: row.fallback_count > 0 || snapshot.fell_back,
            upstream: row.upstream.clone(),
        }))
    }
}

/// How a request that ended in an error failed, as far as the list cares: read
/// from the class the usage row records, so the two never tell it apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinalFailure {
    /// The error class `internal`.
    Internal,
    /// The error class `normalize_response`: a whole reply that did not
    /// arrive or did not parse.
    ReplyRefused,
    /// An error without a status from the provider: what a reply that cannot
    /// be read ends in, and an outage too.
    NoStatus,
    /// Routectl could not write the reply in the client's format.
    NotRendered,
}

impl FinalFailure {
    /// What an error of `class` ([`error_class_of`]) says; none for a class that
    /// is never listed. `is_unanswered` when the provider gave no status, which
    /// the class does not tell: a provider's own status rules a read failure
    /// out, since a walk can return an earlier target's refusal after a later
    /// reply broke.
    ///
    /// [`error_class_of`]: super::usage_capture::error_class_of
    pub(super) fn of_class(class: &str, is_unanswered: bool) -> Option<Self> {
        match class {
            "internal" => Some(Self::Internal),
            "normalize_response" => Some(Self::ReplyRefused),
            "streaming" => Some(Self::NoStatus),
            "upstream" if is_unanswered => Some(Self::NoStatus),
            _ => None,
        }
    }
}

/// Everything the request ended with that is listed, each kind once.
fn found_in(snapshot: &ObservationSnapshot, failure: Option<FinalFailure>) -> Vec<Found> {
    let failed = match (failure, snapshot.reply_read_failure) {
        (Some(FinalFailure::NotRendered), _) => Some(ProblemKind::ReplyNotRendered),
        (Some(FinalFailure::Internal), _) => Some(ProblemKind::InternalError),
        (Some(FinalFailure::ReplyRefused), None | Some(ReplyReadFailure::Unreadable))
        | (Some(FinalFailure::NoStatus), Some(ReplyReadFailure::Unreadable)) => {
            Some(ProblemKind::ReplyUnreadable)
        }
        _ => None,
    };
    let failed = failed.map(|kind| Found {
        kind,
        provider_format: snapshot.last_egress.map(|egress| egress.label()),
        paths: Vec::new(),
    });
    let changed = snapshot.wire_changes.iter().map(|change| Found {
        kind: ProblemKind::UnexplainedChange {
            leg: change.leg(),
            class: change.class(),
        },
        provider_format: Some(change.lane().egress().label()),
        paths: change.patterns().to_vec(),
    });
    let lost = snapshot
        .translation_drop_kinds
        .iter()
        .map(|(lane, class)| Found {
            kind: ProblemKind::KnownLimit { lane, class },
            provider_format: Some(lane),
            paths: Vec::new(),
        });
    failed.into_iter().chain(changed).chain(lost).collect()
}

/// A finished request that is to be listed. Dropping it outlines the body
/// and hands the sighting to the store, so whoever holds it decides when.
pub(super) struct ProblemReport {
    seed: ReportSeed,
    ended: Ended,
    streamed: bool,
    found: Vec<Found>,
    harness: Harness,
    fell_back: bool,
    upstream: Option<String>,
}

impl ProblemReport {
    fn model(&self) -> ModelNote {
        if self.fell_back {
            return ModelNote::FellBack;
        }
        self.upstream.as_deref().map_or(ModelNote::Unknown, |id| {
            routectl_router::prices::shipped_model_id(id)
                .map_or(ModelNote::Custom, ModelNote::Listed)
        })
    }
}

impl Drop for ProblemReport {
    fn drop(&mut self) {
        #[cfg(test)]
        self.seed.store.outline_hook.run();
        let outline = match self.seed.body.take() {
            None => Err(NoOutline::TooLarge),
            Some(body) => outline(&body, self.seed.client_format)
                .map(Arc::new)
                .map_err(|_| NoOutline::NotOutlined),
        };
        self.seed.store.note_ended(Sighting {
            ended: self.ended,
            client_format: self.seed.client_format,
            streamed: self.streamed,
            found: std::mem::take(&mut self.found),
            model: self.model(),
            harness: self.harness,
            version: self.seed.version,
            outline,
        });
    }
}

/// A place for a report, shared by a response body and the frames it gave
/// away. The report is dropped with the last of them, and the connection
/// drops a frame once its bytes are written to the socket. It drops the body
/// itself earlier, before anything is written.
#[derive(Clone, Default)]
pub(super) struct AfterSent(Arc<Mutex<Option<Box<ProblemReport>>>>);

impl AfterSent {
    pub(super) fn hold(&self, report: Option<Box<ProblemReport>>) {
        *self.0.lock() = report;
    }

    /// `bytes`, unchanged, keeping this place alive until they are dropped.
    pub(super) fn carried_by(&self, bytes: Bytes) -> Bytes {
        Bytes::from_owner(CarryingBytes {
            bytes,
            _after: self.clone(),
        })
    }
}

struct CarryingBytes {
    bytes: Bytes,
    _after: AfterSent,
}

impl AsRef<[u8]> for CarryingBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// `response`, whose request is listed once the client has the body.
pub(super) fn report_after(response: Response, report: Option<Box<ProblemReport>>) -> Response {
    let Some(report) = report else {
        return response;
    };
    let after = AfterSent::default();
    after.hold(Some(report));
    response.map(|inner| Body::new(ReportingBody { inner, after }))
}

/// A body whose frames carry an [`AfterSent`]; otherwise its inner body.
struct ReportingBody {
    inner: Body,
    after: AfterSent,
}

impl http_body::Body for ReportingBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        polled.map_ok(|frame| frame.map_data(|bytes| self.after.carried_by(bytes)))
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
#[path = "problem_report_tests.rs"]
mod tests;
