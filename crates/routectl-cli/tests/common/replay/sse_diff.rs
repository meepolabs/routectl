//! SSE event-sequence parser + comparator. Parses upstream-shape SSE
//! bytes into ordered [`SseEventCmp`] structs and asserts pairwise
//! equality between two streams.

use serde_json::Value;
use thiserror::Error;

use super::{DiffMessage, assert_json_equal_structural_verbose};

/// Error returned by [`parse_sse_events`]. Identifies the offending
/// event index so failures point at the bad frame.
#[derive(Debug, Error)]
pub enum ParseError {
    #[error("malformed sse stream: {0}")]
    Malformed(String),
    #[error("invalid sse data on event #{index}: {message}")]
    InvalidJson { index: usize, message: String },
}

/// One parsed SSE event: an optional `event:` name and the JSON-decoded
/// `data:` payload. `[DONE]` sentinels arrive with `event = None` and
/// `data_parsed = Value::String("[DONE]")`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEventCmp {
    pub event: Option<String>,
    pub data_parsed: Value,
}

/// Parse an SSE byte stream into ordered events. Handles single-line
/// data, multi-line `data:` continuations (joined with `\n` before
/// JSON-parse), `event:` named events, comment lines (`:` prefix),
/// the `[DONE]` sentinel, and trailing-newline tolerance.
pub fn parse_sse_events(raw: &[u8]) -> Result<Vec<SseEventCmp>, ParseError> {
    let s = std::str::from_utf8(raw)
        .map_err(|e| ParseError::Malformed(format!("non-utf8 byte at {}", e.valid_up_to())))?;

    // Normalize CRLF -> LF and trim trailing newlines (one or two).
    let s = s.replace("\r\n", "\n");
    let s = s.trim_end_matches('\n').to_string();

    let mut out = Vec::new();
    for raw_block in s.split("\n\n") {
        let block = raw_block.trim_matches('\n');
        if block.is_empty() {
            continue;
        }
        if let Some(ev) = parse_sse_block(block, out.len())? {
            out.push(ev);
        }
    }
    Ok(out)
}

/// Parse one SSE block (text between two `\n\n` separators) into a
/// single event. Returns `None` for blocks that carry only comments
/// or only an `event:` line with no data.
fn parse_sse_block(block: &str, event_index: usize) -> Result<Option<SseEventCmp>, ParseError> {
    let mut event_name: Option<String> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for line in block.split('\n') {
        if line.is_empty() {
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = Some(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
        // Other field types (id:, retry:) are ignored -- we only diff data.
    }
    if data_lines.is_empty() {
        return Ok(None);
    }
    let data_str = data_lines.join("\n");
    if data_str.trim() == "[DONE]" {
        return Ok(Some(SseEventCmp {
            event: None,
            data_parsed: Value::String("[DONE]".to_string()),
        }));
    }
    let parsed: Value = serde_json::from_str(&data_str).map_err(|e| ParseError::InvalidJson {
        index: event_index,
        message: e.to_string(),
    })?;
    Ok(Some(SseEventCmp {
        event: event_name,
        data_parsed: parsed,
    }))
}

/// Compare two SSE byte streams pairwise. Event names must match in
/// order; `data:` payloads are compared via [`assert_json_equal_structural_verbose`]
/// with no ignore paths. The diff message names the first mismatched
/// event index.
pub fn assert_sse_equal(actual: &[u8], expected: &[u8]) -> Result<(), DiffMessage> {
    let a = parse_sse_events(actual)
        .map_err(|e| DiffMessage(format!("actual stream parse error: {e}")))?;
    let e = parse_sse_events(expected)
        .map_err(|err| DiffMessage(format!("expected stream parse error: {err}")))?;
    if a.len() != e.len() {
        return Err(DiffMessage(format!(
            "sse event count mismatch: actual={}, expected={}",
            a.len(),
            e.len()
        )));
    }
    for (i, (av, ev)) in a.iter().zip(e.iter()).enumerate() {
        if av.event != ev.event {
            return Err(DiffMessage(format!(
                "sse event name mismatch at index {}: actual={:?}, expected={:?}",
                i, av.event, ev.event
            )));
        }
        if let Err(diff) =
            assert_json_equal_structural_verbose(&av.data_parsed, &ev.data_parsed, &[])
        {
            return Err(DiffMessage(format!(
                "sse data mismatch at index {i}: {diff}"
            )));
        }
    }
    Ok(())
}
