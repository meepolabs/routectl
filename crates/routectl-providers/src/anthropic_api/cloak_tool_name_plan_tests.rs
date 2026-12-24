//! The upstream name each tool gets, and that every surface naming a tool
//! uses that one name.

use serde_json::{Value, json};

use super::normalize_tool_names_to_mcp;

fn tools(names: &[&str]) -> Value {
    names.iter().map(|name| json!({"name": name})).collect()
}

/// A body naming each of `history` on all three message surfaces, one
/// message per name.
fn body(tools: Value, history: &[&str], choice: Option<&str>) -> Value {
    let messages: Vec<Value> = history
        .iter()
        .map(|name| {
            json!({"role": "user", "content": [
                {"type": "tool_use", "id": "t", "name": name, "input": {}},
                {"type": "tool_reference", "tool_name": name},
                {"type": "tool_result", "tool_use_id": "t", "content": [
                    {"type": "tool_reference", "tool_name": name}]},
            ]})
        })
        .collect();
    let mut body = json!({"tools": tools, "messages": messages});
    if let Some(name) = choice {
        body["tool_choice"] = json!({"type": "tool", "name": name});
    }
    body
}

fn renamed(tools: &Value, names: &[&str]) -> Value {
    let mut tools = tools.clone();
    for (tool, name) in tools.as_array_mut().unwrap().iter_mut().zip(names) {
        tool["name"] = json!(name);
    }
    tools
}

struct Row {
    case: &'static str,
    tools: Value,
    history: &'static [&'static str],
    choice: Option<&'static str>,
    want_tools: &'static [&'static str],
    want_history: &'static [&'static str],
    want_choice: Option<&'static str>,
    /// `(upstream name, client name)` for every renamed name.
    want_reverse: &'static [(&'static str, &'static str)],
}

fn declared_rows() -> Vec<Row> {
    vec![
        Row {
            case: "bare name declared before the single-underscore one",
            tools: tools(&["foo", "mcp_foo"]),
            history: &["mcp_foo", "foo"],
            choice: Some("mcp_foo"),
            want_tools: &["mcp__foo", "mcp_foo"],
            want_history: &["mcp_foo", "mcp__foo"],
            want_choice: Some("mcp_foo"),
            want_reverse: &[("mcp__foo", "foo")],
        },
        Row {
            case: "single-underscore name declared before the bare one",
            tools: tools(&["mcp_foo", "foo"]),
            history: &["foo", "mcp_foo"],
            choice: Some("foo"),
            want_tools: &["mcp__foo", "foo"],
            want_history: &["foo", "mcp__foo"],
            want_choice: Some("foo"),
            want_reverse: &[("mcp__foo", "mcp_foo")],
        },
        Row {
            case: "three names in one form, the prefixed one last",
            tools: tools(&["foo", "mcp_foo", "mcp__foo"]),
            history: &["foo", "mcp_foo", "mcp__foo"],
            choice: Some("foo"),
            want_tools: &["foo", "mcp_foo", "mcp__foo"],
            want_history: &["foo", "mcp_foo", "mcp__foo"],
            want_choice: Some("foo"),
            want_reverse: &[],
        },
        Row {
            case: "one name declared twice is one name",
            tools: tools(&["foo", "foo"]),
            history: &["foo"],
            choice: Some("foo"),
            want_tools: &["mcp__foo", "mcp__foo"],
            want_history: &["mcp__foo"],
            want_choice: Some("mcp__foo"),
            want_reverse: &[("mcp__foo", "foo")],
        },
        Row {
            case: "custom type is an ordinary tool",
            tools: json!([{"type": "custom", "name": "foo"}, {"type": "", "name": "bar"}]),
            history: &["foo", "bar"],
            choice: Some("foo"),
            want_tools: &["mcp__foo", "mcp__bar"],
            want_history: &["mcp__foo", "mcp__bar"],
            want_choice: Some("mcp__foo"),
            want_reverse: &[("mcp__bar", "bar"), ("mcp__foo", "foo")],
        },
        Row {
            case: "custom type yields to an earlier untyped tool",
            tools: json!([{"name": "mcp_foo"}, {"type": "custom", "name": "foo"}]),
            history: &["foo"],
            choice: Some("foo"),
            want_tools: &["mcp__foo", "foo"],
            want_history: &["foo"],
            want_choice: Some("foo"),
            want_reverse: &[("mcp__foo", "mcp_foo")],
        },
        Row {
            case: "builtin keeps its name on every surface",
            tools: json!([{"name": "foo"}, {"type": "bash_20250124", "name": "bash"}]),
            history: &["bash", "foo"],
            choice: Some("bash"),
            want_tools: &["mcp__foo", "bash"],
            want_history: &["bash", "mcp__foo"],
            want_choice: Some("bash"),
            want_reverse: &[("mcp__foo", "foo")],
        },
        Row {
            case: "builtin holding a prefixed name keeps it from an earlier tool",
            tools: json!([{"name": "foo"}, {"type": "later_20990101", "name": "mcp__foo"}]),
            history: &["foo"],
            choice: None,
            want_tools: &["foo", "mcp__foo"],
            want_history: &["foo"],
            want_choice: None,
            want_reverse: &[],
        },
        Row {
            case: "name a builtin and a client tool both declare is the builtin's",
            tools: json!([{"name": "bash"}, {"type": "bash_20250124", "name": "bash"}]),
            history: &["bash"],
            choice: None,
            want_tools: &["bash", "bash"],
            want_history: &["bash"],
            want_choice: None,
            want_reverse: &[],
        },
        Row {
            case: "non-ASCII and empty names",
            tools: tools(&["b\u{fc}cher", ""]),
            history: &["b\u{fc}cher"],
            choice: None,
            want_tools: &["mcp__b\u{fc}cher", "mcp__"],
            want_history: &["mcp__b\u{fc}cher"],
            want_choice: None,
            want_reverse: &[("mcp__", ""), ("mcp__b\u{fc}cher", "b\u{fc}cher")],
        },
    ]
}

fn undeclared_rows() -> Vec<Row> {
    vec![
        Row {
            case: "history name yields its form to a declared tool",
            tools: tools(&["foo"]),
            history: &["mcp_foo", "foo"],
            choice: None,
            want_tools: &["mcp__foo"],
            want_history: &["mcp_foo", "mcp__foo"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo")],
        },
        Row {
            case: "choice name yields its form to a declared tool",
            tools: tools(&["mcp_foo"]),
            history: &[],
            choice: Some("foo"),
            want_tools: &["mcp__foo"],
            want_history: &[],
            want_choice: Some("foo"),
            want_reverse: &[("mcp__foo", "mcp_foo")],
        },
        Row {
            case: "first history name takes the form, whatever the choice names",
            tools: json!([]),
            history: &["foo", "mcp_foo"],
            choice: Some("mcp_foo"),
            want_tools: &[],
            want_history: &["mcp__foo", "mcp_foo"],
            want_choice: Some("mcp_foo"),
            want_reverse: &[("mcp__foo", "foo")],
        },
        Row {
            case: "prefixed history name keeps a later bare one from its form",
            tools: json!([]),
            history: &["mcp__foo", "foo"],
            choice: None,
            want_tools: &[],
            want_history: &["mcp__foo", "foo"],
            want_choice: None,
            want_reverse: &[],
        },
        // A prefixed name is never rewritten and a declared or earlier name
        // never depends on what follows it, so these two pairs share a name.
        Row {
            case: "limit: prefixed history name shares a declared tool's form",
            tools: tools(&["foo"]),
            history: &["mcp__foo", "foo"],
            choice: None,
            want_tools: &["mcp__foo"],
            want_history: &["mcp__foo", "mcp__foo"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo")],
        },
        Row {
            case: "limit: prefixed history name shares an earlier history name's form",
            tools: json!([]),
            history: &["foo", "mcp__foo"],
            choice: None,
            want_tools: &[],
            want_history: &["mcp__foo", "mcp__foo"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo")],
        },
    ]
}

#[test]
fn every_surface_uses_the_one_upstream_name_a_tool_was_given() {
    for row in declared_rows().into_iter().chain(undeclared_rows()) {
        let mut sent = body(row.tools.clone(), row.history, row.choice);
        let want = body(
            renamed(&row.tools, row.want_tools),
            row.want_history,
            row.want_choice,
        );

        let reverse = normalize_tool_names_to_mcp(&mut sent);

        assert_eq!(sent, want, "{}", row.case);
        let mut pairs: Vec<(&str, &str)> = reverse
            .iter()
            .map(|(upstream, client)| (upstream.as_str(), client.as_str()))
            .collect();
        pairs.sort_unstable();
        assert_eq!(pairs, row.want_reverse, "{}", row.case);
        let again = normalize_tool_names_to_mcp(&mut sent);
        assert_eq!(sent, want, "{}: second pass", row.case);
        assert!(again.is_empty(), "{}: second pass", row.case);
    }
}

#[test]
fn declared_names_do_not_change_as_history_and_choice_do() {
    let declared = tools(&["foo", "mcp_foo", "bar"]);
    let want = tools(&["mcp__foo", "mcp_foo", "mcp__bar"]);
    let turns: [(&[&str], Option<&str>); 5] = [
        (&[], None),
        (&["mcp_foo"], None),
        (&["mcp_foo", "foo"], Some("mcp_foo")),
        (&["mcp__foo", "mcp__bar", "mcp_bar"], Some("mcp_bar")),
        (&["mcp_bar", "bar"], Some("mcp__bar")),
    ];

    for (history, choice) in turns {
        let mut sent = body(declared.clone(), history, choice);
        normalize_tool_names_to_mcp(&mut sent);
        assert_eq!(sent["tools"], want, "history {history:?} choice {choice:?}");
    }
}

#[test]
fn a_kept_name_warns_once_per_request_without_naming_the_tool() {
    let rows: [(&str, &[&str], usize); 2] = [
        ("collision", &["acme_tool", "mcp_acme_tool"], 1),
        ("no collision", &["acme_tool", "acme_other"], 0),
    ];
    for (case, names, want) in rows {
        let mut sent = body(tools(names), names, Some(names[1]));

        let events = routectl_testkit::capture_events(|| {
            normalize_tool_names_to_mcp(&mut sent);
        });

        assert_eq!(events.len(), want, "{case}: {events:?}");
        let text = format!("{events:?}");
        assert!(!text.contains("acme"), "{case}: {text}");
    }
}
