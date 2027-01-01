//! The unmodeled members of a request's cache markers (`scope` and any other
//! `cache_control` member routectl does not type), and which of them an egress
//! removes.
//!
//! An Anthropic-shaped body carries a marker's members, except a member whose
//! gating beta the request withholds from that lane; a body of another dialect
//! carries none, and Converse's `cachePoint` has no slot for any.

use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{CacheControl, ChatRequest, ContentPart, MessageContent, RequestProvenance};
use routectl_core::{SystemContent, ToolDef};
use serde_json::{Map, Value};

/// Which members of each cache marker an egress removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberStrip<'a> {
    /// Keep every member.
    None,
    /// Remove only the named members.
    Named(&'a [&'static str]),
    /// Remove every member.
    All,
}

impl MemberStrip<'_> {
    fn removes(self, key: &str) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Named(names) => names.contains(&key),
        }
    }

    /// Remove the members this strip names from `control`. Returns whether
    /// any was present.
    #[cfg(any(test, feature = "bedrock"))]
    pub fn apply(self, control: &mut CacheControl) -> bool {
        if self == Self::None || control.members.is_empty() {
            return false;
        }
        let before = control.members.len();
        control.members.retain(|key, _| !self.removes(key));
        control.members.len() != before
    }
}

/// Every cache marker on `req` that carries a member, with that marker's
/// member names and its client-coordinate pointer, in cache-prefix order:
/// typed custom tools, system blocks, message content parts, then the
/// top-level marker. A built-in tool's marker is part of its opaque payload
/// and is not walked.
///
/// The pointer is `None` where no client path can be named, so nothing is
/// declared there and the difference stays visible: a Chat message whose
/// client index the ingress's record no longer gives, and every message of a
/// Responses client, whose `input` items do not map one to one onto
/// canonical messages and carry no index record.
pub fn marker_members(req: &ChatRequest) -> Vec<(Option<String>, Vec<&str>)> {
    let mut found = Vec::new();
    let mut push = |pointer: Option<String>, control| push_marker(&mut found, pointer, control);
    let tools = req.tools.iter().flatten();
    for (index, tool) in crate::anthropic_api::client_places(req).zip(tools) {
        if let ToolDef::Custom(custom) = tool
            && let Some(control) = &custom.cache_control
        {
            push(Some(format!("/tools/{index}/cache_control")), control);
        }
    }
    if let Some(SystemContent::Blocks(blocks)) = &req.system {
        for (index, block) in blocks.iter().enumerate() {
            if let Some(control) = &block.cache_control {
                push(Some(format!("/system/{index}/cache_control")), control);
            }
        }
    }
    for (index, message) in req.messages.iter().enumerate() {
        let MessageContent::Parts(parts) = &message.content else {
            continue;
        };
        let client = client_message_index(req, index);
        for (block, control) in parts
            .iter()
            .enumerate()
            .filter_map(|(block, part)| ContentPart::cache_control(part).map(|cc| (block, cc)))
        {
            let pointer =
                client.map(|client| format!("/messages/{client}/content/{block}/cache_control"));
            push(pointer, control);
        }
    }
    if let Some(control) = &req.cache_control {
        push(Some("/cache_control".to_string()), control);
    }
    found
}

/// The client index of canonical message `index`, or `None` when it cannot
/// be named.
fn client_message_index(req: &ChatRequest, index: usize) -> Option<usize> {
    match req.routectl_internal.provenance {
        RequestProvenance::ResponsesIngress => None,
        _ => crate::wire_declare::client_message_index(req, index),
    }
}

fn push_marker<'r>(
    found: &mut Vec<(Option<String>, Vec<&'r str>)>,
    pointer: Option<String>,
    control: &'r CacheControl,
) {
    if !control.members.is_empty() {
        found.push((
            pointer,
            control.members.keys().map(String::as_str).collect(),
        ));
    }
}

/// Declare removed each member of `members` that `strip` names, at its
/// client pointer. A marker with no pointer, and a name that is not
/// token-shaped, are left undeclared, so they still surface as findings.
pub fn declare_removed(
    tap: Option<&WireTap>,
    members: &[(Option<String>, Vec<&str>)],
    strip: MemberStrip<'_>,
) {
    let Some(tap) = tap else {
        return;
    };
    for (parent, keys) in members {
        let Some(parent) = parent else {
            continue;
        };
        for key in keys.iter().filter(|key| strip.removes(key)) {
            if let Some(path) = crate::wire_declare::member_pointer(parent, key) {
                crate::wire_declare::declare(
                    tap,
                    EditSite::CacheMarkerMemberStrip,
                    path,
                    EditKind::Remove,
                );
            }
        }
    }
}

/// The member names `members` holds that `strip` removes, deduplicated and
/// sorted, for a log line that names keys and never values.
pub fn removed_names_for_log(
    members: &[(Option<String>, Vec<&str>)],
    strip: MemberStrip<'_>,
) -> String {
    let mut names: Vec<&str> = members
        .iter()
        .flat_map(|(_, keys)| keys.iter().copied())
        .filter(|key| strip.removes(key))
        .map(|key| {
            if routectl_core::is_safe_token(key) {
                key
            } else {
                "?"
            }
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names.join(",")
}

/// Remove the members `strip` names from every cache marker of an assembled
/// Anthropic-shaped `body`: on custom tools, system blocks, message content
/// blocks and the top level. A built-in tool's payload is left verbatim.
/// Returns whether any member was removed.
pub fn strip_anthropic_body(body: &mut Value, strip: MemberStrip<'_>) -> bool {
    if strip == MemberStrip::None {
        return false;
    }
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut removed = strip_marker_at(obj, strip);
    for tool in array_objects(obj, "tools").filter(|tool| is_custom_tool(tool)) {
        removed |= strip_marker_at(tool, strip);
    }
    for block in array_objects(obj, "system") {
        removed |= strip_marker_at(block, strip);
    }
    for message in array_objects(obj, "messages") {
        for block in array_objects(message, "content") {
            removed |= strip_marker_at(block, strip);
        }
    }
    removed
}

fn array_objects<'v>(
    obj: &'v mut Map<String, Value>,
    key: &str,
) -> impl Iterator<Item = &'v mut Map<String, Value>> {
    obj.get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
}

fn is_custom_tool(tool: &Map<String, Value>) -> bool {
    tool.get("type")
        .is_none_or(|kind| kind.as_str() == Some("custom"))
}

fn strip_marker_at(node: &mut Map<String, Value>, strip: MemberStrip<'_>) -> bool {
    let Some(marker) = node.get_mut(MARKER).and_then(Value::as_object_mut) else {
        return false;
    };
    let before = marker.len();
    marker.retain(|key, _| TYPED_MEMBERS.contains(&key.as_str()) || !strip.removes(key));
    marker.len() != before
}

const MARKER: &str = "cache_control";

/// Marker member names [`CacheControl`] types; never stripped.
const TYPED_MEMBERS: [&str; 2] = ["type", "ttl"];

/// Strip the members `strip` names from the assembled Anthropic-shaped `body`
/// built from `req`, declare each removed at its client pointer, and note the
/// request in `tally`.
pub fn strip_and_record(
    req: &ChatRequest,
    body: &mut Value,
    strip: MemberStrip<'_>,
    tally: &mut CacheMarkerMemberTally,
) {
    if strip == MemberStrip::None || !strip_anthropic_body(body, strip) {
        return;
    }
    let members = marker_members(req);
    declare_removed(crate::wire_declare::tap(req), &members, strip);
    tally.record(removed_names_for_log(&members, strip));
}

/// Per-request record that this assembly removed cache-marker members. A
/// flag, not a count: the drop is counted once per request. Caller-owned, so
/// each lane sharing the Anthropic assembly flushes it under its own lane.
#[must_use = "a cache-marker member drop counts nothing until its lane flushes it"]
#[derive(Debug, Default)]
pub struct CacheMarkerMemberTally {
    names: Option<String>,
}

impl CacheMarkerMemberTally {
    /// Note that this request lost the members `names` lists.
    pub fn record(&mut self, names: String) {
        self.names = Some(names);
    }

    /// Whether this request lost a cache-marker member.
    pub const fn dropped(&self) -> bool {
        self.names.is_some()
    }

    /// The removed member names, for a log line.
    pub fn names_for_log(&self) -> &str {
        self.names.as_deref().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use routectl_core::{ChatRequest, MessageContent, RequestProvenance};
    use serde_json::json;

    use super::{MemberStrip, marker_members};

    fn request(provenance: RequestProvenance) -> ChatRequest {
        let mut req: ChatRequest = serde_json::from_value(json!({
            "model": "m",
            "cache_control": {"type": "ephemeral", "scope": "global"},
            "system": [{"type": "text", "text": "s",
                        "cache_control": {"type": "ephemeral", "scope": "global"}}],
            "tools": [{"name": "t", "input_schema": {"type": "object"},
                       "cache_control": {"type": "ephemeral", "ttl": "1h", "scope": "global"}},
                      {"type": "web_search_20250305", "name": "web_search",
                       "cache_control": {"type": "ephemeral", "scope": "global"}}],
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "a"},
                {"type": "text", "text": "b",
                 "cache_control": {"type": "ephemeral", "scope": "global", "other": 1}}]}],
        }))
        .expect("fixture is a canonical request");
        req.routectl_internal.provenance = provenance;
        req
    }

    fn pointer(path: &str) -> Option<String> {
        Some(path.to_string())
    }

    #[test]
    fn every_typed_marker_with_a_member_is_found_at_its_client_pointer() {
        let req = request(RequestProvenance::AnthropicIngress);

        let found = marker_members(&req);

        assert_eq!(
            found,
            vec![
                (pointer("/tools/0/cache_control"), vec!["scope"]),
                (pointer("/system/0/cache_control"), vec!["scope"]),
                (
                    pointer("/messages/0/content/1/cache_control"),
                    vec!["other", "scope"]
                ),
                (pointer("/cache_control"), vec!["scope"]),
            ]
        );
    }

    #[test]
    fn a_chat_message_marker_is_named_at_the_client_index_its_record_gives() {
        let rows: [(&str, Vec<usize>, Option<&str>); 3] = [
            (
                "no record",
                vec![],
                Some("/messages/0/content/1/cache_control"),
            ),
            (
                "a lifted leading system turn",
                vec![1],
                Some("/messages/1/content/1/cache_control"),
            ),
            ("a record that no longer matches", vec![1, 2], None),
        ];
        for (row, record, want) in rows {
            let mut req = request(RequestProvenance::OpenaiIngress);
            req.routectl_internal.chat_message_indices = record;

            let found = marker_members(&req);

            assert_eq!(found.len(), 4, "{row}");
            assert_eq!(found[2].0.as_deref(), want, "{row}");
            assert_eq!(found[0].0, pointer("/tools/0/cache_control"), "{row}");
        }
    }

    /// A Responses client's `input` items do not map one to one onto
    /// canonical messages, so a message marker names no path; the markers
    /// outside `input` keep theirs.
    #[test]
    fn a_responses_clients_message_markers_name_no_path() {
        let req = request(RequestProvenance::ResponsesIngress);

        let found = marker_members(&req);

        assert_eq!(found.len(), 4);
        assert_eq!(found[2].0, None);
        assert_eq!(found[1].0, pointer("/system/0/cache_control"));
    }

    #[test]
    fn a_strip_removes_exactly_the_members_it_names() {
        let req = request(RequestProvenance::AnthropicIngress);
        let marked = || {
            let MessageContent::Parts(parts) = &req.messages[0].content else {
                panic!("the fixture turn has parts");
            };
            parts[1]
                .cache_control()
                .cloned()
                .expect("the second part carries a marker")
        };
        let rows: [(&str, MemberStrip<'_>, bool, &[&str]); 3] = [
            ("none", MemberStrip::None, false, &["other", "scope"]),
            ("scope", MemberStrip::Named(&["scope"]), true, &["other"]),
            ("all", MemberStrip::All, true, &[]),
        ];

        for (name, strip, removed, kept) in rows {
            let mut control = marked();

            let got = strip.apply(&mut control);

            assert_eq!(got, removed, "{name}");
            let left: Vec<&str> = control.members.keys().map(String::as_str).collect();
            assert_eq!(left, kept, "{name}");
            assert_eq!(control.kind, "ephemeral", "{name}");
        }
    }
}
