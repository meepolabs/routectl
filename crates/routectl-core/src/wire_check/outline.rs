//! An outline of a client's request: enough structure to write a synthetic
//! request of the same form, and none of its content.
//!
//! The text is built from an allowlist, never by redacting a copy. Every
//! word in it is a constant of this module, a number that counts something,
//! a size range, or the name of a top-level setting that passes the key rule
//! of the `path` module. A word of the body that names a role, a block kind
//! or a tool type appears only when a list in `words` holds it, and then the
//! list's own constant is written.
//!
//! In a line, `kind[...]` lists the blocks of a message or the elements of an
//! array, `(string)` names the JSON type of a content that is no list,
//! `{...}` names known members and `:kind` the `type` of a member's value.
//! `+2` counts members that are not listed, `x2` repeats what stands before
//! it, `~` precedes a size in bytes, and `other` is a word that is not listed.

mod layout;
mod shape;
mod words;

use std::fmt;

use serde_json::{Map, Value};

use super::lane::IngressDialect;

/// Largest client body [`outline`] reads, in bytes.
pub const MAX_OUTLINE_BODY_LEN: usize = 2 * 1024 * 1024;

/// Longest outline text, in bytes.
pub const MAX_OUTLINE_LEN: usize = 4096;

/// Most arrays and objects one inside the other that [`outline`] reads, the
/// body itself included. Below the parser's own recursion limit.
pub const MAX_OUTLINE_DEPTH: usize = 64;

/// Most JSON values in a body [`outline`] reads.
pub const MAX_OUTLINE_NODES: usize = 100_000;

/// Why a body has no outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutlineError {
    /// Longer than [`MAX_OUTLINE_BODY_LEN`].
    TooLarge,
    /// Not a JSON object, or JSON the parser refuses.
    NotJsonObject,
    /// Nested deeper than [`MAX_OUTLINE_DEPTH`].
    TooDeep,
    /// More values than [`MAX_OUTLINE_NODES`].
    TooManyNodes,
}

/// The outline of one request. Only [`outline`] makes one, so whatever holds
/// it holds no content of a request.
#[derive(Clone, PartialEq, Eq)]
pub struct RequestOutline {
    text: Box<str>,
}

impl RequestOutline {
    /// The text: ASCII, whole lines, at most [`MAX_OUTLINE_LEN`] bytes.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Bytes of the text.
    pub fn size(&self) -> usize {
        self.text.len()
    }
}

impl fmt::Debug for RequestOutline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestOutline").finish_non_exhaustive()
    }
}

/// The outline of `body`, a request a client sent in `dialect`.
///
/// Reads the body once and keeps nothing of it. No input makes it panic, and
/// a body it cannot read whole gives an error, never a partial text.
pub fn outline(body: &[u8], dialect: IngressDialect) -> Result<RequestOutline, OutlineError> {
    if body.len() > MAX_OUTLINE_BODY_LEN {
        return Err(OutlineError::TooLarge);
    }
    check_structure(body)?;
    let Ok(Value::Object(request)) = serde_json::from_slice(body) else {
        return Err(OutlineError::NotJsonObject);
    };
    check_members(&request)?;
    Ok(RequestOutline {
        text: layout::text_of(&request, body.len(), dialect).into_boxed_str(),
    })
}

/// Refuses a body over the depth or the node limit before it is parsed, so
/// that neither the parser nor the drop of its result meets one. Text that is
/// not JSON is counted the same way and left for the parser to refuse.
fn check_structure(body: &[u8]) -> Result<(), OutlineError> {
    let mut depth = 0_usize;
    let mut nodes = 1_usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut opened = false;
    for byte in body {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        if byte.is_ascii_whitespace() {
            continue;
        }
        let closes = matches!(byte, b']' | b'}');
        // A container that is not empty holds one value more than commas.
        if (opened && !closes) || *byte == b',' {
            nodes = nodes.saturating_add(1);
        }
        opened = matches!(byte, b'[' | b'{');
        if opened {
            depth = depth.saturating_add(1);
        } else if closes {
            depth = depth.saturating_sub(1);
        }
        in_string = *byte == b'"';
        if depth > MAX_OUTLINE_DEPTH {
            return Err(OutlineError::TooDeep);
        }
        if nodes > MAX_OUTLINE_NODES {
            return Err(OutlineError::TooManyNodes);
        }
    }
    Ok(())
}

/// Holds the parsed request, which is what gets walked, to the same limits
/// whatever features the JSON library is built with. Keeps its own stack, which
/// the node limit bounds.
fn check_members(request: &Map<String, Value>) -> Result<(), OutlineError> {
    let mut nodes = request.len().saturating_add(1);
    if nodes > MAX_OUTLINE_NODES {
        return Err(OutlineError::TooManyNodes);
    }
    let mut waiting: Vec<(&Value, usize)> = request.values().map(|value| (value, 2)).collect();
    while let Some((value, depth)) = waiting.pop() {
        let count = match value {
            Value::Array(items) => items.len(),
            Value::Object(members) => members.len(),
            _ => continue,
        };
        if depth > MAX_OUTLINE_DEPTH {
            return Err(OutlineError::TooDeep);
        }
        nodes = nodes.saturating_add(count);
        if nodes > MAX_OUTLINE_NODES {
            return Err(OutlineError::TooManyNodes);
        }
        let below = depth.saturating_add(1);
        match value {
            Value::Array(items) => waiting.extend(items.iter().map(|value| (value, below))),
            Value::Object(members) => {
                waiting.extend(members.values().map(|value| (value, below)));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-utils"))]
#[path = "outline_bodies_tests.rs"]
pub mod bodies;

#[cfg(any(test, feature = "test-utils"))]
#[path = "outline_planting_tests.rs"]
pub mod planting;

#[cfg(any(test, feature = "test-utils"))]
#[allow(clippy::panic, clippy::expect_used)]
#[path = "outline_reader_tests.rs"]
pub mod reader;

#[cfg(test)]
#[allow(clippy::panic, clippy::expect_used)]
#[path = "outline_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(clippy::panic, clippy::expect_used)]
#[path = "outline_privacy_tests.rs"]
mod privacy_tests;

#[cfg(test)]
#[allow(clippy::panic, clippy::expect_used)]
#[path = "outline_round_trip_tests.rs"]
mod round_trip_tests;
