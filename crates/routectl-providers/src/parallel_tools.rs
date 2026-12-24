//! What a request says about parallel tool calls, read from either form a
//! client writes it in: the top-level `parallel_tool_calls` of the Chat and
//! Responses formats, which rides `provider_extras`, or the
//! `disable_parallel_tool_use` member of an Anthropic `tool_choice`.
//!
//! Every answer is "may the model call several tools in one reply":
//! `Some(false)` is one call only, `Some(true)` is several allowed, `None`
//! is no choice. A value that is not a boolean is no choice.

use serde_json::Value;

#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
use routectl_core::ChatRequest;
#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
use routectl_core::wire_check::EditKind;
#[cfg(any(feature = "openai-compat", feature = "gemini", feature = "bedrock"))]
use routectl_core::wire_check::EditSite;

/// The top-level key of the Chat and Responses formats.
pub const PARALLEL_TOOL_CALLS_KEY: &str = "parallel_tool_calls";

/// The choice `extras` carries under [`PARALLEL_TOOL_CALLS_KEY`].
pub fn carried_choice(extras: Option<&Value>) -> Option<bool> {
    extras?.get(PARALLEL_TOOL_CALLS_KEY)?.as_bool()
}

/// The choice an Anthropic-shape `tool_choice` carries.
#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
fn tool_choice_choice(req: &ChatRequest) -> Option<bool> {
    let disabled = req
        .tool_choice
        .as_ref()?
        .get("disable_parallel_tool_use")?
        .as_bool()?;
    Some(!disabled)
}

/// Whether `req` allows several tool calls in one reply.
///
/// An operator's `payload_extras` value still on the request wins, as it
/// does for every other extras key. Otherwise one call only wins when the
/// request holds both forms and they disagree: a client that allows several
/// calls also handles one, never the reverse, and the Anthropic egress
/// resolves the pair the same way.
#[cfg(any(
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
pub fn parallel_calls_allowed(req: &ChatRequest) -> Option<bool> {
    let carried = carried_choice(req.provider_extras.as_ref());
    let operator = carried_choice(req.routectl_internal.operator_payload_extras.as_deref());
    if operator.is_some() && operator == carried {
        return operator;
    }
    match (carried, tool_choice_choice(req)) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (carried, in_tool_choice) => carried.or(in_tool_choice),
    }
}

/// The edit that writing `sent` under [`PARALLEL_TOOL_CALLS_KEY`] makes to
/// the request, or `None` when the request already carried that value there.
#[cfg(any(feature = "openai-compat", feature = "openai-responses"))]
pub fn written_edit(req: &ChatRequest, sent: bool) -> Option<EditKind> {
    let carried = req
        .provider_extras
        .as_ref()
        .and_then(|extras| extras.get(PARALLEL_TOOL_CALLS_KEY));
    match carried {
        None => Some(EditKind::Add),
        Some(value) if value.as_bool() == Some(sent) => None,
        Some(_) => Some(EditKind::Rewrite),
    }
}

/// Take [`PARALLEL_TOOL_CALLS_KEY`] off `foreign_keys` when it holds a
/// choice: the egress reads it, so it is no unknown extra of another
/// format. A value that is no choice stays foreign.
#[cfg(any(feature = "openai-compat", feature = "gemini", feature = "bedrock"))]
pub fn claim_foreign_key(req: &ChatRequest, foreign_keys: &mut Vec<&str>) {
    if carried_choice(req.provider_extras.as_ref()).is_some() {
        foreign_keys.retain(|key| *key != PARALLEL_TOOL_CALLS_KEY);
    }
}

/// Account for the choice on an egress that does not carry it, and return
/// true when the request loses it: one call only was asked for and a tool is
/// `callable`. `fields` is the object the egress merges extras into; a key
/// still there shipped as an ordinary extra, so it is neither declared nor
/// lost.
#[cfg(any(feature = "gemini", feature = "bedrock"))]
pub fn account_uncarried_choice(req: &ChatRequest, fields: Option<&Value>, callable: bool) -> bool {
    declare_choice_removed(req, fields);
    callable && !holds_key(fields) && parallel_calls_allowed(req) == Some(false)
}

#[cfg(any(feature = "openai-compat", feature = "gemini", feature = "bedrock"))]
fn holds_key(fields: Option<&Value>) -> bool {
    fields.is_some_and(|fields| fields.get(PARALLEL_TOOL_CALLS_KEY).is_some())
}

/// Declare each form of the choice the finished `fields` do not hold removed.
#[cfg(any(feature = "openai-compat", feature = "gemini", feature = "bedrock"))]
pub fn declare_choice_removed(req: &ChatRequest, fields: Option<&Value>) {
    let Some(tap) = crate::wire_declare::tap(req) else {
        return;
    };
    let forms = [
        (
            carried_choice(req.provider_extras.as_ref()).filter(|_| !holds_key(fields)),
            "/parallel_tool_calls",
        ),
        (
            tool_choice_choice(req),
            "/tool_choice/disable_parallel_tool_use",
        ),
    ];
    for (_, path) in forms.into_iter().filter(|(choice, _)| choice.is_some()) {
        crate::wire_declare::declare(
            tap,
            EditSite::ParallelToolCallsProjection,
            path,
            EditKind::Remove,
        );
    }
}

#[cfg(all(
    test,
    feature = "openai-compat",
    feature = "openai-responses",
    feature = "gemini",
    feature = "bedrock"
))]
#[path = "parallel_tools_tests.rs"]
mod tests;
