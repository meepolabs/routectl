//! Describes one value of a request by its shape: kinds, known members and
//! size ranges.

use std::borrow::Cow;

use serde_json::{Map, Value};

use super::super::path::{KeyScope, WILDCARD_SEGMENT};
use super::words;

/// Most neighbouring groups one list shows.
const MAX_GROUPS: usize = 8;

/// Longest description with its members. A longer one is made again with the
/// number of its members only, so no line is ever cut.
const MAX_DETAILED_LEN: usize = 300;

/// Smallest size a setting shows, in bytes.
const MIN_SHOWN_SETTING_SIZE: usize = 1024;

/// Exclusive upper bounds of the size ranges, in bytes, with their labels.
const SIZE_RANGES: [(usize, &str); 8] = [
    (1, "0"),
    (256, "1-255"),
    (1 << 10, "256-1K"),
    (4 << 10, "1K-4K"),
    (16 << 10, "4K-16K"),
    (64 << 10, "16K-64K"),
    (256 << 10, "64K-256K"),
    (1 << 20, "256K-1M"),
];

/// The range `size` falls in.
pub fn size_range(size: usize) -> &'static str {
    SIZE_RANGES
        .iter()
        .find(|(bound, _)| size < *bound)
        .map_or("1M-2M", |(_, label)| label)
}

/// Bytes of `value` as compact JSON, escapes aside; for a string, the bytes
/// of its text.
pub fn size_of(value: &Value) -> usize {
    let inner = |value: &Value| {
        let quotes = if value.is_string() { 2 } else { 0 };
        size_of(value).saturating_add(quotes).saturating_add(1)
    };
    match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items
            .iter()
            .fold(1, |sum, item| inner(item).saturating_add(sum)),
        Value::Object(members) => members.iter().fold(1, |sum, (name, member)| {
            let name = name.len().saturating_add(3);
            inner(member).saturating_add(name).saturating_add(sum)
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) => 4,
    }
}

/// The JSON type of `value`.
pub const fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A member's word when `list` holds it.
fn word_of(value: &Value, listed: impl Fn(&str) -> &'static str) -> &'static str {
    value.as_str().map_or(words::OTHER, listed)
}

/// The kind of an object under open keys.
fn kind_of(object: &Map<String, Value>) -> Option<&'static str> {
    object.get("type").map(|kind| word_of(kind, words::kind))
}

/// Equal neighbours of `items` counted together, in order.
pub fn runs<T: PartialEq>(items: impl IntoIterator<Item = T>) -> Vec<(T, usize)> {
    let mut runs: Vec<(T, usize)> = Vec::new();
    for item in items {
        match runs.last_mut() {
            Some((last, count)) if *last == item => *count = count.saturating_add(1),
            _ => runs.push((item, 1)),
        }
    }
    runs
}

/// `runs` as a list of at most `max` groups and the number of items left out.
pub fn list_of<T: AsRef<str>>(runs: &[(T, usize)], max: usize) -> String {
    let mut parts: Vec<String> = runs
        .iter()
        .take(max)
        .map(|(item, count)| match count {
            1 => item.as_ref().to_owned(),
            _ => format!("{} x{count}", item.as_ref()),
        })
        .collect();
    let left_out = runs
        .iter()
        .skip(max)
        .fold(0_usize, |sum, (_, count)| sum.saturating_add(*count));
    if left_out > 0 {
        parts.push(format!("+{left_out} more"));
    }
    parts.join(",")
}

/// Which members a description shows by name, and which it passes over.
#[derive(Clone, Copy)]
struct Members {
    shown: &'static [&'static str],
    usual: &'static [&'static str],
}

const CONTENT: Members = Members {
    shown: words::CONTENT_MEMBERS,
    usual: words::USUAL_CONTENT_MEMBERS,
};
const TOOL: Members = Members {
    shown: words::TOOL_MEMBERS,
    usual: words::USUAL_TOOL_MEMBERS,
};
const SETTING: Members = Members {
    shown: words::SETTING_MEMBERS,
    usual: words::USUAL_SETTING_MEMBERS,
};

/// Walks one value. `at` is its place in the body as the key rule takes it.
struct Walk<'a> {
    at: Vec<&'a str>,
    members: Members,
}

impl<'a> Walk<'a> {
    fn below<T>(&mut self, segment: &'a str, describe: impl FnOnce(&mut Self) -> T) -> T {
        self.at.push(segment);
        let described = describe(self);
        self.at.pop();
        described
    }

    /// A message, an item or a block.
    fn element(&mut self, value: &Value, scope: KeyScope) -> String {
        let Value::Object(object) = value else {
            return json_type(value).to_owned();
        };
        if scope != KeyScope::Open {
            return json_type(value).to_owned();
        }
        let content = self.content(object);
        format!("{}{content}{}", head_of(object), self.braces(object, scope))
    }

    /// The elements of `items` by kind.
    fn elements(&mut self, items: &[Value], scope: KeyScope) -> String {
        let described = self.below(WILDCARD_SEGMENT, |walk| {
            runs(items.iter().map(|item| walk.element(item, scope.element())))
        });
        format!("[{}]", list_of(&described, MAX_GROUPS))
    }

    fn content(&mut self, object: &Map<String, Value>) -> String {
        match object.get("content") {
            None => String::new(),
            Some(Value::Array(blocks)) => {
                self.below("content", |walk| walk.elements(blocks, KeyScope::Open))
            }
            Some(content) => format!("({})", json_type(content)),
        }
    }

    /// The members of `object` in braces; empty when there is none to show.
    fn braces(&mut self, object: &Map<String, Value>, scope: KeyScope) -> String {
        let parts = self.parts(object, scope);
        if parts.is_empty() {
            return String::new();
        }
        format!("{{{}}}", parts.join(","))
    }

    /// The shown members of `object` in the order of the list, then the
    /// number of those not listed.
    fn parts(&mut self, object: &Map<String, Value>, scope: KeyScope) -> Vec<String> {
        let mut parts = Vec::new();
        let mut unlisted = 0_usize;
        let is_open = scope == KeyScope::Open;
        if is_open {
            let on_message = object.contains_key("role").then_some("name");
            for name in on_message
                .into_iter()
                .chain(self.members.shown.iter().copied())
            {
                if let Some(value) = object.get(name) {
                    parts.push(self.member(name, value, scope));
                }
            }
        }
        for name in object.keys() {
            let is_known = is_open
                && (["type", "role", "content"].contains(&name.as_str())
                    || words::listed(self.members.shown, name).is_some()
                    || words::listed(self.members.usual, name).is_some());
            if !is_known {
                unlisted = unlisted.saturating_add(1);
            }
        }
        if unlisted > 0 {
            parts.push(format!("+{unlisted}"));
        }
        parts
    }

    /// Member `name`, a constant, with the shape of its value.
    fn member(&mut self, name: &'static str, value: &Value, scope: KeyScope) -> String {
        let (_, scope) = scope.key(&self.at, name);
        let shape = self.below(name, |walk| walk.value(value, scope));
        format!("{name}{shape}")
    }

    /// What follows the name of a member or a setting: nothing for a plain
    /// value or a schema.
    fn value(&mut self, value: &Value, scope: KeyScope) -> String {
        match value {
            _ if matches!(scope, KeyScope::Schema | KeyScope::SchemaNames) => String::new(),
            Value::Null => ":null".to_owned(),
            Value::Array(items) => self.elements(items, scope),
            Value::Object(object) => {
                let kind = kind_of(object).filter(|_| scope == KeyScope::Open);
                let content = if scope == KeyScope::Open {
                    self.content(object)
                } else {
                    String::new()
                };
                let braces = self.braces(object, scope);
                match kind {
                    Some(kind) => format!(":{kind}{content}{braces}"),
                    None if braces.is_empty() => format!("{content}{{}}"),
                    None => format!("{content}{braces}"),
                }
            }
            _ => String::new(),
        }
    }
}

/// The role of a message, after its kind when it names both; else the kind.
fn head_of(object: &Map<String, Value>) -> String {
    let role = object.get("role").map(|role| {
        word_of(role, |word| {
            words::listed(words::ROLES, word).unwrap_or(words::OTHER)
        })
    });
    match (kind_of(object), role) {
        (Some(kind), Some(role)) => format!("{kind}:{role}"),
        (Some(word), None) | (None, Some(word)) => word.to_owned(),
        (None, None) => words::UNTYPED.to_owned(),
    }
}

/// `detailed` when it is short enough, else `plain` with the number of
/// members it leaves out.
fn bounded(detailed: String, plain: impl FnOnce() -> (String, usize)) -> String {
    if detailed.len() <= MAX_DETAILED_LEN {
        return detailed;
    }
    let (plain, members) = plain();
    format!("{plain} [{members} members cut]")
}

/// `element` by its head and the heads of its blocks.
fn plain_element(element: &Value) -> (String, usize) {
    let Value::Object(object) = element else {
        return (json_type(element).to_owned(), 0);
    };
    let head = |value: &Value| {
        value
            .as_object()
            .map_or_else(|| json_type(value).into(), head_of)
    };
    let blocks = object.get("content").and_then(Value::as_array);
    let content = blocks.map_or_else(String::new, |blocks| {
        format!("[{}]", list_of(&runs(blocks.iter().map(head)), MAX_GROUPS))
    });
    let members = blocks
        .into_iter()
        .flatten()
        .chain([element])
        .filter_map(Value::as_object)
        .fold(0_usize, |sum, object| sum.saturating_add(object.len()));
    (format!("{}{content}", head_of(object)), members)
}

/// A message, an input item or a system block, with its size. `list` is the
/// setting that holds it.
pub fn message(list: &'static str, message: &Value) -> String {
    let mut walk = Walk {
        at: vec![list, WILDCARD_SEGMENT],
        members: CONTENT,
    };
    let shape = bounded(walk.element(message, KeyScope::Open), || {
        plain_element(message)
    });
    format!("{shape}~{}", size_range(size_of(message)))
}

/// The kind of a tool declaration.
pub fn tool_kind(tool: &Value) -> &'static str {
    tool.as_object().map_or_else(
        || json_type(tool),
        |tool| kind_of(tool).unwrap_or(words::UNTYPED),
    )
}

/// The members of a tool declaration: its own, and those of the nested
/// `function` or `custom` object a Chat client declares it in.
fn tool_members(tool: &Map<String, Value>) -> Cow<'_, Map<String, Value>> {
    let nested = ["function", "custom"]
        .into_iter()
        .find(|name| tool.get(*name).is_some_and(Value::is_object));
    let Some(nested) = nested else {
        return Cow::Borrowed(tool);
    };
    let mut members = tool.clone();
    if let Some(Value::Object(inner)) = members.remove(nested) {
        members.extend(inner.into_iter().filter(|(name, _)| name != "type"));
    }
    Cow::Owned(members)
}

/// A tool declaration: its kind, the sizes of its description and schema,
/// its known members. `kind` is its [`tool_kind`], `list` the setting that
/// holds it.
pub fn tool(list: &'static str, kind: &'static str, tool: &Value) -> String {
    let Value::Object(object) = tool else {
        return kind.to_owned();
    };
    let members = tool_members(object);
    let sized = |label: &str, names: &[&str]| {
        names
            .iter()
            .find_map(|name| members.get(*name))
            .map_or_else(String::new, |value| {
                format!(" {label}~{}", size_range(size_of(value)))
            })
    };
    let plain = format!(
        "{kind}{}{}",
        sized("description", &["description"]),
        sized("schema", &["input_schema", "inputSchema", "parameters"])
    );
    let mut walk = Walk {
        at: vec![list, WILDCARD_SEGMENT],
        members: TOOL,
    };
    let braces = walk.braces(&members, KeyScope::Open);
    if braces.is_empty() {
        return plain;
    }
    bounded(format!("{plain} {braces}"), || (plain, members.len()))
}

/// Top-level setting `name` with the shape of its value; `None` when the key
/// rule masks the name. The one place a word of the client's is written.
pub fn setting(name: &str, value: &Value) -> Option<String> {
    let (is_verbatim, scope) = KeyScope::Open.key(&[], name);
    if !is_verbatim {
        return None;
    }
    let mut walk = Walk {
        at: vec![name],
        members: SETTING,
    };
    let shape = if value.is_null() {
        String::new()
    } else {
        bounded(walk.value(value, scope), || {
            (String::new(), value.as_object().map_or(0, Map::len))
        })
    };
    let size = match size_of(value) {
        size if size < MIN_SHOWN_SETTING_SIZE => String::new(),
        size => format!("~{}", size_range(size)),
    };
    Some(format!("{name}{shape}{size}"))
}
