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
            want_tools: &["mcp__foo", "mcp__foo_2"],
            want_history: &["mcp__foo_2", "mcp__foo"],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[("mcp__foo", "foo"), ("mcp__foo_2", "mcp_foo")],
        },
        Row {
            case: "single-underscore name declared before the bare one",
            tools: tools(&["mcp_foo", "foo"]),
            history: &["foo", "mcp_foo"],
            choice: Some("foo"),
            want_tools: &["mcp__foo", "mcp__foo_2"],
            want_history: &["mcp__foo_2", "mcp__foo"],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[("mcp__foo", "mcp_foo"), ("mcp__foo_2", "foo")],
        },
        Row {
            case: "single-underscore name beside its own declared form",
            tools: tools(&["mcp_foo", "mcp__foo"]),
            history: &["mcp_foo", "mcp__foo"],
            choice: Some("mcp__foo"),
            want_tools: &["mcp__foo_2", "mcp__foo"],
            want_history: &["mcp__foo_2", "mcp__foo"],
            want_choice: Some("mcp__foo"),
            want_reverse: &[("mcp__foo_2", "mcp_foo")],
        },
        Row {
            case: "three names in one form, the prefixed one last",
            tools: tools(&["foo", "mcp_foo", "mcp__foo"]),
            history: &["foo", "mcp_foo", "mcp__foo"],
            choice: Some("foo"),
            want_tools: &["mcp__foo_2", "mcp__foo_3", "mcp__foo"],
            want_history: &["mcp__foo_2", "mcp__foo_3", "mcp__foo"],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[("mcp__foo_2", "foo"), ("mcp__foo_3", "mcp_foo")],
        },
        Row {
            case: "declared plain form is not handed out as a number",
            tools: tools(&["foo", "mcp_foo", "foo_2"]),
            history: &["mcp_foo", "foo_2"],
            choice: Some("foo_2"),
            want_tools: &["mcp__foo", "mcp__foo_3", "mcp__foo_2"],
            want_history: &["mcp__foo_3", "mcp__foo_2"],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[
                ("mcp__foo", "foo"),
                ("mcp__foo_2", "foo_2"),
                ("mcp__foo_3", "mcp_foo"),
            ],
        },
        Row {
            case: "declared prefixed name is not handed out as a number",
            tools: tools(&["foo", "mcp_foo", "mcp__foo_2"]),
            history: &["mcp_foo", "mcp__foo_2"],
            choice: None,
            want_tools: &["mcp__foo", "mcp__foo_3", "mcp__foo_2"],
            want_history: &["mcp__foo_3", "mcp__foo_2"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo"), ("mcp__foo_3", "mcp_foo")],
        },
        Row {
            case: "builtin's name is not handed out as a number",
            tools: json!([{"name": "foo"}, {"name": "mcp_foo"}, {"type": "later_20990101", "name": "mcp__foo_2"}]),
            history: &["mcp_foo"],
            choice: None,
            want_tools: &["mcp__foo", "mcp__foo_3", "mcp__foo_2"],
            want_history: &["mcp__foo_3"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo"), ("mcp__foo_3", "mcp_foo")],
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
            want_tools: &["mcp__foo", "mcp__foo_2"],
            want_history: &["mcp__foo_2"],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[("mcp__foo", "mcp_foo"), ("mcp__foo_2", "foo")],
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
            want_tools: &["mcp__foo_2", "mcp__foo"],
            want_history: &["mcp__foo_2"],
            want_choice: None,
            want_reverse: &[("mcp__foo_2", "foo")],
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
            want_history: &["mcp__foo_2", "mcp__foo"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo"), ("mcp__foo_2", "mcp_foo")],
        },
        Row {
            case: "choice name yields its form to a declared tool",
            tools: tools(&["mcp_foo"]),
            history: &[],
            choice: Some("foo"),
            want_tools: &["mcp__foo"],
            want_history: &[],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[("mcp__foo", "mcp_foo"), ("mcp__foo_2", "foo")],
        },
        Row {
            case: "first history name takes the form, whatever the choice names",
            tools: json!([]),
            history: &["foo", "mcp_foo"],
            choice: Some("mcp_foo"),
            want_tools: &[],
            want_history: &["mcp__foo", "mcp__foo_2"],
            want_choice: Some("mcp__foo_2"),
            want_reverse: &[("mcp__foo", "foo"), ("mcp__foo_2", "mcp_foo")],
        },
        Row {
            case: "prefixed history name keeps a later bare one from its form",
            tools: json!([]),
            history: &["mcp__foo", "foo"],
            choice: None,
            want_tools: &[],
            want_history: &["mcp__foo", "mcp__foo_2"],
            want_choice: None,
            want_reverse: &[("mcp__foo_2", "foo")],
        },
        Row {
            case: "history name whose form was handed out as a number",
            tools: tools(&["foo", "mcp_foo"]),
            history: &["foo_2", "mcp_foo"],
            choice: None,
            want_tools: &["mcp__foo", "mcp__foo_2"],
            want_history: &["mcp__foo_2_2", "mcp__foo_2"],
            want_choice: None,
            want_reverse: &[
                ("mcp__foo", "foo"),
                ("mcp__foo_2", "mcp_foo"),
                ("mcp__foo_2_2", "foo_2"),
            ],
        },
        // A prefixed name is never rewritten and a declared or earlier name
        // never depends on what follows it, so these pairs share a name.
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
            case: "limit: prefixed history name shares a declared tool's numbered form",
            tools: tools(&["foo", "mcp_foo"]),
            history: &["mcp__foo_2"],
            choice: None,
            want_tools: &["mcp__foo", "mcp__foo_2"],
            want_history: &["mcp__foo_2"],
            want_choice: None,
            want_reverse: &[("mcp__foo", "foo"), ("mcp__foo_2", "mcp_foo")],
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
    let want = tools(&["mcp__foo", "mcp__foo_2", "mcp__bar"]);
    let turns: [(&[&str], Option<&str>); 6] = [
        (&[], None),
        (&["mcp_foo"], None),
        (&["mcp_foo", "foo"], Some("mcp_foo")),
        (&["mcp__foo", "mcp__bar", "mcp_bar"], Some("mcp_bar")),
        (&["mcp_bar", "bar"], Some("mcp__bar")),
        (&["foo_2", "mcp__foo_2"], Some("foo_2")),
    ];

    for (history, choice) in turns {
        let mut sent = body(declared.clone(), history, choice);
        normalize_tool_names_to_mcp(&mut sent);
        assert_eq!(sent["tools"], want, "history {history:?} choice {choice:?}");
    }
}

#[test]
fn a_numbered_name_fits_the_length_limit_and_stays_distinct() {
    let ascii = "a".repeat(123);
    let wide = "\u{fc}".repeat(61);
    for (case, stem) in [("at the limit", &ascii), ("multi-byte", &wide)] {
        let first = stem.clone();
        let second = format!("mcp_{stem}");
        let mut sent = body(tools(&[&first, &second]), &[&second], Some(&second));

        let reverse = normalize_tool_names_to_mcp(&mut sent);

        let numbered = sent["tools"][1]["name"].as_str().unwrap();
        assert_eq!(sent["tools"][0]["name"], format!("mcp__{stem}"), "{case}");
        assert!(numbered.len() <= 128, "{case}: {} bytes", numbered.len());
        assert!(
            numbered.starts_with("mcp__") && numbered.ends_with("_2"),
            "{case}: {numbered}"
        );
        assert_eq!(sent["tool_choice"]["name"], numbered, "{case}");
        assert_eq!(reverse.get(numbered), Some(&second), "{case}");
        assert_eq!(reverse.len(), 2, "{case}");
    }
}
