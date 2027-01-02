//! What one `tool_choice` says of the hosted web search, for every shape a client
//! can write it in.

use serde_json::{Value, json};

use super::{
    AllowedTools, CustomTool, ToolDef, choice_leaves_only_search, choice_names_search,
    is_claude_search_type, is_hosted_search_tool,
};

/// Tools are read as a Responses client declares them.
fn tool(declared: Value) -> ToolDef {
    CustomTool::from_responses_function(&declared).map_or(ToolDef::Other(declared), ToolDef::Custom)
}

fn is_search(td: &ToolDef) -> bool {
    matches!(td, ToolDef::Other(v) if is_hosted_search_tool(v))
}

fn look() -> ToolDef {
    tool(json!({"type": "function", "name": "look"}))
}

fn hosted() -> ToolDef {
    tool(json!({"type": "web_search"}))
}

/// A function and the search.
fn both() -> Vec<ToolDef> {
    vec![look(), hosted()]
}

fn list(entries: Value) -> Value {
    json!({"type": "allowed_tools", "mode": "required", "tools": entries})
}

fn assert_rows(rows: Vec<(&str, Vec<ToolDef>, Value, bool)>) {
    for (row, tools, choice, expected) in rows {
        let leaves_only = choice_leaves_only_search(&choice, &tools, is_search, |_| true);

        assert_eq!(leaves_only, expected, "{row}: {choice}");
    }
}

#[test]
fn a_choice_names_the_search_by_type_or_by_a_name_no_client_tool_has() {
    let own = || {
        vec![
            look(),
            tool(json!({"type": "web_search", "name": "finder"})),
        ]
    };
    let same = || {
        let function = json!({"type": "function", "name": "web_search"});
        vec![tool(function), hosted()]
    };
    let freeform = || {
        let declared = json!({"type": "custom", "name": "web_search", "format": {"type": "text"}});
        vec![tool(declared), hosted()]
    };
    let function = |name: &str| json!({"type": "function", "function": {"name": name}});
    assert_rows(vec![
        ("its type", both(), json!({"type": "web_search"}), true),
        (
            "another search type",
            both(),
            json!({"type": "web_search_20250305"}),
            true,
        ),
        (
            "Messages form",
            both(),
            json!({"type": "tool", "name": "web_search"}),
            true,
        ),
        ("Chat form", both(), function("web_search"), true),
        (
            "custom form",
            both(),
            json!({"type": "custom", "custom": {"name": "web_search"}}),
            true,
        ),
        (
            "Converse form",
            both(),
            json!({"tool": {"name": "web_search"}}),
            true,
        ),
        ("no type", both(), json!({"name": "web_search"}), true),
        ("bare name", both(), json!("web_search"), true),
        (
            "a search type as the name",
            both(),
            function("web_search_preview"),
            true,
        ),
        ("its own name", own(), function("finder"), true),
        ("its own name, bare", own(), json!("finder"), true),
        ("another function", both(), function("look"), false),
        ("another function, bare", both(), json!("look"), false),
        ("bare auto", both(), json!("auto"), false),
        ("bare required", both(), json!("required"), false),
        (
            "a function of its name",
            same(),
            function("web_search"),
            false,
        ),
        (
            "a function of its name, bare",
            same(),
            json!("web_search"),
            false,
        ),
        (
            "a function of its name, by type",
            same(),
            json!({"type": "web_search"}),
            true,
        ),
        (
            "a freeform tool of its name",
            freeform(),
            function("web_search"),
            false,
        ),
        (
            "a freeform tool of its name, by type",
            freeform(),
            json!({"type": "web_search"}),
            true,
        ),
    ]);
}

/// Beside a mode, a list or a remote server's selector, a name is no name of a
/// tool in the request.
#[test]
fn a_name_beside_a_mode_does_not_name_the_search() {
    let named = |kind: &str| json!({"type": kind, "name": "web_search"});
    let mut required = list(json!([{"type": "web_search"}, {"type": "function", "name": "look"}]));
    required["name"] = json!("web_search");
    let mut auto = required.clone();
    auto["mode"] = json!("auto");
    let mut only = list(json!([{"type": "web_search"}]));
    only["name"] = json!("look");
    assert_rows(vec![
        ("auto", both(), named("auto"), false),
        ("any", both(), named("any"), false),
        ("required", both(), named("required"), false),
        ("none", both(), named("none"), false),
        (
            "a list with no entries",
            both(),
            named("allowed_tools"),
            false,
        ),
        ("a required list of both", both(), required, false),
        ("an auto list", both(), auto, false),
        (
            "a required list of the search, named otherwise",
            both(),
            only,
            true,
        ),
    ]);
}

/// A remote server's selector, and a type this list does not know.
#[test]
fn only_a_type_that_can_name_a_tool_of_the_request_names_the_search() {
    let selector = json!({"type": "mcp", "server_label": "s", "name": "web_search"});
    assert_rows(vec![
        ("a tool of a remote server", both(), selector.clone(), false),
        // Not a documented form: read like the choice itself.
        (
            "an entry for a tool of a remote server",
            both(),
            list(json!([selector])),
            false,
        ),
        (
            "a type not known",
            both(),
            json!({"type": "future", "name": "web_search"}),
            true,
        ),
    ]);
}

#[test]
fn a_required_list_leaves_only_the_search_when_no_entry_allows_another_tool() {
    let future = || vec![tool(json!({"type": "future_tool", "name": "f"})), hosted()];
    let untyped = || vec![tool(json!({"type": 5})), hosted()];
    let search = || json!({"type": "web_search"});
    let function = |name: &str| json!({"type": "function", "name": name});
    let nested = json!({"type": "allowed_tools",
                        "allowed_tools": {"mode": "required", "tools": [search()]}});
    let mut auto = list(json!([search()]));
    auto["mode"] = json!("auto");
    let mut no_mode = auto.clone();
    no_mode.as_object_mut().expect("object").remove("mode");
    assert_rows(vec![
        ("the search", both(), list(json!([search()])), true),
        ("the search, nested form", both(), nested, true),
        (
            "the search by a bare string",
            both(),
            list(json!(["web_search"])),
            true,
        ),
        ("auto", both(), auto, false),
        ("no mode", both(), no_mode, false),
        (
            "without the search",
            both(),
            list(json!([function("look")])),
            false,
        ),
        (
            "and a function",
            both(),
            list(json!([search(), function("look")])),
            false,
        ),
        (
            "and a function by a bare string",
            both(),
            list(json!([search(), "look"])),
            false,
        ),
        (
            "and an undeclared function",
            both(),
            list(json!([search(), function("gone")])),
            true,
        ),
        (
            "and another tool by name",
            future(),
            list(json!([search(), {"type": "future_tool", "name": "f"}])),
            false,
        ),
        (
            "and another tool by type",
            future(),
            list(json!([search(), {"type": "future_tool"}])),
            false,
        ),
        (
            "and a remote server's tool of a function's name",
            both(),
            list(json!([search(), {"type": "mcp", "server_label": "s", "name": "look"}])),
            true,
        ),
        (
            "and a type that is no text",
            untyped(),
            list(json!([search(), {"type": 5}])),
            false,
        ),
        (
            "the search's type with a function's name",
            both(),
            list(json!([{"type": "web_search", "name": "look"}])),
            true,
        ),
        (
            "the search's type with another tool's name",
            future(),
            list(json!([{"type": "web_search", "name": "f"}])),
            false,
        ),
    ]);
}

/// The caller says which tools are the search and which its body carries.
#[test]
fn the_callers_own_rules_decide_what_the_search_is_and_what_is_sent() {
    let dated = json!({"type": "web_search_20250305", "name": "finder"});
    let tools = [tool(dated), hosted()];
    let is_openais = |td: &ToolDef| {
        is_search(td)
            && !matches!(td, ToolDef::Other(v)
                if v["type"].as_str().is_some_and(is_claude_search_type))
    };
    let finder = json!({"type": "function", "function": {"name": "finder"}});
    let of_both = list(json!([{"type": "web_search"}, {"type": "web_search_20250305"}]));

    assert!(choice_names_search(&finder, &tools, is_search));
    assert!(!choice_names_search(&finder, &tools, is_openais));
    assert!(choice_leaves_only_search(
        &of_both,
        &tools,
        is_search,
        |_| true
    ));
    assert!(!choice_leaves_only_search(
        &of_both,
        &tools,
        is_openais,
        |_| true
    ));

    let with_look = list(json!([{"type": "web_search"}, {"type": "function", "name": "look"}]));
    let leaves =
        |carries: bool| choice_leaves_only_search(&with_look, &both(), is_search, |_| carries);
    assert!(!leaves(true));
    assert!(
        leaves(false),
        "a tool the body does not carry cannot be called"
    );
}

fn allowed_by(choice: &Value, tools: &[ToolDef]) -> Vec<String> {
    let list = AllowedTools::of(choice).expect("a list");
    list.allowed(tools)
        .map(|td| match td {
            ToolDef::Custom(c) => c.name.clone(),
            ToolDef::Other(v) => v["server_label"]
                .as_str()
                .or_else(|| v["type"].as_str())
                .expect("a label")
                .to_string(),
        })
        .collect()
}

#[test]
fn a_list_allows_the_declared_tools_its_entries_name() {
    let mcp = |label: &str| json!({"type": "mcp", "server_label": label});
    let tools = [look(), hosted(), tool(mcp("a")), tool(mcp("b"))];
    let rows = [
        (
            "a function",
            json!([{"type": "function", "name": "look"}]),
            vec!["look"],
        ),
        (
            "a function, Chat form",
            json!([{"type": "function", "function": {"name": "look"}}]),
            vec!["look"],
        ),
        (
            "a function, twice",
            json!([{"type": "function", "name": "look"}, "look"]),
            vec!["look"],
        ),
        (
            "an undeclared function",
            json!([{"type": "function", "name": "gone"}]),
            vec![],
        ),
        (
            "the search by type",
            json!([{"type": "web_search_preview"}]),
            vec!["web_search"],
        ),
        (
            "the search as a function",
            json!([{"type": "function", "name": "web_search"}]),
            vec!["web_search"],
        ),
        ("a remote server", json!([mcp("b")]), vec!["b"]),
        (
            "a remote server's tool of a function's name",
            json!([{"type": "mcp", "server_label": "a", "name": "look"}]),
            vec!["a"],
        ),
        (
            "a namespace",
            json!([{"type": "namespace", "name": "n"}]),
            vec![],
        ),
    ];
    for (name, entries, want) in rows {
        let nested = json!({"type": "allowed_tools",
                            "allowed_tools": {"mode": "required", "tools": entries}});
        assert_eq!(allowed_by(&list(entries), &tools), want, "{name}: flat");
        assert_eq!(allowed_by(&nested, &tools), want, "{name}: nested");
    }
}

#[test]
fn a_list_is_read_by_its_mode_and_its_entries() {
    let entries = || json!([{"type": "function", "name": "look"}]);
    let flat =
        |mode: Value, tools: Value| json!({"type": "allowed_tools", "mode": mode, "tools": tools});
    let mut both_shapes = flat(json!("required"), entries());
    both_shapes["allowed_tools"] = json!({"mode": "auto", "tools": entries()});
    // Whether the list is well formed, and whether it demands a call.
    let rows = [
        ("required", flat(json!("required"), entries()), true, true),
        ("auto", flat(json!("auto"), entries()), true, false),
        ("unknown mode", flat(json!("some"), entries()), false, false),
        (
            "no mode",
            json!({"type": "allowed_tools", "tools": entries()}),
            false,
            false,
        ),
        (
            "no tools",
            json!({"type": "allowed_tools", "mode": "required"}),
            false,
            false,
        ),
        ("empty", flat(json!("required"), json!([])), false, false),
        ("both shapes: the nested one", both_shapes, true, false),
    ];
    for (name, choice, is_well_formed, is_required) in rows {
        let list = AllowedTools::of(&choice).expect(name);
        assert_eq!(list.is_well_formed(), is_well_formed, "{name}");
        assert_eq!(list.is_required(), is_required, "{name}");
    }
    for other in [json!("required"), json!({"type": "function", "name": "f"})] {
        assert!(AllowedTools::of(&other).is_none(), "{other}");
    }
}
