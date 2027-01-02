//! Every place of a request, and a marker planted at one of them.

use serde_json::{Value, json};

/// Part of every marker, and of no word the outline can hold.
pub const MARK: &str = "zq7x";

/// Markers of the forms client text takes: the first two pass for a plain
/// identifier, the others do not.
pub const MARKERS: [&str; 5] = [
    "sk_live_zq7x",
    "acme_internal-zq7x",
    "zq7x@example.com, caf\u{e9}",
    "tool_use\nzq7x",
    "arn:aws:bedrock:us-east-1:918273645546:zq7x",
];

/// What a planting changes at its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Plant {
    /// The value becomes the marker.
    Value,
    /// The value becomes a list and an object that hold the marker.
    Wrapped,
    /// The member is renamed to the marker.
    Name,
    /// The object gains a member named and valued by the marker.
    NewMember,
}

/// Every way to plant.
pub const PLANTS: [Plant; 4] = [Plant::Value, Plant::Wrapped, Plant::Name, Plant::NewMember];

/// Every place of `body`, as a JSON pointer.
pub fn places(body: &Value) -> Vec<String> {
    fn walk(value: &Value, at: &str, found: &mut Vec<String>) {
        found.push(at.to_owned());
        match value {
            Value::Object(members) => {
                for (name, member) in members {
                    let name = name.replace('~', "~0").replace('/', "~1");
                    walk(member, &format!("{at}/{name}"), found);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, &format!("{at}/{index}"), found);
                }
            }
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(body, "", &mut found);
    found
}

/// `body` with `marker` planted at `at`; `None` where that plant has no
/// meaning.
pub fn planted(body: &Value, at: &str, plant: Plant, marker: &str) -> Option<Value> {
    let mut body = body.clone();
    match plant {
        Plant::Value | Plant::Wrapped if at.is_empty() => return None,
        Plant::Value => *body.pointer_mut(at)? = json!(marker),
        Plant::Wrapped => {
            *body.pointer_mut(at)? = json!([marker, {marker: marker, "type": marker, "role": marker, "content": marker}]);
        }
        Plant::Name => {
            let (parent, name) = at.rsplit_once('/')?;
            let members = body.pointer_mut(parent)?.as_object_mut()?;
            let value = members.remove(&name.replace("~1", "/").replace("~0", "~"))?;
            members.insert(marker.to_owned(), value);
        }
        Plant::NewMember => {
            let members = body.pointer_mut(at)?.as_object_mut()?;
            members.insert(marker.to_owned(), json!(marker));
        }
    }
    Some(body)
}

/// An outline without any rule: every name and every string.
pub fn unguarded(value: &Value) -> String {
    match value {
        Value::String(text) => format!("{text}\n"),
        Value::Array(items) => items.iter().map(unguarded).collect(),
        Value::Object(members) => members
            .iter()
            .map(|(name, member)| format!("{name}\n{}", unguarded(member)))
            .collect(),
        _ => String::new(),
    }
}
