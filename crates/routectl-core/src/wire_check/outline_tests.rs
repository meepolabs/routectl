use serde_json::{Map, Value, json};

use super::bodies::{body_of, ordinary_session};
use super::{
    MAX_OUTLINE_BODY_LEN, MAX_OUTLINE_DEPTH, MAX_OUTLINE_LEN, MAX_OUTLINE_NODES, OutlineError,
    outline, words,
};
use crate::wire_check::lane::IngressDialect::{self, Anthropic, Chat, Responses};

fn text_of(body: &Value, dialect: IngressDialect) -> String {
    outline(body.to_string().as_bytes(), dialect)
        .unwrap_or_else(|e| panic!("no outline: {e:?}"))
        .as_str()
        .to_owned()
}

fn error_of(body: &[u8]) -> OutlineError {
    match outline(body, Anthropic) {
        Ok(made) => panic!("an outline of {} bytes", made.size()),
        Err(error) => error,
    }
}

/// `text` holds `line` as one whole line.
fn assert_line(text: &str, line: &str) {
    assert!(
        text.lines().any(|l| l == line),
        "no line {line:?} in\n{text}"
    );
}

/// The line of the one message `message`, without its number and size.
fn shape_of(message: &Value, dialect: IngressDialect) -> String {
    let key = if dialect == Responses {
        "input"
    } else {
        "messages"
    };
    let text = text_of(&json!({key: [message]}), dialect);
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("- 1 "))
        .unwrap_or_else(|| panic!("no shape in\n{text}"));
    line.split_once('~')
        .map_or(line, |(shape, _)| shape)
        .to_owned()
}

#[test]
fn each_format_has_its_whole_outline() {
    let rows = [
        (Anthropic, include_str!("outline_samples/anthropic.txt")),
        (Chat, include_str!("outline_samples/chat.txt")),
        (Responses, include_str!("outline_samples/responses.txt")),
    ];
    for (dialect, expected) in rows {
        assert_eq!(text_of(&body_of(dialect), dialect), expected, "{dialect:?}");
    }
}

#[test]
fn the_size_is_that_of_the_text_and_debug_shows_neither() {
    let made = outline(br#"{"model":"m"}"#, Chat).expect("an outline");

    assert_eq!(made.size(), made.as_str().len());
    assert_eq!(format!("{made:?}"), "RequestOutline { .. }");
}

#[test]
fn a_message_is_described_by_role_kinds_and_known_members() {
    let rows = [
        (
            "text content",
            Anthropic,
            json!({"role": "user", "content": "a"}),
            "user(string)",
        ),
        ("no content", Anthropic, json!({"role": "user"}), "user"),
        (
            "null content",
            Chat,
            json!({"role": "assistant", "content": null}),
            "assistant(null)",
        ),
        (
            "empty blocks",
            Anthropic,
            json!({"role": "user", "content": []}),
            "user[]",
        ),
        (
            "one string in a list",
            Anthropic,
            json!({"role": "user", "content": ["a"]}),
            "user[string]",
        ),
        (
            "numeric content",
            Chat,
            json!({"role": "user", "content": 7}),
            "user(number)",
        ),
        (
            "unlisted role",
            Chat,
            json!({"role": "acme_internal", "content": "a"}),
            "other(string)",
        ),
        ("numeric role", Chat, json!({"role": 7}), "other"),
        ("neither role nor type", Responses, json!({}), "untyped"),
        ("not an object", Chat, json!("a"), "string"),
        (
            "unlisted item type",
            Responses,
            json!({"type": "sk_live_abc"}),
            "other",
        ),
        (
            "equal neighbours are counted",
            Anthropic,
            json!({"role": "user", "content": [
                {"type": "text", "text": "a"}, {"type": "text", "text": "b"},
                {"type": "image", "source": {"type": "url"}}, {"type": "text", "text": "c"}]}),
            "user[text x2,image{source:url},text]",
        ),
        (
            "unlisted members are counted",
            Anthropic,
            json!({"role": "user", "content": [{"type": "text", "zz_a": 1, "zz_b": 2,
                                                "cache_control": {"type": "ephemeral"}}]}),
            "user[text{cache_control:ephemeral,+2}]",
        ),
        (
            "nested result blocks",
            Anthropic,
            json!({"role": "user", "content": [{"type": "tool_result", "content": [
                {"type": "text"}, {"type": "acme_internal"}]}]}),
            "user[tool_result[text,other]]",
        ),
    ];
    for (name, dialect, message, expected) in rows {
        assert_eq!(shape_of(&message, dialect), expected, "row {name}");
    }
}

#[test]
fn blocks_past_the_eighth_group_are_counted() {
    let blocks: Vec<Value> = (0..20)
        .map(|n| json!({"type": if n % 2 == 0 { "text" } else { "thinking" }}))
        .collect();

    let shape = shape_of(&json!({"role": "user", "content": blocks}), Anthropic);

    assert_eq!(
        shape,
        format!("user[{},+12 more]", ["text,thinking"; 4].join(","))
    );
}

#[test]
fn a_setting_shows_its_name_by_the_path_rule_and_no_value() {
    let text = text_of(
        &json!({"zz_new": 5, "two words": 1, "ops@example.com": true, "7": 2, "stream": false,
                "nothing": null, "zz_bag": {"format": "x", "zz": 1}, "metadata": {"format": "x"}}),
        Chat,
    );

    assert_line(&text, "- boolean: stream");
    assert_line(&text, "- number: zz_new");
    assert_line(&text, "- null: nothing");
    assert_line(&text, "- object: metadata{+1} zz_bag{format,+1}");
    assert_line(&text, "- unnamed: 3");
}

#[test]
fn a_listed_word_the_client_chose_as_a_key_is_counted() {
    // Listed members, a listed kind and the name of a message's content;
    // here each is a word of the client's own.
    let own = json!({"format": {"type": "text"}, "ttl": 1, "type": "text", "content": "a"});
    let rows = [
        (
            "metadata",
            json!({"metadata": own}),
            "- object: metadata{+4}",
        ),
        (
            "client metadata",
            json!({"client_metadata": own}),
            "- object: client_metadata{+4}",
        ),
        ("headers", json!({"headers": own}), "- object: headers{+4}"),
        (
            "listed headers",
            json!({"headers": [own]}),
            "- array: headers[object]",
        ),
        (
            "variables",
            json!({"prompt": {"variables": own}}),
            "- object: prompt{variables{+4}}",
        ),
        (
            "answer schema",
            json!({"output_format": {"schema": own}}),
            "- object: output_format{schema}",
        ),
        (
            "answer schema in the format",
            json!({"response_format": {"type": "json_object", "schema": own}}),
            "- object: response_format:json_object{schema}",
        ),
        (
            "function example",
            json!({"functions": [{"input_examples": [own]}]}),
            "- function-1 untyped {input_examples[object]}",
        ),
        (
            "tool output",
            json!({"input": [{"type": "function_call_output", "output": own}]}),
            "- 1 function_call_output{output{+4}}~1-255",
        ),
        (
            "tool output in a list",
            json!({"input": [{"type": "function_call_output", "output": [own]}]}),
            "- 1 function_call_output{output[text(string){ttl,format:text}]}~1-255",
        ),
        (
            "tool headers",
            json!({"tools": [{"type": "mcp", "headers": own}]}),
            "- tool-1 mcp {headers{+4}}",
        ),
        (
            "tool example",
            json!({"tools": [{"type": "custom", "input_examples": [own]}]}),
            "- tool-1 custom {input_examples[object]}",
        ),
    ];
    for (name, body, expected) in rows {
        let text = text_of(&body, Responses);

        assert!(text.lines().any(|l| l == expected), "row {name}: {text}");
    }
    let open = text_of(
        &json!({"zz": {"format": {"type": "text"}, "ttl": 1}}),
        Responses,
    );
    assert_line(&open, "- object: zz{format:text,ttl}");
}

#[test]
fn a_tool_choice_shows_its_form_and_names_no_tool() {
    let entries = json!([
        {"type": "function", "name": "zq7x_one"},
        {"type": "function", "function": {"name": "zq7x_two"}},
        {"type": "custom", "custom": {"name": "zq7x_three"}},
        {"type": "mcp", "server_label": "zq7x_server", "name": "zq7x_four"},
        {"type": "web_search"}
    ]);
    let list =
        "mode,tools[function,function{function{}},custom{custom{}},mcp{server_label},web_search]";
    let allowed = json!({"mode": "auto", "tools": entries});
    let rows = [
        (
            "flat list",
            json!({"type": "allowed_tools", "mode": "auto", "tools": entries}),
            format!(":allowed_tools{{{list}}}"),
        ),
        (
            "nested list",
            json!({"type": "allowed_tools", "allowed_tools": allowed}),
            format!(":allowed_tools{{allowed_tools{{{list}}}}}"),
        ),
        (
            "a server's tools",
            json!({"type": "mcp", "server_label": "zq7x_server", "name": "zq7x_four"}),
            ":mcp{server_label}".to_owned(),
        ),
    ];
    for (name, choice, expected) in rows {
        let text = text_of(&json!({"tool_choice": choice}), Chat);

        let line = format!("- object: tool_choice{expected}");
        assert!(text.lines().any(|l| l == line), "row {name}: {text}");
        assert!(!text.contains("zq7x"), "row {name}: {text}");
    }
}

#[test]
fn a_large_setting_shows_a_size_range() {
    let text = text_of(&json!({"zz_big": "a".repeat(5000), "zz_small": "a"}), Chat);

    assert_line(&text, "- string: zz_big~4K-16K zz_small");
}

#[test]
fn sizes_are_ranges_with_inclusive_lower_bounds() {
    // The size of a string is that of its text.
    let rows = [
        (0, "0"),
        (1, "1-255"),
        (255, "1-255"),
        (256, "256-1K"),
        (1023, "256-1K"),
        (1024, "1K-4K"),
        (4096, "4K-16K"),
        (16_384, "16K-64K"),
        (65_536, "64K-256K"),
        (262_144, "256K-1M"),
        (1_048_576, "1M-2M"),
    ];
    for (len, expected) in rows {
        let text = text_of(&json!({"messages": ["a".repeat(len)]}), Chat);

        assert_line(&text, &format!("- 1 string~{expected}"));
    }
}

#[test]
fn a_tool_is_numbered_with_its_kind_sizes_and_known_members() {
    let rows = [
        ("no type", json!({"name": "a"}), "untyped"),
        ("unlisted type", json!({"type": "acme_internal"}), "other"),
        ("numeric type", json!({"type": 5}), "other"),
        ("not an object", json!([1]), "array"),
        (
            "flat",
            json!({"type": "function", "description": "a", "parameters": {"type": "object"},
                   "strict": true, "zz": 1}),
            "function description~1-255 schema~1-255 {strict,+1}",
        ),
        (
            "nested",
            json!({"type": "function", "function": {"description": "a", "strict": true, "zz": 1}}),
            "function description~1-255 {strict,+1}",
        ),
        (
            "either schema spelling",
            json!({"inputSchema": {"type": "object"}}),
            "untyped schema~1-255",
        ),
    ];
    for (name, tool, expected) in rows {
        let text = text_of(&json!({"tools": [tool]}), Anthropic);

        assert!(
            text.lines().any(|l| l == format!("- tool-1 {expected}")),
            "row {name}: {text}"
        );
    }
}

#[test]
fn equal_neighbouring_tools_share_a_line_and_kinds_are_totalled() {
    let plain = json!({"name": "a"});
    let search = json!({"type": "web_search"});

    let text = text_of(
        &json!({"tools": [plain, plain, plain, search, plain]}),
        Anthropic,
    );

    assert_line(&text, "tools: 5");
    assert_line(&text, "- kinds: untyped x4,web_search");
    assert_line(&text, "- tool-1 to tool-3 untyped");
    assert_line(&text, "- tool-4 web_search");
    assert_line(&text, "- tool-5 untyped");
}

#[test]
fn the_order_names_shapes_by_number_and_compresses_repeats() {
    let user = json!({"role": "user"});
    let call = json!({"role": "assistant"});
    let system = json!({"role": "system"});
    let pick = |order: &[usize]| -> Vec<Value> {
        order
            .iter()
            .filter_map(|n| [&user, &call, &system].get(*n).map(|m| (*m).clone()))
            .collect()
    };
    let rows: [(&str, &[usize], &str); 5] = [
        ("distinct", &[0, 1, 2], "1 2 3"),
        ("a pair stays as it is", &[0, 0, 1], "1 1 2"),
        ("a run", &[0, 1, 1, 1], "1 2x3"),
        ("alternating", &[2, 0, 1, 0, 1, 0, 1, 2], "1 (2 3)x3 1"),
        ("a group of three", &[0, 1, 2, 0, 1, 2], "(1 2 3)x2"),
    ];
    for (name, order, expected) in rows {
        let text = text_of(&json!({"messages": pick(order)}), Chat);

        assert_eq!(text.lines().last(), Some(expected), "row {name}: {text}");
    }
}

#[test]
fn every_listed_word_is_shown_as_itself() {
    for word in words::KINDS.iter().copied().flatten() {
        assert_eq!(shape_of(&json!({"type": word}), Responses), *word);
    }
    for word in words::ROLES {
        assert_eq!(shape_of(&json!({"role": word}), Chat), *word);
    }
}

#[test]
fn the_lists_hold_the_words_the_request_types_model() {
    let kinds: Vec<&str> = words::KINDS.iter().copied().flatten().copied().collect();
    let modeled = crate::content_part_de::SHAPES
        .iter()
        .map(|(tag, _)| *tag)
        .chain(
            crate::tool_def::RESPONSES_HOSTED_WEB_SEARCH_TYPES
                .iter()
                .copied(),
        );
    let missing: Vec<&str> = modeled.filter(|word| !kinds.contains(word)).collect();
    assert!(missing.is_empty(), "{missing:?}");

    let known = |name: &&str| {
        words::CONTENT_MEMBERS.contains(name)
            || words::USUAL_CONTENT_MEMBERS.contains(name)
            || ["type", "role", "content"].contains(name)
    };
    let missing: Vec<&str> = crate::message_extras::MESSAGE_MEMBERS
        .into_iter()
        .filter(|name| !known(name))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

#[test]
fn a_body_that_is_not_an_object_of_json_has_no_outline() {
    let rows: [(&str, &[u8]); 9] = [
        ("empty", b""),
        ("cut", br#"{"model":"m""#),
        ("array", b"[]"),
        ("string", br#""a""#),
        ("trailing text", br"{} x"),
        ("invalid utf-8", b"{\"a\":\"\xff\"}"),
        ("lone surrogate", br#"{"a":"\ud800"}"#),
        ("number out of range", br#"{"a":1e999}"#),
        ("closers only", b"]]}}"),
    ];
    for (name, body) in rows {
        assert_eq!(error_of(body), OutlineError::NotJsonObject, "row {name}");
    }
}

#[test]
fn a_body_is_read_up_to_the_size_limit_and_not_past_it() {
    let body = |len: usize| {
        let frame = br#"{"user":""}"#.len();
        format!(r#"{{"user":"{}"}}"#, "a".repeat(len - frame)).into_bytes()
    };
    let at = body(MAX_OUTLINE_BODY_LEN);
    assert_eq!(at.len(), MAX_OUTLINE_BODY_LEN);

    assert!(outline(&at, Chat).is_ok());
    assert_eq!(
        error_of(&body(MAX_OUTLINE_BODY_LEN + 1)),
        OutlineError::TooLarge
    );
}

#[test]
fn nesting_is_read_up_to_the_depth_limit_and_not_past_it() {
    for (open, close) in [("[", "]"), (r#"{"a":"#, "}")] {
        let body = |depth: usize| {
            let core = if open == "[" { "" } else { "1" };
            format!(
                r#"{{"a":{}{core}{}}}"#,
                open.repeat(depth - 1),
                close.repeat(depth - 1)
            )
        };

        assert!(
            outline(body(MAX_OUTLINE_DEPTH).as_bytes(), Chat).is_ok(),
            "{open}"
        );
        for depth in [MAX_OUTLINE_DEPTH + 1, 200, 100_000] {
            assert_eq!(
                error_of(body(depth).as_bytes()),
                OutlineError::TooDeep,
                "{open} {depth}"
            );
        }
    }
}

#[test]
fn brackets_and_commas_inside_a_string_do_not_count() {
    let text = format!(r#"\"{}\\"#, "[{,".repeat(MAX_OUTLINE_NODES));

    let made = outline(format!(r#"{{"user":"{text}"}}"#).as_bytes(), Chat);

    assert!(made.is_ok(), "{made:?}");
}

#[test]
fn values_are_read_up_to_the_node_limit_and_not_past_it() {
    // The object and the array are two of the values.
    let body = |nodes: usize| json!({"stop": vec![0; nodes - 2]}).to_string();

    assert!(outline(body(MAX_OUTLINE_NODES).as_bytes(), Chat).is_ok());
    assert_eq!(
        error_of(body(MAX_OUTLINE_NODES + 1).as_bytes()),
        OutlineError::TooManyNodes
    );
}

/// `count` messages, no two neighbours or near groups alike.
fn restless(count: usize) -> Vec<Value> {
    let mut state = 7_usize;
    (0..count)
        .map(|_| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345) % 2_147_483_648;
            let role = if (state / 64).is_multiple_of(2) {
                "user"
            } else {
                "assistant"
            };
            json!({"role": role, "content": "a".repeat(1 << (2 * (state / 1024 % 6)))})
        })
        .collect()
}

/// `count` tools, no two neighbours alike.
fn uneven_tools(count: usize) -> Vec<Value> {
    (0..count)
        .map(|n| {
            let size = if n % 2 == 0 { 300 } else { 1500 };
            json!({"name": format!("t{n}"), "description": "a".repeat(size),
                   "input_schema": {"type": "object"}})
        })
        .collect()
}

fn assert_whole_lines_of(cut: &str, notice: &str) {
    assert!(cut.len() <= MAX_OUTLINE_LEN, "{} bytes", cut.len());
    assert!(
        cut.lines().any(|l| l.contains(notice)),
        "no {notice:?} in\n{cut}"
    );
}

#[test]
fn the_middle_of_the_order_is_cut_first() {
    let messages = restless(3000);
    let tools = uneven_tools(10);
    let few = text_of(&json!({"messages": messages, "tools": tools}), Anthropic);

    assert_whole_lines_of(&few, "messages cut]");
    assert!(
        !few.contains("tools cut]") && !few.contains("shapes cut]"),
        "{few}"
    );
    assert_line(&few, "- tool-10 untyped description~1K-4K schema~1-255");
    let order: Vec<&str> = few.lines().skip_while(|l| *l != "order").skip(1).collect();
    assert!(
        !order.first().expect("a first line").starts_with('['),
        "{few}"
    );
    assert!(
        !order.last().expect("a last line").starts_with('['),
        "{few}"
    );
    assert!(
        few.len() > MAX_OUTLINE_LEN - 200,
        "room left: {}",
        few.len()
    );
    let whole = expanded_order(&order);
    assert_eq!(whole, 3000, "{few}");
}

/// How many messages the lines of an order stand for, the cut ones included.
fn expanded_order(lines: &[&str]) -> usize {
    lines
        .iter()
        .map(|line| match line.strip_prefix('[') {
            Some(cut) => cut
                .split(' ')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            None => counted(line),
        })
        .sum()
}

fn counted(line: &str) -> usize {
    let mut total = 0;
    let mut group = None;
    for token in line.split(' ') {
        let (body, times) = token.split_once('x').unwrap_or((token, "1"));
        let times: usize = times.parse().unwrap_or(0);
        if body.starts_with('(') {
            group = Some(1);
        } else if let Some(size) = group {
            if body.ends_with(')') {
                total += (size + 1) * times;
                group = None;
            } else {
                group = Some(size + 1);
            }
        } else {
            total += times;
        }
    }
    total
}

#[test]
fn tool_details_are_cut_after_the_order_and_the_kinds_stay() {
    let mut tools = uneven_tools(200);
    tools.push(json!({"type": "web_search"}));

    let text = text_of(
        &json!({"messages": restless(3000), "tools": tools}),
        Anthropic,
    );

    assert_whole_lines_of(&text, "messages cut]");
    assert_whole_lines_of(&text, "tools cut]");
    assert!(!text.contains("shapes cut]"), "{text}");
    let whole = |line: &str| line.ends_with(" schema~1-255");
    let shown: Vec<&str> = text.lines().filter(|l| l.starts_with("- tool-")).collect();
    assert!(
        !shown.is_empty() && shown.iter().all(|l| whole(l)),
        "{text}"
    );
    assert_line(&text, "tools: 201");
    assert_line(&text, "- kinds: untyped x200,web_search");
}

#[test]
fn no_body_makes_the_text_longer_than_its_limit() {
    let names: Map<String, Value> = (0..3000)
        .map(|n| {
            (
                format!("setting_with_a_long_name_{n}"),
                json!({"type": "json_schema"}),
            )
        })
        .collect();
    let every_member: Map<String, Value> = words::CONTENT_MEMBERS
        .iter()
        .map(|name| {
            (
                (*name).to_owned(),
                json!([{"type": "web_search_result_location"}]),
            )
        })
        .collect();
    let shapes: Vec<Value> = (0..3000)
        .map(|n| {
            let mut message = every_member.clone();
            if n % 2 == 0 {
                message.clear();
            }
            message.insert("zz".into(), json!(1));
            for extra in 0..n {
                if extra < 40 {
                    message.insert(format!("zz{extra}"), json!(1));
                }
            }
            message.insert("content".into(), json!([{"type": "text"}, every_member]));
            Value::Object(message)
        })
        .take(400)
        .collect();
    let mut body = names;
    let mut kinds: Vec<&str> = words::KINDS.iter().copied().flatten().copied().collect();
    kinds.sort_by_key(|word| std::cmp::Reverse(word.len()));
    let tools: Vec<Value> = kinds.iter().map(|word| json!({"type": word})).collect();
    body.insert("tools".into(), json!(tools));
    body.insert("functions".into(), json!(tools));
    body.insert("system".into(), json!([every_member, every_member]));
    body.insert("messages".into(), json!(shapes));

    let text = text_of(&Value::Object(body), Anthropic);

    for notice in ["settings cut]", "tools cut]", "shapes cut]"] {
        assert_whole_lines_of(&text, notice);
    }
}

#[test]
fn many_equal_messages_are_one_line_until_there_are_too_many_values() {
    let body = |count: usize| json!({"messages": vec![json!({"role": "user"}); count]});

    let text = text_of(&body(40_000), Anthropic);

    assert_eq!(text.lines().last(), Some("1x40000"));
    assert_eq!(
        error_of(body(100_000).to_string().as_bytes()),
        OutlineError::TooManyNodes
    );
}

/// `inner` as the value the JSON library takes apart once more when it is
/// built with its `raw_value` feature.
fn json_in_a_string(inner: &str) -> String {
    json!({"$serde_json::private::RawValue": inner}).to_string()
}

#[test]
fn json_the_parser_takes_out_of_a_string_counts_against_the_limits() {
    let list = |values: usize| format!("[{}0]", "0,".repeat(values - 1));
    let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let body = |inner: &str| format!(r#"{{"stop":{}}}"#, json_in_a_string(inner));

    // Control: this build has the feature.
    let made = outline(body("[1,2]").as_bytes(), Chat).expect("an outline");
    assert_line(made.as_str(), "- array: stop[number x2]");

    assert!(outline(body(&list(MAX_OUTLINE_NODES - 2)).as_bytes(), Chat).is_ok());
    assert!(outline(body(&nested(MAX_OUTLINE_DEPTH - 1)).as_bytes(), Chat).is_ok());
    let rows = [
        (
            "one value too many",
            list(MAX_OUTLINE_NODES - 1),
            OutlineError::TooManyNodes,
        ),
        (
            "as many as fit",
            list(1_000_000),
            OutlineError::TooManyNodes,
        ),
        (
            "one level too deep",
            nested(MAX_OUTLINE_DEPTH),
            OutlineError::TooDeep,
        ),
        (
            "as deep as the parser goes",
            nested(127),
            OutlineError::TooDeep,
        ),
    ];
    for (name, inner, expected) in rows {
        assert_eq!(error_of(body(&inner).as_bytes()), expected, "row {name}");
    }
}

#[test]
fn a_shortened_description_says_how_many_members_it_leaves_out() {
    let wide = |n: usize| {
        json!([{"type": "web_search_tool_result", "title": "a", "detail": "a"},
                                 {"type": "web_search_tool_result", "title": "a", "status": "a"}, n])
    };
    let block = json!({"type": "tool_result", "annotations": wide(1), "citations": wide(2),
                       "output": wide(3), "summary": wide(4)});
    let tools = json!([{"type": "web_search_tool_result", "strict": 1}, {"strict": 1}]);
    let long: Vec<Value> = (0..20)
        .map(|n| json!({"type": "web_search_20250305", "zz": n % 2 == 0}))
        .collect();
    let message = text_of(
        &json!({"messages": [{"role": "user", "content": [block]}]}),
        Anthropic,
    );
    let tool = text_of(
        &json!({"tools": [{"type": "function", "function": {
            "description": "a", "tools": long_list(), "filters": long_list(), "zz": tools}}]}),
        Chat,
    );
    let setting = text_of(
        &json!({"zz": {"tools": long_list(), "edits": long_list(), "a": long}}),
        Chat,
    );

    assert_line(&message, "- 1 user[tool_result] [7 members cut]~256-1K");
    assert_line(&tool, "- tool-1 function description~1-255 [5 members cut]");
    assert_line(&setting, "- object: zz [3 members cut]~1K-4K");
}

/// Elements whose description is longer than half a line's bound.
fn long_list() -> Value {
    let element = |n: usize| json!({"type": "web_search_result_location", "strict": vec![json!({"type": "web_search_preview_2025_03_11"}); n]});
    json!([element(1), element(2), element(3), element(4)])
}

#[test]
fn the_last_of_two_equal_keys_counts() {
    let made = outline(br#"{"stream":true,"stream":"a"}"#, Chat).expect("an outline");

    assert_line(made.as_str(), "- string: stream");
}

/// The longest a query encodes `text`: every byte outside the unreserved set
/// as three characters.
fn percent_encoded_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => 1,
            _ => 3,
        })
        .sum()
}

#[test]
fn an_ordinary_session_fits_a_link() {
    let body = ordinary_session();
    assert_eq!(
        body.pointer("/messages")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(100)
    );
    assert_eq!(
        body.pointer("/tools")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(20)
    );

    let text = text_of(&body, Anthropic);

    let encoded = percent_encoded_len(&text);
    assert!(!text.contains(" cut]"), "{text}");
    assert!(encoded < 4000, "{encoded} characters\n{text}");
}
