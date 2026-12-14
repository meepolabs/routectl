//! Canonical `Document` part -> Responses `input_file`, one policy for the
//! user turn and the tool output.
//!
//! Per source kind:
//!
//! - `base64`: `file_data` is `data:<media_type>;base64,<data>`.
//! - `text`: the text is base64-encoded into a `data:text/plain;base64,...`
//!   `file_data`, so the title still rides as the `filename`.
//! - `content`: the text blocks, joined by newlines, ship the same way as a
//!   `text` source. A non-text inner block drops, counted once per request.
//! - `url`: `file_url`. The upstream accepts it; whether the model reads a
//!   document named this way is unverified.
//! - any other kind drops, counted once per request.
//!
//! The `title` rides as the `filename`. An untitled inline document gets a
//! fixed name from its media type, never client data. A citations request
//! has no Responses member and drops, counted once per request; so does the
//! `context` member, as a foreign-dialect carried member, upstream of here.
//!
//! An absent or empty `data` or `url` forwards and the upstream decides; a
//! non-string one fails the request, as for an image source.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use routectl_core::{Error, RefusalReason, Result, sanitize_for_log};
use serde_json::Value;

use super::super::AuthKind;
use super::super::types::ResponsesContentItem;
use super::{FileCarrier, PartLocation, ResponsesDropTally, refuses_url_only_file, string_slot};

/// The members of a canonical `Document` part this translation reads.
pub(super) struct DocumentPart<'a> {
    pub(super) source: &'a Value,
    pub(super) title: Option<&'a str>,
    pub(super) citations: Option<&'a Value>,
}

/// A user-turn `Document` as an `input_file` item, or `None` when its source
/// kind has no Responses carrier. On Bedrock Mantle a `url` source fails the
/// request: that lane forwards no client-supplied file url.
pub(super) fn user_document_item(
    id: &str,
    auth_kind: AuthKind,
    doc: &DocumentPart<'_>,
    tally: &mut ResponsesDropTally,
) -> Result<Option<ResponsesContentItem>> {
    let Some(carrier) = document_file(id, doc, PartLocation::UserMessage, tally)? else {
        return Ok(None);
    };
    if refuses_url_only_file(auth_kind, &carrier) {
        return Err(Error::normalize_request(
            id,
            "document content part on a user message has a url source, which \
             bedrock-mantle does not forward: send a base64 or text source",
            RefusalReason::Unrepresentable,
        ));
    }
    Ok(Some(ResponsesContentItem::InputFile {
        file_data: carrier.file_data,
        file_id: carrier.file_id,
        file_url: carrier.file_url,
        filename: carrier.filename,
    }))
}

/// The `input_file` carrier fields for `doc`, or `None` when its source kind
/// has no carrier.
pub(super) fn document_file(
    id: &str,
    doc: &DocumentPart<'_>,
    at: PartLocation,
    tally: &mut ResponsesDropTally,
) -> Result<Option<FileCarrier>> {
    let source = doc.source;
    let kind = source.get("type").and_then(Value::as_str).unwrap_or("");
    let carrier = match kind {
        "base64" => {
            let media_type = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or(PDF);
            let data = string_slot(id, source, "data", at, DOCUMENT)?;
            inline_file(format!("data:{media_type};base64,{data}"), media_type, doc)
        }
        "text" => {
            let text = string_slot(id, source, "data", at, DOCUMENT)?;
            plain_text_file(&text, doc)
        }
        "content" => {
            let text = content_source_text(id, source, at, tally)?;
            plain_text_file(&text, doc)
        }
        "url" => {
            let url = string_slot(id, source, "url", at, DOCUMENT)?;
            FileCarrier {
                file_data: None,
                file_id: None,
                file_url: Some(url).filter(|u| !u.is_empty()),
                filename: doc.title.map(str::to_owned),
            }
        }
        // TRANSLATION-DROP: lane=openai-responses class=document_source_unrepresentable test=document_with_an_unknown_source_kind_drops_from_the_wire_and_counts
        other => {
            tracing::warn!(
                provider = id,
                source_kind = %sanitize_for_log(other),
                "dropping document part with unknown source kind on Responses egress"
            );
            tally.record_document_source_kind();
            return Ok(None);
        }
    };
    drop_citations(id, doc.citations, tally);
    Ok(Some(carrier))
}

const DOCUMENT: &str = "document";
const PDF: &str = "application/pdf";
const PLAIN_TEXT: &str = "text/plain";

const PLAIN_TEXT_DATA_PREFIX: &str = "data:text/plain;base64,";

fn plain_text_file(text: &str, doc: &DocumentPart<'_>) -> FileCarrier {
    inline_file(plain_text_data_uri(text), PLAIN_TEXT, doc)
}

/// Encodes straight into the final buffer: a document can be large, and a
/// separate encoded string would be a second full-size copy.
fn plain_text_data_uri(text: &str) -> String {
    let encoded = base64::encoded_len(text.len(), true).unwrap_or(0);
    let mut uri = String::with_capacity(PLAIN_TEXT_DATA_PREFIX.len() + encoded);
    uri.push_str(PLAIN_TEXT_DATA_PREFIX);
    B64.encode_string(text.as_bytes(), &mut uri);
    uri
}

fn inline_file(file_data: String, media_type: &str, doc: &DocumentPart<'_>) -> FileCarrier {
    let filename = doc
        .title
        .filter(|t| !t.is_empty())
        .map_or_else(|| untitled_filename(media_type), str::to_owned);
    FileCarrier {
        file_data: Some(file_data),
        file_id: None,
        file_url: None,
        filename: Some(filename),
    }
}

/// A fixed name for an untitled inline document. Public reports say
/// api.openai.com refuses an `input_file` with `file_data` and no `filename`.
fn untitled_filename(media_type: &str) -> String {
    let essence = media_type.split(';').next().unwrap_or("").trim();
    let extension = if essence.eq_ignore_ascii_case(PDF) {
        Some("pdf")
    } else if essence.eq_ignore_ascii_case(PLAIN_TEXT) {
        Some("txt")
    } else {
        None
    };
    extension.map_or_else(|| "document".to_owned(), |ext| format!("document.{ext}"))
}

/// The text of a `content` source: a string as written, or the text blocks
/// of an array joined by newlines. An absent or null `content` is empty.
fn content_source_text(
    id: &str,
    source: &Value,
    at: PartLocation,
    tally: &mut ResponsesDropTally,
) -> Result<String> {
    match source.get("content") {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Array(blocks)) => Ok(joined_text_blocks(id, blocks, tally)),
        Some(_) => Err(Error::normalize_request(
            id,
            format!(
                "document content part {} has a `content` source that is neither \
                 a string nor an array",
                at.label()
            ),
            RefusalReason::Unrepresentable,
        )),
    }
}

fn joined_text_blocks(id: &str, blocks: &[Value], tally: &mut ResponsesDropTally) -> String {
    let mut texts: Vec<&str> = Vec::with_capacity(blocks.len());
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str);
        let text = block.get("text").and_then(Value::as_str);
        match (kind, text) {
            (Some("text"), Some(text)) => texts.push(text),
            // TRANSLATION-DROP: lane=openai-responses class=document_content_block_unsupported test=a_content_source_drops_its_non_text_blocks_and_counts_once
            (other, _) => {
                tracing::warn!(
                    provider = id,
                    block_type = %sanitize_for_log(other.unwrap_or("")),
                    "dropping non-text block inside a document on Responses egress"
                );
                tally.record_document_content_block();
            }
        }
    }
    texts.join("\n")
}

/// Count a citations request, which no Responses member carries. An absent,
/// null or `{"enabled": false}` value requests none, so nothing is lost.
fn drop_citations(id: &str, citations: Option<&Value>, tally: &mut ResponsesDropTally) {
    let requested = citations
        .is_some_and(|c| !c.is_null() && c.get("enabled").and_then(Value::as_bool) != Some(false));
    // TRANSLATION-DROP: lane=openai-responses class=document_citations_unsupported test=document_citations_request_drops_and_counts_once
    if requested {
        tracing::debug!(
            provider = id,
            "dropping document citations request on Responses egress"
        );
        tally.record_document_citations();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_text_data_uri_is_the_encoded_text_in_one_exact_buffer() {
        let rows = [
            (
                "text",
                "codes: OTTER-17",
                "data:text/plain;base64,Y29kZXM6IE9UVEVSLTE3",
            ),
            (
                "joined content",
                "alpha\nbeta",
                "data:text/plain;base64,YWxwaGEKYmV0YQ==",
            ),
            ("empty", "", "data:text/plain;base64,"),
            ("non-ascii", "caf\u{e9}", "data:text/plain;base64,Y2Fmw6k="),
        ];
        for (row, text, expected) in rows {
            // Act
            let uri = plain_text_data_uri(text);

            // Assert
            assert_eq!(uri, expected, "{row}");
            assert_eq!(
                uri.capacity(),
                uri.len(),
                "{row}: one buffer, sized exactly"
            );
        }
    }
}
