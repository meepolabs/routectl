//! Plants a marker in every place of a request, one place at a time, and
//! looks for it in the outline.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::bodies::body_of;
use super::{outline, words};
use crate::wire_check::lane::IngressDialect::{self, Anthropic, Chat, Responses};

/// Part of every marker, and of no word the outline can hold.
const MARK: &str = "zq7x";

/// Markers of the forms client text takes: the first two pass for a plain
/// identifier, the others do not.
const MARKERS: [&str; 5] = [
    "sk_live_zq7x",
    "acme_internal-zq7x",
    "zq7x@example.com, caf\u{e9}",
    "tool_use\nzq7x",
    "arn:aws:bedrock:us-east-1:918273645546:zq7x",
];

/// What a planting changes at its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Plant {
    /// The value becomes the marker.
    Value,
    /// The value becomes a list and an object that hold the marker.
    Wrapped,
    /// The member is renamed to the marker.
    Name,
    /// The object gains a member named and valued by the marker.
    NewMember,
}

const PLANTS: [Plant; 4] = [Plant::Value, Plant::Wrapped, Plant::Name, Plant::NewMember];

/// Every place of `body`, as a JSON pointer.
fn places(body: &Value) -> Vec<String> {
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
fn planted(body: &Value, at: &str, plant: Plant, marker: &str) -> Option<Value> {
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
fn unguarded(value: &Value) -> String {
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

fn outline_text(body: &Value, dialect: IngressDialect) -> String {
    outline(body.to_string().as_bytes(), dialect)
        .unwrap_or_else(|e| panic!("no outline: {e:?}"))
        .as_str()
        .to_owned()
}

/// Whether the planting names a top-level setting with a plain identifier,
/// the one client word the outline shows.
fn is_shown_setting(at: &str, plant: Plant, marker: &str) -> bool {
    let top_level = match plant {
        Plant::Name => at.matches('/').count() == 1,
        Plant::NewMember => at.is_empty(),
        Plant::Value | Plant::Wrapped => false,
    };
    top_level && MARKERS.iter().take(2).any(|plain| *plain == marker)
}

#[test]
fn no_place_of_a_request_reaches_the_outline() {
    for dialect in IngressDialect::ALL {
        let body = body_of(dialect);
        for at in places(&body) {
            for plant in PLANTS {
                for marker in MARKERS {
                    let Some(body) = planted(&body, &at, plant, marker) else {
                        continue;
                    };
                    assert!(
                        unguarded(&body).contains(marker),
                        "{at} {plant:?} not reached"
                    );

                    let text = outline_text(&body, dialect);

                    let lines: Vec<&str> = text.lines().filter(|l| l.contains(MARK)).collect();
                    if is_shown_setting(&at, plant, marker) {
                        assert_eq!(lines.len(), 1, "{dialect:?} {at} {plant:?}: {lines:?}");
                        assert_eq!(text.matches(MARK).count(), 1, "{at} {plant:?}: {lines:?}");
                    } else {
                        assert!(lines.is_empty(), "{dialect:?} {at} {plant:?}: {lines:?}");
                    }
                    assert!(text.is_ascii(), "{dialect:?} {at} {plant:?}");
                }
            }
        }
    }
}

#[test]
fn no_number_of_a_request_reaches_the_outline() {
    for dialect in IngressDialect::ALL {
        let body = body_of(dialect);
        for at in places(&body).into_iter().skip(1) {
            let mut body = body.clone();
            *body.pointer_mut(&at).expect("a place") = json!(918_273_645_546_u64);
            assert!(body.to_string().contains("918273645546"));

            let text = outline_text(&body, dialect);

            assert!(!text.contains("918273"), "{dialect:?} {at}\n{text}");
        }
    }
}

#[test]
fn a_description_too_long_for_a_line_keeps_the_rules() {
    for marker in MARKERS {
        // Arrange: nested blocks no two of which are alike.
        let deep = |n: usize| {
            json!({"type": "tool_result", marker: 1, "content": vec![json!({"type": marker, "source": {"type": marker}, "title": "a"}); n],
                                     "citations": [{"type": "char_location"}, {"type": marker}],
                                     "encrypted_content": marker, "cache_control": {"type": marker}})
        };
        let blocks: Vec<Value> = (1..7).map(deep).collect();
        let body = json!({
            "messages": [{"role": marker, "content": blocks}],
            "tools": [{"type": marker, "tools": blocks, "filters": blocks, marker: 1}],
            "zz_setting": {"type": marker, "tools": blocks, "edits": blocks, marker: 1}
        });
        assert!(unguarded(&body).contains(marker));

        // Act
        let text = outline_text(&body, Anthropic);

        // Assert
        assert_eq!(text.matches(" members cut]").count(), 3, "{text}");
        assert!(!text.contains(MARK), "{text}");
    }
}

/// The places a client writes, each found by the walk above.
const CLIENT_PLACES: [(&str, IngressDialect, &str, Plant); 60] = [
    ("model id", Anthropic, "/model", Plant::Value),
    ("unknown setting", Anthropic, "/house_rule", Plant::Value),
    ("unknown setting name", Anthropic, "", Plant::NewMember),
    (
        "unknown setting member",
        Anthropic,
        "/house_rule",
        Plant::NewMember,
    ),
    ("metadata key", Anthropic, "/metadata/user_id", Plant::Name),
    (
        "metadata value",
        Anthropic,
        "/metadata/user_id",
        Plant::Value,
    ),
    ("header name", Anthropic, "/headers/x-team", Plant::Name),
    ("header value", Anthropic, "/headers/x-team", Plant::Value),
    ("thinking type", Anthropic, "/thinking/type", Plant::Value),
    ("effort", Anthropic, "/output_config/effort", Plant::Value),
    (
        "edit type",
        Anthropic,
        "/context_management/edits/0/type",
        Plant::Value,
    ),
    (
        "tool choice type",
        Anthropic,
        "/tool_choice/type",
        Plant::Value,
    ),
    (
        "tool choice name",
        Anthropic,
        "/tool_choice/name",
        Plant::Value,
    ),
    (
        "mcp server url",
        Anthropic,
        "/mcp_servers/0/url",
        Plant::Value,
    ),
    (
        "mcp server token",
        Anthropic,
        "/mcp_servers/0/authorization_token",
        Plant::Value,
    ),
    ("system text", Anthropic, "/system/0/text", Plant::Value),
    (
        "cache marker type",
        Anthropic,
        "/system/1/cache_control/type",
        Plant::Value,
    ),
    ("tool name", Anthropic, "/tools/0/name", Plant::Value),
    (
        "tool description",
        Anthropic,
        "/tools/0/description",
        Plant::Value,
    ),
    ("tool type", Anthropic, "/tools/1/type", Plant::Value),
    ("tool member", Anthropic, "/tools/1/x_team", Plant::Name),
    (
        "schema property name",
        Anthropic,
        "/tools/0/input_schema/properties/account_id",
        Plant::Name,
    ),
    (
        "schema keyword place",
        Anthropic,
        "/tools/0/input_schema/type",
        Plant::Name,
    ),
    (
        "enum value",
        Anthropic,
        "/tools/0/input_schema/properties/account_id/enum/0",
        Plant::Value,
    ),
    (
        "pattern",
        Anthropic,
        "/tools/0/input_schema/properties/account_id/pattern",
        Plant::Value,
    ),
    (
        "$ref",
        Anthropic,
        "/tools/0/input_schema/properties/owner/$ref",
        Plant::Value,
    ),
    (
        "$defs name",
        Anthropic,
        "/tools/0/input_schema/$defs/Owner",
        Plant::Name,
    ),
    (
        "tool example key",
        Anthropic,
        "/tools/0/input_examples/0/account_id",
        Plant::Name,
    ),
    ("role", Anthropic, "/messages/0/role", Plant::Value),
    (
        "message text",
        Anthropic,
        "/messages/0/content",
        Plant::Value,
    ),
    ("message member", Anthropic, "/messages/0", Plant::NewMember),
    (
        "block kind",
        Anthropic,
        "/messages/1/content/2/type",
        Plant::Value,
    ),
    (
        "block member",
        Anthropic,
        "/messages/2/content/3/x_note",
        Plant::Name,
    ),
    (
        "argument name",
        Anthropic,
        "/messages/1/content/3/input/account_id",
        Plant::Name,
    ),
    (
        "argument value",
        Anthropic,
        "/messages/1/content/3/input/account_id",
        Plant::Value,
    ),
    (
        "call id",
        Anthropic,
        "/messages/1/content/3/id",
        Plant::Value,
    ),
    (
        "signature",
        Anthropic,
        "/messages/1/content/0/signature",
        Plant::Value,
    ),
    (
        "citation type",
        Anthropic,
        "/messages/1/content/2/citations/0/type",
        Plant::Value,
    ),
    (
        "nested block kind",
        Anthropic,
        "/messages/2/content/0/content/0/type",
        Plant::Value,
    ),
    (
        "image source type",
        Anthropic,
        "/messages/2/content/0/content/1/source/type",
        Plant::Value,
    ),
    (
        "document title",
        Anthropic,
        "/messages/2/content/2/title",
        Plant::Value,
    ),
    (
        "document url",
        Anthropic,
        "/messages/2/content/2/source/url",
        Plant::Value,
    ),
    ("chat participant", Chat, "/messages/1/name", Plant::Value),
    (
        "chat file name",
        Chat,
        "/messages/1/content/3/file/filename",
        Plant::Value,
    ),
    (
        "chat file member",
        Chat,
        "/messages/1/content/3/file",
        Plant::NewMember,
    ),
    (
        "chat call type",
        Chat,
        "/messages/2/tool_calls/0/type",
        Plant::Value,
    ),
    (
        "chat arguments",
        Chat,
        "/messages/2/tool_calls/0/function/arguments",
        Plant::Value,
    ),
    (
        "chat grammar",
        Chat,
        "/tools/1/custom/format/grammar/definition",
        Plant::Value,
    ),
    (
        "chat grammar type",
        Chat,
        "/tools/1/custom/format/type",
        Plant::Value,
    ),
    (
        "legacy function name",
        Chat,
        "/functions/0/name",
        Plant::Value,
    ),
    (
        "legacy parameter",
        Chat,
        "/functions/0/parameters/properties/account_id",
        Plant::Name,
    ),
    (
        "answer format type",
        Chat,
        "/response_format/type",
        Plant::Value,
    ),
    (
        "answer schema name",
        Chat,
        "/response_format/json_schema/name",
        Plant::Value,
    ),
    ("item type", Responses, "/input/5/type", Plant::Value),
    (
        "item action type",
        Responses,
        "/input/9/action/type",
        Plant::Value,
    ),
    ("item phase", Responses, "/input/4/phase", Plant::Value),
    (
        "client metadata key",
        Responses,
        "/client_metadata/x-installation-id",
        Plant::Name,
    ),
    (
        "prompt variable",
        Responses,
        "/prompt/variables/customer",
        Plant::Name,
    ),
    (
        "namespace member type",
        Responses,
        "/tools/2/tools/0/type",
        Plant::Value,
    ),
    (
        "mcp tool header",
        Responses,
        "/tools/4/headers/x-team",
        Plant::Name,
    ),
];

#[test]
fn the_walk_reaches_every_place_a_client_writes() {
    let mut reached = BTreeSet::new();
    for dialect in IngressDialect::ALL {
        let body = body_of(dialect);
        for at in places(&body) {
            for plant in PLANTS {
                let found = planted(&body, &at, plant, MARK)
                    .is_some_and(|body| unguarded(&body).contains(MARK));
                if found {
                    reached.insert((dialect.label(), at.clone(), plant));
                }
            }
        }
    }

    for (name, dialect, at, plant) in CLIENT_PLACES {
        assert!(
            reached.contains(&(dialect.label(), at.to_owned(), plant)),
            "{name} is not planted"
        );
    }
}

/// Objects whose keys someone other than the format chooses: where the object
/// is, and the member of it that holds the keys.
const KEYED_PLACES: [(IngressDialect, &str, &str); 27] = [
    (Anthropic, "", "metadata"),
    (Anthropic, "", "headers"),
    (Anthropic, "/messages/1/content/3", "input"),
    (Anthropic, "/messages/2/content/1", "content"),
    (Anthropic, "/messages/2/content/3", "metadata"),
    (Anthropic, "/tools/0", "input_schema"),
    (Anthropic, "/tools/1", "inputSchema"),
    (Anthropic, "/tools/1", "configs"),
    (Anthropic, "/output_config/format", "schema"),
    (Chat, "", "logit_bias"),
    (Chat, "", "chat_template_kwargs"),
    (Chat, "", "provider_extras"),
    (Chat, "/response_format", "schema"),
    (Chat, "/response_format/json_schema", "schema"),
    (Chat, "/tools/0/function", "parameters"),
    (Chat, "/tools/0/function", "input_examples"),
    (Chat, "/functions/0", "input_examples"),
    (Chat, "/functions/0", "parameters"),
    (Chat, "/messages/2/tool_calls/0/function", "arguments"),
    (Chat, "/messages/2/tool_calls/1/custom", "input"),
    (Responses, "", "client_metadata"),
    (Responses, "/prompt", "variables"),
    (Responses, "/tools/4", "headers"),
    (Responses, "/input/5", "arguments"),
    (Responses, "/input/6", "output"),
    (Responses, "/input/9/action", "env"),
    (Responses, "/input/10/tools/0", "parameters"),
];

/// `body` with an object at `member` of `at`, keyed by `word` at two levels.
fn keyed_by(body: &Value, at: &str, member: &str, word: &str, kind_key: &str) -> Value {
    let mut body = body.clone();
    let own = json!({word: {word: 1, kind_key: "text"}, kind_key: "text"});
    let place = body.pointer_mut(at).and_then(Value::as_object_mut);
    place
        .unwrap_or_else(|| panic!("no object at {at}"))
        .insert(member.to_owned(), own);
    body
}

#[test]
fn a_listed_word_at_a_client_keyed_place_reads_like_any_other_key() {
    let listed: BTreeSet<&str> = [
        words::CONTENT_MEMBERS,
        words::USUAL_CONTENT_MEMBERS,
        words::TOOL_MEMBERS,
        words::USUAL_TOOL_MEMBERS,
        words::SETTING_MEMBERS,
        words::USUAL_SETTING_MEMBERS,
        &["role", "content"],
    ]
    .into_iter()
    .flatten()
    .copied()
    .collect();
    for word in listed {
        let other = "z".repeat(word.len());
        for (dialect, at, member) in KEYED_PLACES {
            let body = body_of(dialect);
            let with = |word: &str, kind_key: &str| {
                outline_text(&keyed_by(&body, at, member, word, kind_key), dialect)
            };

            assert_eq!(
                with(word, "type"),
                with(&other, "qqqq"),
                "{word} in {member} of {at}"
            );
        }
    }
    // Control: at a place the format keys, the listed word shows.
    let body = body_of(Chat);
    let with =
        |word, kind_key| outline_text(&keyed_by(&body, "", "stream_options", word, kind_key), Chat);
    assert_ne!(with("effort", "type"), with("zzzzzz", "qqqq"));
}
