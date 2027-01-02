//! Which reasoning of a request a Responses lane is sent back, and its
//! removal. The Responses egress and the router's repairs both ask here, so
//! what a repair takes out is what the egress would have sent.
//!
//! An assistant turn holds such reasoning as `reasoning_details` or, from a
//! client whose dialect has no place for the artifact's id and scheme, as a
//! `redacted_thinking` part holding a [`reasoning_envelope`].

use crate::reasoning_format::{
    ReplayScheme, Replayability, is_replayable, is_responses_family, scheme_of,
};
use crate::{
    ContentPart, KnownContentPart, Message, MessageContent, ReasoningDetail, ReasoningDetailKind,
    Role, reasoning_envelope,
};

/// Whether reasoning tagged `format` goes out to a lane of scheme `lane`: a
/// Responses-family tag whose scheme the lane is not proven to reject.
#[must_use]
pub fn is_replayed_format(format: Option<&str>, lane: ReplayScheme) -> bool {
    is_responses_family(format) && is_replayable(scheme_of(format), lane) != Replayability::Strip
}

/// The claimed `(scheme tag, id, blob)` of a `redacted_thinking` blob that
/// goes out to a lane of scheme `lane` as a reasoning item. The claim is the
/// client's and only selects among what [`is_replayed_format`] allows.
#[must_use]
pub fn replayed_envelope(data: &str, lane: ReplayScheme) -> Option<(&str, Option<&str>, &str)> {
    reasoning_envelope::unwrap(data).filter(|(tag, _, _)| is_replayed_format(Some(tag), lane))
}

/// The signature a lane of scheme `lane` is sent for the details of `details`
/// under `id`: that of the first encrypted one, unless it is empty.
#[must_use]
pub fn sent_signature<'a>(
    details: &'a [ReasoningDetail],
    id: Option<&str>,
    lane: ReplayScheme,
) -> Option<&'a str> {
    details
        .iter()
        .filter(|detail| {
            detail.id.as_deref() == id
                && matches!(detail.kind, ReasoningDetailKind::Encrypted)
                && is_replayed_format(detail.format.as_deref(), lane)
        })
        .find_map(|detail| member(detail, "encrypted_content"))
        .filter(|signature| !signature.is_empty())
}

/// Whether `details` put a reasoning item on the wire of a lane of scheme
/// `lane`: one with a signature, or a summary alone. The turn's parts are then
/// held back.
#[must_use]
pub fn details_send_reasoning(details: &[ReasoningDetail], lane: ReplayScheme) -> bool {
    details_send_signature(details, lane)
        || details.iter().any(|detail| {
            matches!(detail.kind, ReasoningDetailKind::Summary)
                && is_replayed_format(detail.format.as_deref(), lane)
                && member(detail, "text").is_some()
        })
}

/// Whether `msg` puts encrypted reasoning on the wire of a lane of scheme
/// `lane`.
#[must_use]
pub fn sends_encrypted_reasoning(msg: &Message, lane: ReplayScheme) -> bool {
    if !matches!(msg.role, Role::Assistant) {
        return false;
    }
    details_send_signature(&msg.reasoning_details, lane)
        || (!details_send_reasoning(&msg.reasoning_details, lane)
            && parts(msg)
                .iter()
                .any(|part| part_scheme(part, lane).is_some()))
}

fn details_send_signature(details: &[ReasoningDetail], lane: ReplayScheme) -> bool {
    details
        .iter()
        .filter(|detail| {
            matches!(detail.kind, ReasoningDetailKind::Encrypted)
                && is_replayed_format(detail.format.as_deref(), lane)
        })
        .any(|detail| sent_signature(details, detail.id.as_deref(), lane).is_some())
}

/// What [`remove_replayed_reasoning`] took out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemovedReasoning {
    /// How many details and parts.
    pub artifacts: usize,
    /// Their distinct schemes, in the order first seen.
    pub schemes: Vec<ReplayScheme>,
}

impl RemovedReasoning {
    fn note(&mut self, scheme: ReplayScheme) {
        self.artifacts += 1;
        if !self.schemes.contains(&scheme) {
            self.schemes.push(scheme);
        }
    }
}

/// Take every detail and part of `msg` out that goes out to a lane of scheme
/// `lane` as reasoning, the parts its details hold back included, and add
/// them to `removed`. Everything else keeps its place and its bytes.
pub fn remove_replayed_reasoning(
    msg: &mut Message,
    lane: ReplayScheme,
    removed: &mut RemovedReasoning,
) {
    if !matches!(msg.role, Role::Assistant) {
        return;
    }
    msg.reasoning_details.retain(|detail| {
        let format = detail.format.as_deref();
        let is_kept = !is_replayed_format(format, lane);
        if !is_kept {
            removed.note(scheme_of(format));
        }
        is_kept
    });
    if let MessageContent::Parts(parts) = &mut msg.content {
        parts.retain(|part| {
            let scheme = part_scheme(part, lane);
            if let Some(scheme) = scheme {
                removed.note(scheme);
            }
            scheme.is_none()
        });
    }
}

fn member<'a>(detail: &'a ReasoningDetail, key: &str) -> Option<&'a str> {
    detail.payload.get(key).and_then(serde_json::Value::as_str)
}

fn parts(msg: &Message) -> &[ContentPart] {
    match &msg.content {
        MessageContent::Parts(parts) => parts,
        MessageContent::Text(_) | MessageContent::Null => &[],
    }
}

fn part_scheme(part: &ContentPart, lane: ReplayScheme) -> Option<ReplayScheme> {
    let ContentPart::Known(KnownContentPart::RedactedThinking { data, .. }) = part else {
        return None;
    };
    replayed_envelope(data, lane).map(|(tag, _, _)| scheme_of(Some(tag)))
}
