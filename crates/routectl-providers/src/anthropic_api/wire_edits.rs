//! Reports what the Anthropic-shaped egresses (anthropic-api and Bedrock
//! Invoke) change in a request body, as content-free declared edits on the
//! attempt's wire tap.
//!
//! Every helper is a no-op without a tap, and the cloak snapshots are taken
//! only when one is present, so an untapped request pays nothing. Pointers
//! name the location in the body the site operates on.

use std::borrow::Cow;
use std::collections::HashMap;

use serde_json::Value;

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, WireTap};
use routectl_core::{
    ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, Role, SystemContent,
};

use super::messages::{SystemTurnPolicy, WireOrigins};

pub use crate::wire_declare::tap as tap_of;

/// Declare one request-body edit when a tap is present; see
/// [`crate::wire_declare::declare`] for how a refused pattern is handled.
pub fn declare(
    tap: Option<&WireTap>,
    site: EditSite,
    path: impl Into<Cow<'static, str>>,
    kind: EditKind,
) {
    if let Some(tap) = tap {
        crate::wire_declare::declare(tap, site, path, kind);
    }
}

/// Declare a Rewrite at `path` that explains only a change of a scalar
/// client value there, so it can name a container such as `/system`
/// without hiding anything nested under it.
pub fn declare_scalar_rewrite(tap: Option<&WireTap>, site: EditSite, path: &'static str) {
    let Some(tap) = tap else {
        return;
    };
    match DeclaredEdit::scalar_rewrite(site, path) {
        Ok(edit) => tap.declare(edit),
        Err(e) => tracing::debug!(
            site = site.label(),
            error = %e,
            "wire-check edit declaration refused"
        ),
    }
}

/// Declare element `from` of the client's array at `array` sent as element
/// `to`.
fn declare_element_move(
    tap: Option<&WireTap>,
    site: EditSite,
    array: &str,
    from: usize,
    to: usize,
) {
    let Some(tap) = tap else {
        return;
    };
    match DeclaredEdit::relocate_element(site, array, from, to) {
        Ok(edit) => tap.declare(edit),
        Err(e) => tracing::debug!(
            site = site.label(),
            error = %e,
            "wire-check edit declaration refused"
        ),
    }
}

/// Declare the removal of each top-level key in `keys`.
pub fn declare_removed_keys(tap: Option<&WireTap>, site: EditSite, keys: &[&'static str]) {
    for key in keys {
        declare(tap, site, format!("/{key}"), EditKind::Remove);
    }
}

/// Declare the client's `stream` flag removed from the body.
pub fn declare_stream_strip(tap: Option<&WireTap>, client: Option<bool>) {
    if client.is_some() {
        declare(tap, EditSite::StreamStrip, "/stream", EditKind::Remove);
    }
}

/// Declare `output_config.effort` added, removed or rewritten relative to
/// the `output_config` the client sent through the forward-compat extras.
pub fn declare_effort_edits(tap: Option<&WireTap>, req: &ChatRequest, body: &Value) {
    if tap.is_none() {
        return;
    }
    let client_config = req
        .provider_extras
        .as_ref()
        .and_then(|extras| extras.get("output_config"))
        .and_then(Value::as_object);
    let sent_config = body.get("output_config").and_then(Value::as_object);
    let client_effort = client_config.and_then(|config| config.get("effort"));
    let sent_effort = sent_config.and_then(|config| config.get("effort"));
    let (path, kind) = match (client_effort, sent_effort) {
        (None, Some(_)) if client_config.is_none() => ("/output_config", EditKind::Add),
        (None, Some(_)) => ("/output_config/effort", EditKind::Add),
        (Some(_), None) if sent_config.is_none() => ("/output_config", EditKind::Remove),
        (Some(_), None) => ("/output_config/effort", EditKind::Remove),
        (Some(a), Some(b)) if a != b => ("/output_config/effort", EditKind::Rewrite),
        _ => return,
    };
    declare(tap, EditSite::EffortInjection, path, kind);
}

/// Declare each block of canonical message `message` that `is_stripped`
/// removes as an unsigned thinking block.
pub fn declare_unsigned_thinking_strip(
    tap: Option<&WireTap>,
    message: usize,
    parts: &[ContentPart],
    is_stripped: fn(&ContentPart) -> bool,
) {
    if tap.is_none() {
        return;
    }
    for (block, _) in parts.iter().enumerate().filter(|(_, p)| is_stripped(p)) {
        declare(
            tap,
            EditSite::SignatureStrip,
            format!("/messages/{message}/content/{block}"),
            EditKind::Remove,
        );
    }
}

/// Declare where the thinking-mode sampling clamp moved the client's
/// `temperature` / `top_p` off the values the client sent. The clamp only
/// rewrites or removes a key the client sent, never adds one.
pub fn declare_sampling_clamp(
    tap: Option<&WireTap>,
    req: &ChatRequest,
    temperature: Option<f64>,
    top_p: Option<f64>,
) {
    for (key, client, sent) in [
        ("/temperature", req.temperature, temperature),
        ("/top_p", req.top_p, top_p),
    ] {
        let kind = match (client, sent) {
            (Some(_), None) => EditKind::Remove,
            (Some(a), Some(b)) if a != b => EditKind::Rewrite,
            _ => continue,
        };
        declare(tap, EditSite::ThinkingSamplingClamp, key, kind);
    }
}

/// Declare each `tool_use` id and `tool_result` `tool_use_id` the wire
/// charset forces a rewrite of, at its canonical message and block index --
/// the client's own indices on the Anthropic ingress, the one lane whose diff
/// reads them. Both ids are rewritten on every turn translated part by part:
/// user, assistant and unrecognized-role turns, and every system turn
/// `system_turns` does not lift and that the walk did not leave to the lift
/// (`lifted_later`): a lifted system turn carries text alone. Chat-shaped
/// `tool_calls` and tool turns reach this egress only from a translating
/// ingress, where no path is compared. The ids are re-sanitized
/// to learn whether any changes; the walk runs only with a tap.
pub(super) fn declare_tool_id_sanitize(
    tap: Option<&WireTap>,
    messages: &[Message],
    system_turns: SystemTurnPolicy,
    lifted_later: &[usize],
) {
    if tap.is_none() {
        return;
    }
    for (index, msg) in messages.iter().enumerate() {
        let MessageContent::Parts(parts) = &msg.content else {
            continue;
        };
        let is_translated = match msg.role {
            Role::Tool => false,
            Role::System => !system_turns.lifts(index) && !lifted_later.contains(&index),
            Role::User | Role::Assistant | Role::Other(_) => true,
        };
        if !is_translated {
            continue;
        }
        for (block, part) in parts.iter().enumerate() {
            let (id, field) = match part {
                ContentPart::Known(KnownContentPart::ToolUse { id, .. }) => (id, "id"),
                ContentPart::Known(KnownContentPart::ToolResult { tool_use_id, .. }) => {
                    (tool_use_id, "tool_use_id")
                }
                _ => continue,
            };
            if matches!(crate::tool_id::sanitize_tool_id(id), Cow::Owned(_)) {
                declare(
                    tap,
                    EditSite::ToolIdSanitize,
                    format!("/messages/{index}/content/{block}/{field}"),
                    EditKind::Rewrite,
                );
            }
        }
    }
}

/// Declare what the legacy lift does to the client's `Role::System` turns,
/// each at its canonical index (the client's own on the Anthropic ingress,
/// the one lane whose diff reads them), and `lifted_block`, the index of the
/// block the lifted text was appended as after a client `system` array.
/// Lifted text that replaces an absent `system` names no element, so that
/// change still surfaces, unless the cloak then puts its line ahead of it (see
/// [`declare_cloak_identity_line`]). With `into_string`, the lift turned the client's
/// `system` string into an array led by that string; the shape change is
/// declared only when every lifted turn's text landed in it.
///
/// A turn with no text is removed as `DialectFieldStrip`. A turn whose every
/// non-blank part is plain text is removed as `SystemMessageLift`: all of it
/// is in `system`. Its carried members are declared and counted at their
/// own paths elsewhere. A turn with a non-text part, a text part carrying a
/// cache marker or citations the flat lift cannot keep, or a billing block
/// gets no whole-turn edit, so the diff still reports it.
pub(super) fn declare_system_turn_lift<'m>(
    tap: Option<&WireTap>,
    turns: impl Iterator<Item = (usize, &'m Message)>,
    lifted_block: Option<usize>,
    into_string: bool,
) {
    let Some(tap) = tap else {
        return;
    };
    let mut all_carried = true;
    for (index, msg) in turns {
        if !matches!(msg.role, Role::System) {
            continue;
        }
        let Some(site) = lifted_turn_site(&msg.content) else {
            all_carried = false;
            continue;
        };
        declare(
            Some(tap),
            site,
            format!("/messages/{index}"),
            EditKind::Remove,
        );
    }
    // The client's string leads the array the lift builds, so only the
    // container's shape changed when every turn's text is in it.
    if into_string && all_carried {
        declare_scalar_rewrite(Some(tap), EditSite::SystemMessageLift, "/system");
    }
    if let Some(block) = lifted_block {
        declare(
            Some(tap),
            EditSite::SystemMessageLift,
            format!("/system/{block}"),
            EditKind::Add,
        );
    }
}

/// The whole-turn site for a lifted system turn's content, or `None` when
/// the lift cannot carry all of it into `system`.
fn lifted_turn_site(content: &MessageContent) -> Option<EditSite> {
    let texts: Vec<&str> = match content {
        MessageContent::Null => Vec::new(),
        MessageContent::Text(text) => vec![text.as_str()],
        MessageContent::Parts(parts) => {
            let mut texts = Vec::with_capacity(parts.len());
            for part in parts {
                let ContentPart::Known(KnownContentPart::Text {
                    text,
                    citations: None,
                    cache_control: None,
                    ..
                }) = part
                else {
                    return None;
                };
                texts.push(text.as_str());
            }
            texts
        }
    };
    let mut kept = texts.into_iter().filter(|text| !text.trim().is_empty());
    let Some(first) = kept.next() else {
        return Some(EditSite::DialectFieldStrip);
    };
    let carries_billing = std::iter::once(first)
        .chain(kept)
        .any(crate::system_filter::is_billing_attribution_block);
    (!carries_billing).then_some(EditSite::SystemMessageLift)
}

/// Declare each `additionalProperties: false` the output-schema repair
/// injected, at its exact pointer: property names masked, schema keywords
/// and indices verbatim, so a key added anywhere else in the schema stays a
/// finding.
pub fn declare_schema_injections(
    tap: Option<&WireTap>,
    repair: &super::output_schema::AdditionalPropertiesRepair,
) {
    if tap.is_none() {
        return;
    }
    for pointer in repair.injected_pointers() {
        declare(
            tap,
            EditSite::RequiredFieldDefault,
            pointer.to_owned(),
            EditKind::Add,
        );
    }
}

/// Declare each client `system` block the always-on billing strip withheld.
/// A `system` string that was wholly the billing block names the whole
/// field, which the register refuses as a blanket, so it stays a finding.
pub fn declare_canonical_billing_strip(tap: Option<&WireTap>, system: &SystemContent) {
    let SystemContent::Blocks(blocks) = system else {
        return;
    };
    for (index, block) in blocks.iter().enumerate() {
        if crate::system_filter::is_billing_attribution_block(&block.text) {
            declare(
                tap,
                EditSite::ClientFingerprintStrip,
                format!("/system/{index}"),
                EditKind::Remove,
            );
        }
    }
}

/// Body facts the cloak transforms change, captured before they run so each
/// one's edit can be declared after it. Taken only when a tap is present.
pub(super) struct CloakView {
    system_blocks: Option<usize>,
    system_text: Option<String>,
    billing_blocks: Vec<usize>,
    system_turns: Vec<usize>,
    user_id: UserIdState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UserIdState {
    NoMetadata,
    Absent,
    Empty,
    Set,
}

impl CloakView {
    /// `client_system_blocks` is the length of the client's own `system`
    /// array, which can exceed the body's when an earlier pass dropped a
    /// block from it.
    pub(super) fn capture(
        tap: Option<&WireTap>,
        body: &Value,
        client_system_blocks: Option<usize>,
    ) -> Option<Self> {
        tap?;
        let system = body.get("system").and_then(Value::as_array);
        let messages = body.get("messages").and_then(Value::as_array);
        let roles: Vec<Option<&str>> = messages
            .into_iter()
            .flatten()
            .map(|m| m.get("role").and_then(Value::as_str))
            .collect();
        Some(Self {
            system_blocks: system.map(Vec::len).max(client_system_blocks),
            system_text: body
                .get("system")
                .and_then(Value::as_str)
                .map(str::to_owned),
            billing_blocks: system
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, block)| {
                    block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(crate::system_filter::is_billing_attribution_block)
                })
                .map(|(index, _)| index)
                .collect(),
            system_turns: roles
                .iter()
                .enumerate()
                .filter(|(_, role)| **role == Some("system"))
                .map(|(index, _)| index)
                .collect(),
            user_id: user_id_state(body),
        })
    }
}

fn user_id_state(body: &Value) -> UserIdState {
    let Some(metadata) = body.get("metadata") else {
        return UserIdState::NoMetadata;
    };
    match metadata.get("user_id").and_then(Value::as_str) {
        None => UserIdState::Absent,
        Some("") => UserIdState::Empty,
        Some(_) => UserIdState::Set,
    }
}

/// Declare each billing block the cloak's strip removed from a `system`
/// array. A `system` string that was wholly the billing block names the
/// whole field, which the register refuses as a blanket, so it stays a
/// finding.
pub(super) fn declare_cloak_billing_strip(tap: Option<&WireTap>, before: Option<&CloakView>) {
    for index in before.into_iter().flat_map(|view| &view.billing_blocks) {
        declare(
            tap,
            EditSite::Cloak,
            format!("/system/{index}"),
            EditKind::Remove,
        );
    }
}

/// Declare the identity line added ahead of the client's `system`: a block
/// added at the head of the array, or, for a client string, the string
/// replaced by an array. The replacement is declared only when the sent
/// `system` is exactly the line and a text block holding the client's own
/// string, taken from the request and not from the body the step found. For a
/// client without a `system` of its own that sent leading system turns, the
/// line and the block after it are declared only when that block holds exactly
/// the text of those turns: their removal is declared where it is made, so
/// text lost on the way shows nowhere else.
///
/// The replacement covers the whole field, so a change made to `system`
/// after this step is not reported for a client string.
pub(super) fn declare_cloak_identity_line(tap: Option<&WireTap>, req: &ChatRequest, body: &Value) {
    if tap.is_none() {
        return;
    }
    if let Some(SystemContent::Text(text)) = &req.system
        && !text.trim().is_empty()
    {
        if is_line_then_text(body, text) {
            declare_scalar_rewrite(tap, EditSite::Cloak, "/system");
        }
        return;
    }
    if let Some(text) = leading_turn_text(req) {
        if !is_line_then_text(body, &text) {
            return;
        }
        declare(tap, EditSite::SystemMessageLift, "/system/1", EditKind::Add);
    }
    declare(tap, EditSite::Cloak, "/system/0", EditKind::Add);
}

/// Whether the `system` of `body` is the added line, then `text` in a block of
/// its own, and nothing else.
fn is_line_then_text(body: &Value, text: &str) -> bool {
    let expected = [
        serde_json::json!({"type": "text", "text": super::cloak::INTERACTIVE_IDENTITY_LINE}),
        serde_json::json!({"type": "text", "text": text}),
    ];
    body.get("system")
        .and_then(Value::as_array)
        .is_some_and(|sent| *sent == expected)
}

/// The system text the assembly lifts from the leading system turns of `req`;
/// `None` when the request has a `system` of its own, which keeps them in
/// place.
fn leading_turn_text(req: &ChatRequest) -> Option<String> {
    let mut withheld = false;
    let has_own_system = req.system.as_ref().is_some_and(|system| {
        !system.is_blank()
            && crate::system_filter::strip_billing_attribution(system, &mut withheld).is_some()
    });
    if has_own_system {
        return None;
    }
    let leading = routectl_core::leading_system_turn_count(&req.messages);
    let turns = req.messages.get(..leading)?;
    match super::system::lift_legacy_system_stripped(turns, &mut withheld)? {
        SystemContent::Text(text) => Some(text),
        SystemContent::Blocks(_) => None,
    }
}

/// Declare the client-system relocation: the `system` array replaced by the
/// identity line, or the line added where the client sent no `system`, the
/// `role: "system"` turns removed, and the relocated blocks in each user
/// message they `landed` in, or in a synthetic leading one. Each message is
/// named at the client's index through `origins` (see [`client_message`]).
///
/// A string the assembly lifted from the leading system turns of `req` is not
/// the client's `system`: the line is then an addition, declared only when
/// that text is whole and relocated.
pub(super) fn declare_cloak_relocation(
    tap: Option<&WireTap>,
    before: Option<&CloakView>,
    req: &ChatRequest,
    body: &Value,
    landed: &[super::cloak::Landed],
    origins: Option<&WireOrigins>,
) {
    let Some(before) = before else {
        return;
    };
    for index in 0..before.system_blocks.unwrap_or(0) {
        declare(
            tap,
            EditSite::Cloak,
            format!("/system/{index}"),
            EditKind::Remove,
        );
    }
    let sent = before.system_text.as_deref();
    let is_relocated = sent.is_some_and(|text| string_system_relocated(text, body));
    match leading_turn_text(req).as_deref() {
        Some(lifted) if sent != Some(lifted) || !is_relocated => {}
        None if is_relocated => declare_scalar_rewrite(tap, EditSite::Cloak, "/system"),
        None if sent.is_some() => {}
        _ => declare(tap, EditSite::Cloak, "/system/0", EditKind::Add),
    }
    for &turn in &before.system_turns {
        if let Some(index) = client_message(origins, turn) {
            declare(
                tap,
                EditSite::Cloak,
                format!("/messages/{index}"),
                EditKind::Remove,
            );
        }
    }
    declare_relocation_landing(tap, landed, origins);
}

/// The client's index of message `index` of the body the cloak ran on: the
/// same index when that body is the client's own (`origins` is `None`), else
/// the client message the assembly started that wire message from. `None`
/// when the origin is unknown, which leaves the edit undeclared so the check
/// still reports it.
fn client_message(origins: Option<&WireOrigins>, index: usize) -> Option<usize> {
    origins.map_or(Some(index), |origins| origins.source_of(index))
}

/// True when the client's `system` string `text` survives the swap for the
/// identity array: verbatim as the first text of the reminder leading the
/// first user turn, or as exactly the identity line the array now holds. A
/// billing string, a string the strict mode dropped, or text the reminder
/// framing altered does not survive, and the change stays a finding.
fn string_system_relocated(text: &str, body: &Value) -> bool {
    use super::cloak::{SYSTEM_REMINDER_CLOSE, SYSTEM_REMINDER_OPEN};

    if crate::system_filter::is_billing_attribution_block(text) {
        return false;
    }
    if body.pointer("/system/0/text").and_then(Value::as_str) == Some(text) {
        return true;
    }
    let reminder = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        })
        .and_then(|user| user.pointer("/content/0/text"))
        .and_then(Value::as_str);
    // The client's string is captured first, so it opens the reminder and is
    // followed by the close tag or the blank line before the next capture.
    reminder
        .and_then(|reminder| reminder.strip_prefix(SYSTEM_REMINDER_OPEN))
        .and_then(|rest| rest.strip_prefix('\n'))
        .and_then(|rest| rest.strip_prefix(text))
        .is_some_and(|rest| {
            rest.strip_prefix('\n')
                .is_some_and(|rest| rest == SYSTEM_REMINDER_CLOSE || rest.starts_with('\n'))
        })
}

/// Declare each landing at the client's index of the message it changed. A
/// synthetic user message has no client index: it is named where it sits.
fn declare_relocation_landing(
    tap: Option<&WireTap>,
    landed: &[super::cloak::Landed],
    origins: Option<&WireOrigins>,
) {
    use super::cloak::LandedChange;

    for landing in landed {
        if landing.change == LandedChange::Inserted {
            declare(tap, EditSite::Cloak, "/messages/0", EditKind::Add);
            continue;
        }
        let Some(index) = client_message(origins, landing.message) else {
            continue;
        };
        match &landing.change {
            LandedChange::Inserted => {}
            LandedChange::BlocksAdded(blocks) => {
                for block in blocks {
                    declare(
                        tap,
                        EditSite::Cloak,
                        format!("/messages/{index}/content/{block}"),
                        EditKind::Add,
                    );
                }
            }
            LandedChange::Rewritten => declare(
                tap,
                EditSite::Cloak,
                format!("/messages/{index}/content"),
                EditKind::Rewrite,
            ),
        }
    }
}

/// Declare the minted `metadata.user_id`. Keys under `metadata` render
/// masked, so the member is named by the wildcard.
pub(super) fn declare_cloak_user_id(
    tap: Option<&WireTap>,
    before: Option<&CloakView>,
    body: &Value,
) {
    let Some(before) = before else {
        return;
    };
    if user_id_state(body) != UserIdState::Set {
        return;
    }
    let (path, kind) = match before.user_id {
        UserIdState::NoMetadata => ("/metadata", EditKind::Add),
        UserIdState::Absent => ("/metadata/*", EditKind::Add),
        UserIdState::Empty => ("/metadata/*", EditKind::Rewrite),
        UserIdState::Set => return,
    };
    declare(tap, EditSite::Cloak, path, kind);
}

/// The custom-tool names and the forced tool name, in body order; taken only
/// with a tap.
pub(super) struct ToolNames {
    tools: Vec<Option<String>>,
    tool_choice: Option<String>,
}

impl ToolNames {
    pub(super) fn capture(tap: Option<&WireTap>, body: &Value) -> Option<Self> {
        tap?;
        Some(Self {
            tools: body
                .get("tools")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_string))
                .collect(),
            tool_choice: body
                .get("tool_choice")
                .and_then(|choice| choice.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// The client's index of tool `index` of the body the cloak ran on, looked up
/// in `places` (see [`super::tools::client_places_of_sent`]); the same index
/// when that body is the client's own (`places` is `None`).
fn client_tool(places: Option<&[usize]>, index: usize) -> Option<usize> {
    places.map_or(Some(index), |places| places.get(index).copied())
}

/// Declare the tool-name rewrites: each renamed `tools[]` entry and the
/// forced `tool_choice` name concretely, and the tool-name fields inside
/// message content by pattern when anything was renamed at all. An entry is
/// named at the client's index through `places` (see [`client_tool`]).
pub(super) fn declare_cloak_tool_names(
    tap: Option<&WireTap>,
    before: Option<&ToolNames>,
    after: Option<&ToolNames>,
    renamed_any: bool,
    places: Option<&[usize]>,
) {
    let (Some(before), Some(after)) = (before, after) else {
        return;
    };
    for (index, (was, now)) in before.tools.iter().zip(&after.tools).enumerate() {
        if was != now
            && let Some(index) = client_tool(places, index)
        {
            declare(
                tap,
                EditSite::Cloak,
                format!("/tools/{index}/name"),
                EditKind::Rewrite,
            );
        }
    }
    if before.tool_choice != after.tool_choice {
        declare(tap, EditSite::Cloak, "/tool_choice/name", EditKind::Rewrite);
    }
    if !renamed_any {
        return;
    }
    for pattern in [
        "/messages/*/content/*/name",
        "/messages/*/content/*/tool_name",
        "/messages/*/content/*/content/*/tool_name",
    ] {
        declare(tap, EditSite::Cloak, pattern, EditKind::Rewrite);
    }
}

/// Declare every `tools[]` entry the tool sort moved and the position it moved
/// to, so the check compares the entry with itself. The sort runs only when no
/// two names are equal, so a name tells where its entry went. The entry is
/// named at the client's index through `places` (see [`client_tool`]), its
/// destination at the index it is sent at.
pub(super) fn declare_cloak_tool_sort(
    tap: Option<&WireTap>,
    before: Option<&ToolNames>,
    after: Option<&ToolNames>,
    places: Option<&[usize]>,
) {
    let (Some(before), Some(after)) = (before, after) else {
        return;
    };
    if before.tools == after.tools {
        return;
    }
    let positions: HashMap<Option<&str>, usize> = after
        .tools
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_deref(), index))
        .collect();
    for (from, name) in before.tools.iter().enumerate() {
        if let Some(&to) = positions.get(&name.as_deref())
            && to != from
            && let Some(from) = client_tool(places, from)
        {
            declare_element_move(tap, EditSite::Cloak, "/tools", from, to);
        }
    }
}

#[cfg(test)]
#[path = "wire_edits_tests.rs"]
mod tests;
