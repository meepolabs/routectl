use super::{MAX_WIRE_KEY_LEN, MAX_WIRE_PATH_DEPTH, MAX_WIRE_PATH_LEN, WirePath};

/// A path where each all-digit segment is an array index and every
/// other segment is an object key.
fn path_of(segments: &[&str]) -> WirePath {
    segments.iter().fold(WirePath::root(), |path, segment| {
        match segment.parse::<usize>() {
            Ok(index) => path.index(index),
            Err(_) => path.child(segment),
        }
    })
}

#[test]
fn keys_render_verbatim_only_when_identifier_shaped_outside_client_keyed_objects() {
    let at_cap = "k".repeat(MAX_WIRE_KEY_LEN);
    let over_cap = "k".repeat(MAX_WIRE_KEY_LEN + 1);
    let at_cap_expected = format!("/{at_cap}");
    let rows: [(&str, Vec<&str>, &str); 43] = [
        ("root", vec![], ""),
        ("schema key", vec!["max_tokens"], "/max_tokens"),
        (
            "nested schema keys and indices",
            vec!["messages", "0", "content", "1", "cache_control"],
            "/messages/0/content/1/cache_control",
        ),
        ("hyphenated key", vec!["anthropic-beta"], "/anthropic-beta"),
        ("email-like key", vec!["ops@example.com"], "/*"),
        (
            "api-key-like key",
            vec!["sk-ant-api03-Zx9yQ2wV8uT7sR6pO5nM4lK3"],
            "/*",
        ),
        (
            "key at the length cap",
            vec![at_cap.as_str()],
            at_cap_expected.as_str(),
        ),
        ("key over the length cap", vec![over_cap.as_str()], "/*"),
        ("leading digit", vec!["1st"], "/*"),
        ("empty key", vec![""], "/*"),
        ("whitespace", vec!["two words"], "/*"),
        ("control byte", vec!["a\nb"], "/*"),
        ("non ascii", vec!["caf\u{e9}"], "/*"),
        ("tilde and slash", vec!["a~b/c"], "/*"),
        (
            "key under metadata",
            vec!["metadata", "user_id"],
            "/metadata/*",
        ),
        (
            "key under client_metadata",
            vec!["client_metadata", "x-codex-installation-id"],
            "/client_metadata/*",
        ),
        (
            "property name under input_schema properties",
            vec!["tools", "0", "input_schema", "properties", "account_id"],
            "/tools/0/input_schema/properties/*",
        ),
        (
            "keyword under function parameters",
            vec!["tools", "0", "function", "parameters", "type"],
            "/tools/0/function/parameters/type",
        ),
        (
            "non-keyword key in a schema",
            vec!["tools", "0", "input_schema", "account_id"],
            "/tools/0/input_schema/*",
        ),
        (
            "keyword-named key below a non-keyword key",
            vec!["tools", "0", "input_schema", "x_vendor", "type"],
            "/tools/0/input_schema/*/*",
        ),
        (
            "property literally named additionalProperties",
            vec![
                "tools",
                "0",
                "input_schema",
                "properties",
                "additionalProperties",
            ],
            "/tools/0/input_schema/properties/*",
        ),
        (
            "keyword inside a property's schema",
            vec![
                "tools",
                "0",
                "input_schema",
                "properties",
                "account_id",
                "additionalProperties",
            ],
            "/tools/0/input_schema/properties/*/additionalProperties",
        ),
        (
            "keys of an instance-valued keyword",
            vec!["tools", "0", "input_schema", "default", "type"],
            "/tools/0/input_schema/default/*",
        ),
        (
            "keyword inside an items array schema",
            vec!["tools", "0", "input_schema", "items", "1", "type"],
            "/tools/0/input_schema/items/1/type",
        ),
        (
            "parameters outside tools is not a schema",
            vec!["parameters", "type"],
            "/parameters/type",
        ),
        (
            "key under tool_use input",
            vec!["messages", "1", "content", "0", "input", "path"],
            "/messages/1/content/0/input/*",
        ),
        (
            "key under function arguments",
            vec!["input", "2", "arguments", "query"],
            "/input/2/arguments/*",
        ),
        (
            "keyword under a structured-output schema",
            vec!["response_format", "json_schema", "schema", "type"],
            "/response_format/json_schema/schema/type",
        ),
        (
            "pattern-property regex under a structured-output schema",
            vec!["text", "format", "schema", "patternProperties", "a"],
            "/text/format/schema/patternProperties/*",
        ),
        (
            "key under a header map",
            vec!["headers", "x-team"],
            "/headers/*",
        ),
        (
            "parameters under legacy functions is a schema",
            vec!["functions", "0", "parameters", "properties", "account_id"],
            "/functions/0/parameters/properties/*",
        ),
        (
            "property name under a legacy output_format schema",
            vec!["output_format", "schema", "properties", "account_id"],
            "/output_format/schema/properties/*",
        ),
        (
            "property under a tool's input example",
            vec!["tools", "0", "input_examples", "1", "account_id"],
            "/tools/0/input_examples/1/*",
        ),
        (
            "non ascii key in a schema",
            vec!["tools", "0", "input_schema", "caf\u{e9}"],
            "/tools/0/input_schema/*",
        ),
        (
            "non ascii property name",
            vec!["tools", "0", "input_schema", "properties", "caf\u{e9}"],
            "/tools/0/input_schema/properties/*",
        ),
        (
            "empty key in a schema",
            vec!["tools", "0", "input_schema", ""],
            "/tools/0/input_schema/*",
        ),
        (
            "empty property name",
            vec!["tools", "0", "input_schema", "properties", ""],
            "/tools/0/input_schema/properties/*",
        ),
        (
            "keyword-cased key that is not a keyword",
            vec!["tools", "0", "input_schema", "Type"],
            "/tools/0/input_schema/*",
        ),
        (
            "required entry",
            vec!["tools", "0", "input_schema", "required", "0"],
            "/tools/0/input_schema/required/0",
        ),
        (
            "key inside an enum entry",
            vec!["tools", "0", "input_schema", "enum", "1", "account_id"],
            "/tools/0/input_schema/enum/1/*",
        ),
        (
            "$defs child name",
            vec!["tools", "0", "input_schema", "$defs", "Account"],
            "/tools/0/input_schema/$defs/*",
        ),
        (
            "keyword inside a $defs child",
            vec!["tools", "0", "input_schema", "$defs", "Account", "type"],
            "/tools/0/input_schema/$defs/*/type",
        ),
        (
            "Responses input items are not client-keyed",
            vec!["input", "0", "content"],
            "/input/0/content",
        ),
    ];

    for (name, segments, expected) in rows {
        let path = path_of(&segments);

        assert_eq!(path.as_str(), expected, "row {name}");
    }
}

#[test]
fn an_all_digit_object_key_never_renders_as_an_index() {
    let path = WirePath::root().child("x").child("0");

    assert_eq!(path.as_str(), "/x/*");
}

#[test]
fn a_key_someone_else_chose_never_renders() {
    let rows: [(&str, &str); 43] = [
        ("setting tag", "/tags/status"),
        ("setting label", "/labels/status"),
        ("tag in an unknown setting", "/zz/tags/status"),
        ("input that is no list", "/input/status"),
        (
            "annotations of a listed tool",
            "/output/0/tools/0/annotations/status",
        ),
        ("setting metadata", "/metadata/status"),
        ("tool metadata", "/tools/0/metadata/status"),
        ("item metadata", "/input/0/metadata/status"),
        ("reply item metadata", "/output/0/metadata/status"),
        ("client metadata", "/client_metadata/status"),
        ("token bias", "/logit_bias/status"),
        ("template arguments", "/chat_template_kwargs/status"),
        ("provider extras", "/provider_extras/status"),
        ("tool header", "/tools/0/headers/status"),
        ("extra header", "/extra_headers/status"),
        ("prompt variable", "/prompt/variables/status"),
        ("tool name in a toolset", "/tools/0/configs/status"),
        (
            "search result attribute",
            "/output/0/results/1/attributes/status",
        ),
        ("shell environment", "/input/0/action/env/status"),
        ("reply shell environment", "/output/0/action/env/status"),
        ("block arguments", "/messages/0/content/0/input/status"),
        ("reply block arguments", "/content/0/input/status"),
        ("item arguments", "/input/0/input/status"),
        ("reply item arguments", "/output/0/input/status"),
        (
            "chat custom arguments",
            "/messages/0/tool_calls/0/custom/input/status",
        ),
        (
            "chat reply arguments",
            "/choices/0/message/tool_calls/0/function/arguments/status",
        ),
        ("item output", "/input/0/output/status"),
        ("reply item output", "/output/0/output/status"),
        ("tool result", "/messages/0/content/0/content/status"),
        ("reply tool result", "/content/0/content/status"),
        ("tool message", "/messages/0/content/status"),
        ("tool example", "/tools/0/input_examples/0/status"),
        ("function example", "/functions/0/input_examples/0/status"),
        (
            "nested function example",
            "/tools/0/function/input_examples/0/status",
        ),
        (
            "camel case schema",
            "/tools/0/inputSchema/properties/status",
        ),
        (
            "tool output schema",
            "/tools/0/output_schema/properties/status",
        ),
        (
            "camel case output schema",
            "/tools/0/outputSchema/properties/status",
        ),
        (
            "schema of a tool in an item",
            "/input/0/tools/0/parameters/properties/status",
        ),
        (
            "schema of a tool in a namespace",
            "/tools/0/tools/0/parameters/properties/status",
        ),
        (
            "schema of a tool in a block",
            "/messages/0/content/0/tools/0/input_schema/status",
        ),
        ("answer schema", "/response_format/schema/properties/status"),
        ("answer schema member", "/response_format/schema/status"),
        (
            "configured answer schema",
            "/output_config/format/schema/properties/status",
        ),
    ];
    for (name, pointer) in rows {
        let segments: Vec<&str> = pointer.split('/').skip(1).collect();
        let (parent, _) = pointer.rsplit_once('/').unwrap_or_default();

        let path = path_of(&segments);

        assert_eq!(path.as_str(), format!("{parent}/*"), "row {name}");
        assert_eq!(
            path.child("type").as_str().rsplit('/').next(),
            Some(if parent.ends_with("properties") {
                "type"
            } else {
                "*"
            }),
            "row {name}"
        );
    }
}

#[test]
fn the_keys_of_a_listed_element_stay_open() {
    let rows = [
        "/output/0/status",
        "/output/0/content/0/annotations",
        "/input/0/output/0/detail",
        "/messages/0/content/0/content/0/source/media_type",
        "/content/0/source/type",
        "/choices/0/message/tool_calls/0/function/name",
        "/tools/0/function/strict",
        "/response_format/json_schema/strict",
        "/input/0/action/type",
        "/usage/input_tokens",
    ];
    for pointer in rows {
        let segments: Vec<&str> = pointer.split('/').skip(1).collect();

        assert_eq!(path_of(&segments).as_str(), pointer);
    }
}

#[test]
fn masking_reaches_every_depth_below_a_client_keyed_object() {
    let path = path_of(&["metadata", "a", "0", "b"]);

    assert_eq!(path.as_str(), "/metadata/*/0/*");
}

#[test]
fn depth_is_capped() {
    let segments = ["a"; MAX_WIRE_PATH_DEPTH + 3];

    let path = WirePath::from_segments(segments);

    assert_eq!(path.depth(), MAX_WIRE_PATH_DEPTH);
    assert_eq!(path.as_str(), "/a/a/a/a/a/a/a/a");
    assert!(path.is_coarsened());
}

#[test]
fn a_pointer_inside_its_bounds_is_not_coarsened() {
    let path = WirePath::from_segments(["a"; MAX_WIRE_PATH_DEPTH]);

    assert!(!path.is_coarsened());
}

#[test]
fn only_indices_and_masked_keys_are_wildcard_segments() {
    let path = WirePath::root().child("tools").index(3).child("a b");

    let flags: Vec<bool> = (0..4).map(|i| path.is_wildcard_segment(i)).collect();

    assert_eq!(path.as_str(), "/tools/3/*");
    assert_eq!(flags, [false, true, true, false]);
}

#[test]
fn length_is_capped_and_seals_the_pointer() {
    let wide = "k".repeat(MAX_WIRE_KEY_LEN);
    let segments = [wide.as_str(); MAX_WIRE_PATH_DEPTH];

    let path = WirePath::from_segments(segments);

    assert!(
        path.as_str().len() <= MAX_WIRE_PATH_LEN,
        "{}",
        path.as_str().len()
    );
    assert_eq!(path.depth(), MAX_WIRE_PATH_DEPTH - 1);
    assert!(path.is_coarsened());
}

#[test]
fn pattern_renders_indices_and_masked_keys_as_wildcards() {
    let rows: [(&str, WirePath, &str); 5] = [
        ("root", WirePath::root(), ""),
        (
            "an index",
            WirePath::root().child("messages").index(7).child("x"),
            "/messages/*/x",
        ),
        (
            "nested indices",
            WirePath::root().child("a").index(0).child("b").index(12),
            "/a/*/b/*",
        ),
        (
            "a masked key",
            WirePath::root().child("metadata").child("owner"),
            "/metadata/*",
        ),
        (
            "an all-digit object key",
            WirePath::root().child("x").child("0"),
            "/x/*",
        ),
    ];
    for (name, path, expected) in rows {
        assert_eq!(path.pattern(), expected, "row {name}");
    }
}

#[test]
fn segments_iterate_rendered_values() {
    let path = path_of(&["tools", "1", "a/b"]);

    assert_eq!(path.segments().collect::<Vec<_>>(), ["tools", "1", "*"]);
    assert_eq!(WirePath::root().segments().count(), 0);
}

#[test]
fn everything_below_a_masked_key_stays_masked() {
    let long = "internal_chat_message_metadata_passthrough";
    for key in [long, "two words", "7", ""] {
        let path = WirePath::root()
            .child("input")
            .index(0)
            .child(key)
            .child("status")
            .child("type");

        assert_eq!(path.as_str(), "/input/0/*/*/*", "{key:?}");
    }
}
