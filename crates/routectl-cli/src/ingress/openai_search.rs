//! A web search in the Chat format: the request member that asks for one, and
//! the sources a reply names in place of the search itself.

use routectl_core::tool_def::{CHAT_SEARCH_OPTION, chat_search_tool, is_hosted_search_tool};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, ContentPart, KnownContentPart,
    MessageContent, OpaqueSseEvent, ToolDef, UpstreamMeta,
};
use serde_json::{Map, Value};

/// The member of a message or a delta that names the sources of its text.
const ANNOTATIONS: &str = "annotations";

/// The canonical part that holds a search of a converted reply.
const SEARCH_PART: &str = "web_search_call";

/// Offer the hosted web search `web_search_options` asks for. The option stays
/// in `provider_extras` for a target that takes it as written.
///
/// Only where the client leaves the choice of a tool to the model: a choice
/// that demands a call, or lists the tools that may be called, means the
/// client's own tools, and a call the target runs itself would not meet it. A
/// client that declares a hosted search itself is offered that one.
pub(super) fn offer_search(req: &mut ChatRequest) {
    let is_auto = |choice: &Value| choice.is_null() || choice == "auto" || choice["type"] == "auto";
    let declares_one = |td: &ToolDef| matches!(td, ToolDef::Other(v) if is_hosted_search_tool(v));
    let extras = req.provider_extras.as_ref();
    let option = extras.and_then(|extras| extras.get(CHAT_SEARCH_OPTION)?.as_object());
    let Some(option) = option else {
        return;
    };
    if !req.tool_choice.as_ref().is_none_or(is_auto) || req.tools.iter().flatten().any(declares_one)
    {
        return;
    }
    let search = chat_search_tool(option);
    req.tools.get_or_insert_default().push(search);
}

fn is_converted(meta: Option<&UpstreamMeta>) -> bool {
    meta.is_some_and(UpstreamMeta::converted_search)
}

/// Take the searches off a reply the parser converted, leave its text as one,
/// and return its sources. Any other reply stays as it is.
pub(super) fn take_searches(resp: &mut ChatResponse) -> Option<Value> {
    if !is_converted(resp.upstream_meta.as_ref()) {
        return None;
    }
    let message = &mut resp.choices.first_mut()?.message;
    if let MessageContent::Parts(parts) = &mut message.content {
        let mut text: Option<String> = None;
        parts.retain(|part| match part {
            ContentPart::Known(KnownContentPart::Text { text: piece, .. }) => {
                text.get_or_insert_default().push_str(piece);
                false
            }
            ContentPart::Other { type_tag, .. } => type_tag != SEARCH_PART,
            ContentPart::Known(_) => true,
        });
        if parts.is_empty() {
            message.content = text.map_or(MessageContent::Null, MessageContent::Text);
        } else if let Some(text) = text {
            let joined = KnownContentPart::Text {
                text,
                citations: None,
                cache_control: None,
                extras: Map::new(),
            };
            parts.insert(0, ContentPart::Known(joined));
        }
    }
    message.extras.remove(ANNOTATIONS)
}

/// The sources of a streamed reply. They go out together: openai-python joins
/// the lists of two deltas by an `index` each entry must have, and the entries
/// of this member have none.
#[derive(Debug, Default)]
pub(super) struct HeldSources {
    /// An empty chunk of the reply to send them in.
    own: Option<ChatChunk>,
    sources: Vec<Value>,
}

impl HeldSources {
    /// Take the sources off a chunk of a reply the parser converted.
    pub(super) fn take_from(&mut self, chunk: &mut ChatChunk) {
        if !is_converted(chunk.upstream_meta.as_ref()) {
            return;
        }
        for event in std::mem::take(&mut chunk.opaque_events) {
            if let OpaqueSseEvent::KnownEventExtras { mut members, .. } = event
                && let Some(Value::Array(sources)) = members.remove(ANNOTATIONS)
            {
                self.sources.extend(sources);
            }
        }
        self.own.get_or_insert_with(|| ChatChunk {
            id: chunk.id.clone(),
            model: chunk.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta::default(),
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        });
    }

    /// The sources held, once, with the chunk to send them in.
    pub(super) fn release(&mut self) -> Option<(ChatChunk, Vec<Value>)> {
        let sources = std::mem::take(&mut self.sources);
        let own = self.own.take().filter(|_| !sources.is_empty())?;
        Some((own, sources))
    }
}

/// Whether a chunk of a converted reply holds nothing a Chat client reads: it
/// stood for a search, or for sources sent already.
pub(super) fn holds_nothing(chunk: &ChatChunk) -> bool {
    let is_bare = |choice: &ChunkChoice| {
        let ChunkDelta {
            role,
            content,
            refusal,
            reasoning,
            reasoning_details,
            tool_calls,
        } = &choice.delta;
        choice.finish_reason.is_none()
            && role.is_none()
            && content.is_none()
            && refusal.is_none()
            && reasoning.is_none()
            && reasoning_details.is_empty()
            && tool_calls.is_none()
    };
    is_converted(chunk.upstream_meta.as_ref())
        && chunk.usage.is_none()
        && chunk.choices.iter().all(is_bare)
}
