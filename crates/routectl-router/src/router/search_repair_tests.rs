//! What leaving a hosted web search out removes from a request, and where it
//! says the client's body held it.

use std::sync::Arc;

use routectl_core::CustomTool;
use routectl_core::schema::{ResponsesNamespaceContainer, ResponsesUnnamedMember};
use routectl_core::wire_check::{EgressKind, IngressDialect, IngressWire};

use super::*;
use crate::config::Config;
use crate::resolved::ResolvedModel;

fn shell() -> ToolDef {
    let declared = json!({"type": "function", "name": "shell", "parameters": {}});
    ToolDef::Custom(CustomTool::from_responses_function(&declared).expect("a function"))
}

fn search() -> Value {
    json!({"type": "web_search"})
}

fn req(tools: Vec<ToolDef>, choice: Value) -> ChatRequest {
    ChatRequest {
        tools: Some(tools),
        tool_choice: (!choice.is_null()).then_some(choice),
        ..Default::default()
    }
}

/// `req` as a client of `dialect` sent it to a target of the same format, with
/// the pointer and kind of each edit declared while its search is left out.
fn declared(mut req: ChatRequest, dialect: IngressDialect) -> Vec<(String, EditKind)> {
    let (format, egress) = match dialect {
        IngressDialect::Anthropic => ("anthropic-messages", EgressKind::AnthropicApi),
        _ => ("openai-responses", EgressKind::OpenaiResponses),
    };
    let auth = if dialect == IngressDialect::Anthropic {
        "x-api-key"
    } else {
        "bearer"
    };
    let config: Config = toml::from_str(&format!(
        "[providers.p]\nformat = \"{format}\"\nbase_url = \"https://a.test\"\n\
         credential = \"literal:k\"\nauth = \"{auth}\"\n"
    ))
    .expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let provider = Arc::new(super::super::probe_test_support::OkProvider {
        count_calls: 0.into(),
    });
    let model = Arc::new(ResolvedModel::new("m", "p", provider, "wire"));
    router.install_resolved_models([("m".to_string(), model)].into());
    let target = &router.dispatch_chain("m", None).expect("a chain")[0];
    assert_eq!(target.egress_kind, Some(egress), "premise");
    let before = req.routectl_internal.declared_edits.len();
    req.routectl_internal.ingress_wire = Some(IngressWire {
        dialect,
        client_version: None,
        bytes: Vec::new().into(),
    });

    assert!(leave_out_and_declare(
        target,
        &mut req,
        EditSite::FieldRepair
    ));

    let edits = &req.routectl_internal.declared_edits[before..];
    edits
        .iter()
        .map(|edit| (edit.path().to_string(), edit.kind()))
        .collect()
}

#[test]
fn a_choice_keeps_only_what_it_says_about_other_tools() {
    let flat =
        |mode: &str, tools: Value| json!({"type": "allowed_tools", "mode": mode, "tools": tools});
    let nested = |tools: Value| json!({"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": tools}});
    let function = json!({"type": "function", "name": "shell"});
    let both = json!([search(), function]);
    let one = json!([function]);
    let beside = vec![shell(), ToolDef::Other(search())];
    let alone = vec![ToolDef::Other(search())];
    let rows = [
        (
            "flat list",
            beside.clone(),
            flat("required", both.clone()),
            flat("required", one.clone()),
        ),
        ("nested list", beside.clone(), nested(both), nested(one)),
        (
            "list of search alone",
            beside.clone(),
            flat("auto", json!([search()])),
            json!({"type": "none"}),
        ),
        ("auto", beside.clone(), json!("auto"), json!("auto")),
        ("a named function", beside, function.clone(), function),
        (
            "forbidden, search alone",
            alone.clone(),
            json!({"type": "none"}),
            Value::Null,
        ),
        ("no choice", alone, Value::Null, Value::Null),
    ];
    for (name, tools, choice, want) in rows {
        let kept = tools.len() - 1;
        let mut req = req(tools, choice);

        assert!(leave_out_search(&mut req, true), "{name}");

        assert_eq!(req.tool_choice.unwrap_or_default(), want, "{name}");
        assert_eq!(req.tools.map_or(0, |tools| tools.len()), kept, "{name}");
    }
}

#[test]
fn a_request_without_a_hosted_search_is_untouched() {
    let own = json!({"type": "function", "name": "web_search", "parameters": {}});
    let own = ToolDef::Custom(CustomTool::from_responses_function(&own).expect("a function"));
    let choice = json!({"type": "function", "name": "web_search"});
    let mut req = req(vec![own], choice.clone());

    assert!(!leave_out_search(&mut req, true));

    assert_eq!(req.tools.map(|tools| tools.len()), Some(1));
    assert_eq!(req.tool_choice, Some(choice));
}

/// An item of the conversation so far, which declares no tool.
fn past_item() -> Value {
    json!({"type": "tool_search_output", "tools": [search()]})
}

/// The client sent `[search, container[search, file_search], shell, search]`
/// and an `additional_tools` item, after one message, that holds a search too.
fn declared_everywhere() -> ChatRequest {
    let file = json!({"type": "file_search"});
    let mut req = req(
        vec![
            ToolDef::Other(search()),
            ToolDef::Other(search()),
            ToolDef::Other(file.clone()),
            shell(),
            ToolDef::Other(search()),
        ],
        Value::Null,
    );
    let internal = &mut req.routectl_internal;
    let namespaces = &mut internal.responses_namespaces;
    namespaces.containers.push(ResponsesNamespaceContainer {
        index: 1,
        raw: json!({"type": "namespace", "name": "n", "tools": [search(), file]}),
    });
    namespaces.unnamed_members = vec![
        ResponsesUnnamedMember {
            occurrence: 1,
            raw: search(),
        },
        ResponsesUnnamedMember {
            occurrence: 0,
            raw: file,
        },
    ];
    let item = |item| ResponsesPassthroughItem {
        modeled_prefix: 1,
        item,
    };
    internal.responses_input_passthrough = vec![
        item(json!({"type": "additional_tools", "tools": [
            {"type": "function", "name": "f"}, search(),
            {"type": "namespace", "name": "o", "tools": [search()]}]})),
        item(past_item()),
    ];
    req
}

#[test]
fn a_search_is_removed_wherever_a_responses_client_declared_it() {
    let mut req = declared_everywhere();

    assert!(leave_out_search(&mut req, true));

    let internal = &req.routectl_internal;
    let container = &internal.responses_namespaces.containers[0];
    assert_eq!(container.raw["tools"], json!([{"type": "file_search"}]));
    assert_eq!(container.index, 0, "the search ahead of it is gone");
    assert_eq!(
        internal.responses_input_passthrough[0].item["tools"],
        json!([{"type": "function", "name": "f"},
               {"type": "namespace", "name": "o", "tools": []}])
    );
    assert_eq!(internal.responses_input_passthrough[1].item, past_item());
}

#[test]
fn each_removal_is_declared_where_the_client_put_the_tool() {
    let dated = || ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"}));
    let mut stripped = req(vec![shell(), dated()], Value::Null);
    declare(
        &mut stripped,
        EditSite::LearnedRepair,
        "/tools/0",
        EditKind::Remove,
    );
    #[cfg(feature = "openai-responses")]
    let list = req(
        vec![shell(), ToolDef::Other(search())],
        json!({"type": "allowed_tools", "mode": "auto", "tools": [search()]}),
    );
    let forbidden = req(vec![dated()], json!({"type": "none"}));
    let rows = [
        #[cfg(feature = "openai-responses")]
        (
            "every place",
            IngressDialect::Responses,
            declared_everywhere(),
            vec![
                "/tools/0",
                "/tools/3",
                "/tools/1/tools/0",
                "/input/1/tools/1",
                "/input/1/tools/2/tools/0",
            ],
            None,
        ),
        (
            "after an earlier removal",
            IngressDialect::Anthropic,
            stripped,
            vec!["/tools/2"],
            None,
        ),
        #[cfg(feature = "openai-responses")]
        (
            "choice rewritten",
            IngressDialect::Responses,
            list,
            vec!["/tools/1"],
            Some(EditKind::Rewrite),
        ),
        (
            "choice removed",
            IngressDialect::Anthropic,
            forbidden,
            vec!["/tools/0"],
            Some(EditKind::Remove),
        ),
    ];
    for (name, dialect, req, removed, choice) in rows {
        let mut want: Vec<_> = removed
            .into_iter()
            .map(|at| (at.to_string(), EditKind::Remove))
            .collect();
        want.extend(choice.map(|kind| ("/tool_choice".to_string(), kind)));

        assert_eq!(declared(req, dialect), want, "{name}");
    }
}
