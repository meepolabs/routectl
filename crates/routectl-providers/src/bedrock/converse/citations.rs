//! Converse citations -> the citations of a Claude text block, which is how
//! the canonical reply carries them, whole and streamed.

use serde_json::{Map, Value, json};

use routectl_core::wire_check::IngressDialect;
use routectl_core::{ChatChunk, OpaqueSseEvent, RequestObservation, UpstreamMeta};

use super::response_types::ConverseCitationsContent;
use crate::anthropic_api::sse_opaque::{
    MAX_OPAQUE_BYTES_PER_BLOCK, MAX_TOTAL_OPAQUE_BYTES_PER_STREAM,
};
use crate::translation_drop_metrics::{ObservationScope, record_translation_drop};

/// How one kind of Converse location reads as a Claude citation: each pair is
/// the member at Converse and its name at Claude.
struct LocationKind {
    converse: &'static str,
    claude: &'static str,
    positions: [(&'static str, &'static str); 3],
    title: &'static str,
    names_source: bool,
}

/// The kinds a Claude citation can hold whole. `web` is not one: Claude's web
/// citation requires an `encrypted_index`, which Converse does not send.
const LOCATION_KINDS: &[LocationKind] = &[
    LocationKind {
        converse: "searchResultLocation",
        claude: "search_result_location",
        positions: [
            ("searchResultIndex", "search_result_index"),
            ("start", "start_block_index"),
            ("end", "end_block_index"),
        ],
        title: "title",
        names_source: true,
    },
    of_document(
        "documentChar",
        "char_location",
        "start_char_index",
        "end_char_index",
    ),
    of_document(
        "documentPage",
        "page_location",
        "start_page_number",
        "end_page_number",
    ),
    of_document(
        "documentChunk",
        "content_block_location",
        "start_block_index",
        "end_block_index",
    ),
];

const fn of_document(
    converse: &'static str,
    claude: &'static str,
    start: &'static str,
    end: &'static str,
) -> LocationKind {
    LocationKind {
        converse,
        claude,
        positions: [
            ("documentIndex", "document_index"),
            ("start", start),
            ("end", end),
        ],
        title: "document_title",
        names_source: false,
    }
}

/// `citation` as Claude writes it, or `None` when its kind has no Claude form,
/// a member Claude requires is missing, or a position is not an integer of 0 or
/// more, which is all Converse documents about one.
fn claude_citation(citation: &Value) -> Option<Value> {
    let location = citation.get("location")?;
    let (kind, at) = LOCATION_KINDS
        .iter()
        .find_map(|kind| Some((kind, location.get(kind.converse)?)))?;
    let mut members = Map::new();
    members.insert("type".to_owned(), json!(kind.claude));
    members.insert("cited_text".to_owned(), json!(cited_text(citation)?));
    for (from, to) in kind.positions {
        let position = at.get(from).filter(|value| value.is_u64())?;
        members.insert(to.to_owned(), position.clone());
    }
    let title = citation.get("title").and_then(Value::as_str);
    members.insert(kind.title.to_owned(), json!(title));
    if kind.names_source {
        let source = citation.get("source").and_then(Value::as_str)?;
        members.insert("source".to_owned(), json!(source));
    } else {
        members.insert("file_id".to_owned(), Value::Null);
    }
    Some(Value::Object(members))
}

fn cited_text(citation: &Value) -> Option<String> {
    let pieces = citation.get("sourceContent")?.as_array()?;
    let text = joined_text(pieces);
    (!text.is_empty()).then_some(text)
}

fn joined_text(pieces: &[Value]) -> String {
    pieces
        .iter()
        .filter_map(|piece| piece.get("text")?.as_str())
        .collect()
}

/// The text of a whole cited block, its citations when `keeps_citations`, and
/// how many were left out. A citation on no text is left out.
pub(super) fn read_block(
    block: &ConverseCitationsContent,
    keeps_citations: bool,
) -> (String, Option<Value>, usize) {
    let text = joined_text(block.content.as_deref().unwrap_or_default());
    let citations = block.citations.as_deref().unwrap_or_default();
    let kept: Vec<Value> = if keeps_citations && !text.is_empty() {
        citations.iter().filter_map(claude_citation).collect()
    } else {
        Vec::new()
    };
    let lost = citations.len() - kept.len();
    (text, (!kept.is_empty()).then_some(Value::Array(kept)), lost)
}

/// One streamed text block. A Messages client gets its opening with its first
/// text, so a block that never has text is never opened.
#[derive(Debug, Default, Clone)]
pub(super) struct StreamedText {
    is_open: bool,
    /// Citations that arrived before any text.
    waiting: Vec<Value>,
    waiting_bytes: usize,
}

impl StreamedText {
    /// Open the block for the text that starts it; the events that go out
    /// ahead of that text.
    pub(super) fn open(&mut self, index: u32) -> Vec<OpaqueSseEvent> {
        if std::mem::replace(&mut self.is_open, true) {
            return Vec::new();
        }
        let mut members = Map::from_iter([("type".to_owned(), json!("text"))]);
        if !self.waiting.is_empty() {
            members.insert("citations".to_owned(), json!([]));
        }
        let start = OpaqueSseEvent::KnownEventExtras {
            event_type: "content_block_start".to_owned(),
            upstream_index: Some(index),
            members,
        };
        let waiting = std::mem::take(&mut self.waiting);
        std::iter::once(start)
            .chain(waiting.into_iter().map(|c| citations_delta(index, c)))
            .collect()
    }

    /// Take in a citation of the block: `Ok` with the event to send now, if
    /// the block is open, and `Err` when it is left out: Claude has no form for
    /// it, or it would wait past the size a block or the reply may hold.
    /// `reply_bytes` is the size of all that ever waited in the reply.
    pub(super) fn cite(
        &mut self,
        index: u32,
        citation: &Value,
        reply_bytes: &mut usize,
    ) -> Result<Option<OpaqueSseEvent>, ()> {
        let citation = claude_citation(citation).ok_or(())?;
        if self.is_open {
            return Ok(Some(citations_delta(index, citation)));
        }
        let bytes = citation.to_string().len();
        let in_block = self.waiting_bytes.saturating_add(bytes);
        let in_reply = reply_bytes.saturating_add(bytes);
        if in_block > MAX_OPAQUE_BYTES_PER_BLOCK || in_reply > MAX_TOTAL_OPAQUE_BYTES_PER_STREAM {
            return Err(());
        }
        self.waiting_bytes = in_block;
        *reply_bytes = in_reply;
        self.waiting.push(citation);
        Ok(None)
    }

    /// How many citations still wait for text.
    pub(super) const fn waiting(&self) -> usize {
        self.waiting.len()
    }
}

fn citations_delta(index: u32, citation: Value) -> OpaqueSseEvent {
    OpaqueSseEvent::UnknownBlockDelta {
        upstream_index: index,
        delta: json!({"type": "citations_delta", "citation": citation}),
    }
}

/// `chunk` with `events`, stamped so that a Messages render sends them.
pub(super) fn carrying(mut chunk: ChatChunk, events: Vec<OpaqueSseEvent>) -> ChatChunk {
    if !events.is_empty() {
        chunk.opaque_events = events;
        chunk.upstream_meta =
            Some(UpstreamMeta::default().with_wire_dialect(IngressDialect::Anthropic));
    }
    chunk
}

/// Count, once per reply, the citations the client is not sent. A background
/// probe has no client, so its reply counts and logs none.
/// TRANSLATION-DROP: lane=bedrock-converse class=citation_unrepresentable test=citations_a_client_is_not_sent_count_once_a_reply
pub(super) fn count_lost(
    provider_id: &str,
    lost: usize,
    is_background_probe: bool,
    observation: Option<&RequestObservation>,
) {
    if lost == 0 || is_background_probe {
        return;
    }
    tracing::debug!(
        provider = provider_id,
        citations = lost,
        "bedrock-converse: dropping citations the client dialect cannot carry"
    );
    let _observation = ObservationScope::enter_slot(observation);
    record_translation_drop(super::LANE, "citation_unrepresentable");
}

#[cfg(test)]
#[path = "citations_tests.rs"]
mod tests;
