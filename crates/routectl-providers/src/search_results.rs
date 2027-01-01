//! Which of a client's `search_result` blocks go to Bedrock Converse as its own
//! `searchResult` block. The Converse egress and the router's repair of a
//! refused one both decide here, so neither can act on a block the other reads
//! differently.
//!
//! Converse refuses a request where a tool result holds a search result beside
//! any other part or reports an error, where a source or a title is empty, or
//! where some search results ask for citations and others do not. A tool result
//! that would break one of these goes out as it does without the block. A block
//! in a message has no other form Converse takes, so a complete one is always
//! converted.

use routectl_core::wire_check::EgressKind;
use routectl_core::{ChatRequest, ContentPart, KnownContentPart, MessageContent, Role};
use serde_json::{Map, Value};

use crate::hosted_search::is_own_block;
use crate::tool_result_blocks::carries_inline_media;

const SEARCH_RESULT: &str = "search_result";

/// The members of a complete search result that Converse has a slot for.
#[derive(Debug, Clone)]
pub struct SearchResult<'a> {
    pub source: &'a str,
    pub title: &'a str,
    pub texts: Vec<&'a str>,
    /// The client's `citations` value, unread.
    pub citations: Option<&'a Value>,
}

impl<'a> SearchResult<'a> {
    fn of_members(members: &'a Map<String, Value>) -> Option<Self> {
        let name = |key: &str| {
            let value = members.get(key)?.as_str()?;
            (!value.is_empty()).then_some(value)
        };
        let texts: Vec<&str> = members
            .get("content")?
            .as_array()?
            .iter()
            .map(text_of)
            .collect::<Option<_>>()?;
        (!texts.is_empty()).then_some(())?;
        Some(Self {
            source: name("source")?,
            title: name("title")?,
            texts,
            citations: members.get("citations"),
        })
    }

    fn of_part(part: &'a ContentPart) -> Option<Self> {
        Self::of_members(search_result_members(part)?)
    }

    /// Whether it asks for citations: only an explicit `true` does.
    fn cites(&self) -> bool {
        self.citations.and_then(|c| c.get("enabled")) == Some(&Value::Bool(true))
    }
}

fn text_of(element: &Value) -> Option<&str> {
    (element.get("type")?.as_str()? == "text").then_some(())?;
    element.get("text")?.as_str()
}

fn search_result_members(part: &ContentPart) -> Option<&Map<String, Value>> {
    match part {
        ContentPart::Other {
            type_tag, extras, ..
        } if type_tag == SEARCH_RESULT => Some(extras),
        _ => None,
    }
}

/// The members of a search result inside a tool result. One holding media bytes
/// is none: they would reach the model as text.
fn without_media(members: &Map<String, Value>) -> Option<&Map<String, Value>> {
    (!members.values().any(carries_inline_media)).then_some(members)
}

/// The decision for one request, taken block by block in the order the request
/// holds them. The first search result sent sets whether citations are on; a
/// tool result that differs keeps its other form. Taken in that order, the form
/// of an earlier tool result never changes as the history grows.
#[derive(Debug, Clone, Copy, Default)]
pub struct SearchResultForm {
    as_json: bool,
    cites: Option<bool>,
}

impl SearchResultForm {
    /// `as_json` keeps every tool result in its other form.
    pub const fn new(as_json: bool) -> Self {
        Self {
            as_json,
            cites: None,
        }
    }

    /// The search result a message block goes out as.
    pub fn of_message_block<'a>(&mut self, part: &'a ContentPart) -> Option<SearchResult<'a>> {
        let found = SearchResult::of_part(part)?;
        self.cites.get_or_insert(found.cites());
        Some(found)
    }

    /// The search results the tool result of a tool message goes out as.
    pub fn of_tool_message<'a>(
        &mut self,
        parts: &'a [ContentPart],
    ) -> Option<Vec<SearchResult<'a>>> {
        self.of_tool_result(
            parts
                .iter()
                .map(|part| SearchResult::of_members(without_media(search_result_members(part)?)?)),
        )
    }

    /// The search results a `tool_result` block with `content` goes out as.
    pub fn of_tool_result_block<'a>(
        &mut self,
        content: &'a Value,
        is_error: Option<bool>,
    ) -> Option<Vec<SearchResult<'a>>> {
        if is_error == Some(true) {
            return None;
        }
        let blocks = match content {
            Value::Array(blocks) => blocks.as_slice(),
            block => std::slice::from_ref(block),
        };
        self.of_tool_result(blocks.iter().map(|block| {
            let members = block.as_object()?;
            (members.get("type")?.as_str()? == SEARCH_RESULT).then_some(())?;
            SearchResult::of_members(without_media(members)?)
        }))
    }

    fn of_tool_result<'a>(
        &mut self,
        blocks: impl Iterator<Item = Option<SearchResult<'a>>>,
    ) -> Option<Vec<SearchResult<'a>>> {
        if self.as_json {
            return None;
        }
        let found: Vec<SearchResult<'a>> = blocks.collect::<Option<_>>()?;
        let cites = self.cites.unwrap_or(found.first()?.cites());
        if found.iter().any(|block| block.cites() != cites) {
            return None;
        }
        self.cites = Some(cites);
        Some(found)
    }
}

/// Whether the Converse body built from `req` holds search results in a tool
/// result, and sending those in their other form could make it one the target
/// takes. False for a request to any other egress, and for one with a search
/// result in a message, which has no other form.
pub fn converse_can_send_search_results_as_json(req: &ChatRequest) -> bool {
    let internal = &req.routectl_internal;
    if internal.egress != Some(EgressKind::BedrockConverse) {
        return false;
    }
    let mut form = SearchResultForm::new(internal.search_results_as_json);
    let mut is_sent = false;
    for message in req.messages.iter() {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        match message.role {
            Role::System => {}
            Role::Tool => is_sent |= form.of_tool_message(parts).is_some(),
            _ => {
                for part in parts.iter().filter(|part| !is_own_block(part)) {
                    if search_result_members(part).is_some() {
                        return false;
                    }
                    if let ContentPart::Known(KnownContentPart::ToolResult {
                        content,
                        is_error,
                        ..
                    }) = part
                    {
                        is_sent |= form.of_tool_result_block(content, *is_error).is_some();
                    }
                }
            }
        }
    }
    is_sent
}
