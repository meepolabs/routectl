//! The upstream name each tool gets, and that every surface naming a tool
//! uses that one name.

use std::collections::HashMap;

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

/// Client names of one request, each beside the upstream name it gets.
struct LengthRow {
    case: &'static str,
    declared: Vec<(String, String)>,
    /// Named by the history and the forced choice only.
    undeclared: Option<(String, String)>,
}

fn length_rows() -> Vec<LengthRow> {
    let a = |count: usize| "a".repeat(count);
    let wide = |count: usize| "\u{fc}".repeat(count);
    let row = |case, declared: Vec<(String, String)>| LengthRow {
        case,
        declared,
        undeclared: None,
    };
    let plain = || format!("mcp__{}", a(123));
    let second = || format!("mcp__{}_2", a(121));
    let crowd = ('b'..='m')
        .enumerate()
        .map(|(index, letter)| {
            let upstream = match index + 1 {
                1 => plain(),
                number @ 2..=9 => format!("mcp__{}_{number}", a(121)),
                number => format!("mcp__{}_{number}", a(120)),
            };
            (format!("{}{letter}", a(123)), upstream)
        })
        .collect();
    vec![
        row("123 bytes fits whole", vec![(a(123), plain())]),
        row("124 bytes is cut", vec![(a(124), plain())]),
        row("128 bytes is cut", vec![(a(128), plain())]),
        row(
            "128 bytes with a single underscore is cut",
            vec![(format!("mcp_{}", a(124)), plain())],
        ),
        row(
            "pair whose form just fits",
            vec![(a(123), plain()), (format!("mcp_{}", a(123)), second())],
        ),
        row(
            "pair whose form is cut",
            vec![(a(124), plain()), (format!("mcp_{}", a(124)), second())],
        ),
        row(
            "names that differ only after the cut",
            vec![
                (format!("{}x", a(123)), plain()),
                (format!("{}y", a(123)), second()),
            ],
        ),
        row(
            "form that fits is not lost to an earlier cut one",
            vec![(a(124), second()), (a(123), plain())],
        ),
        row(
            "pair that fits is not renumbered by earlier cut ones",
            vec![
                (format!("{}x", a(123)), format!("mcp__{}_3", a(121))),
                (format!("{}_2x", a(121)), format!("mcp__{}_4", a(121))),
                (a(123), plain()),
                (format!("mcp_{}", a(123)), second()),
            ],
        ),
        row(
            "cut form is not lost to an earlier cut one's number",
            vec![
                (format!("{}x", a(123)), plain()),
                (format!("{}y", a(123)), format!("mcp__{}_3", a(121))),
                (format!("{}_2z", a(121)), second()),
            ],
        ),
        row(
            "multi-byte pair whose form just fits",
            vec![
                (wide(61), format!("mcp__{}", wide(61))),
                (format!("mcp_{}", wide(61)), format!("mcp__{}_2", wide(60))),
            ],
        ),
        row(
            "multi-byte name is cut between characters",
            vec![(wide(62), format!("mcp__{}", wide(61)))],
        ),
        row("twelve names cut to one form", crowd),
        row(
            "client's own prefixed names are kept, whatever their length",
            vec![
                (format!("mcp__{}", a(130)), format!("mcp__{}", a(130))),
                (a(124), second()),
                (plain(), plain()),
            ],
        ),
        LengthRow {
            case: "undeclared long name yields to a declared one",
            declared: vec![(format!("{}x", a(123)), plain())],
            undeclared: Some((format!("{}y", a(123)), second())),
        },
    ]
}

#[test]
fn a_made_name_fits_the_length_limit_and_stays_distinct() {
    for row in length_rows() {
        let clients: Vec<&str> = row.declared.iter().map(|(c, _)| c.as_str()).collect();
        let upstreams: Vec<&str> = row.declared.iter().map(|(_, u)| u.as_str()).collect();
        let all: Vec<&(String, String)> = row.declared.iter().chain(&row.undeclared).collect();
        let history: Vec<&str> = all.iter().map(|(c, _)| c.as_str()).collect();
        let want_history: Vec<&str> = all.iter().map(|(_, u)| u.as_str()).collect();
        let (choice, want_choice) = (history.last().copied(), want_history.last().copied());
        let turns = [
            (&[][..], &[][..], None, None),
            (&history[..], &want_history[..], None, None),
            (&[][..], &[][..], choice, want_choice),
            (&history[..], &want_history[..], choice, want_choice),
        ];
        for (turn, (named, want_named, choice, want_choice)) in turns.into_iter().enumerate() {
            let case = format!("{}, turn {turn}", row.case);
            let mut sent = body(tools(&clients), named, choice);

            let reverse = normalize_tool_names_to_mcp(&mut sent);

            let want = body(tools(&upstreams), want_named, want_choice);
            assert_eq!(sent, want, "{case}");
            let present = if turn == 0 {
                row.declared.iter().collect()
            } else {
                all.clone()
            };
            let want_reverse: HashMap<String, String> = present
                .into_iter()
                .filter(|(client, upstream)| client != upstream)
                .map(|(client, upstream)| (upstream.clone(), client.clone()))
                .collect();
            assert_eq!(reverse, want_reverse, "{case}");
            for upstream in reverse.keys() {
                assert!(upstream.len() <= 128, "{case}: {} bytes", upstream.len());
            }
            assert!(normalize_tool_names_to_mcp(&mut sent).is_empty(), "{case}");
            assert_eq!(sent, want, "{case}: second pass");
        }
    }
}

#[test]
fn an_undeclared_long_name_keeps_its_upstream_name_as_the_history_grows() {
    let long = "a".repeat(124);
    let fitting = "a".repeat(123);
    let first = format!("mcp__{fitting}");
    let second = format!("mcp__{}_2", "a".repeat(121));
    let turns: [(&[&str], &[&str]); 2] = [
        (&[&long], &[&first]),
        (&[&long, &fitting], &[&first, &second]),
    ];

    for (history, want) in turns {
        let mut sent = body(json!([]), history, None);
        normalize_tool_names_to_mcp(&mut sent);
        assert_eq!(sent, body(json!([]), want, None));
    }
}
