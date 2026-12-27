//! Routing and the bodies read one `tool_choice` alike: a target must search
//! exactly when the body it is sent forces the search. Every row runs the
//! router's answer and the body of the real provider; a difference that is meant
//! is listed with its reason, so that a new one fails.

use std::sync::Arc;

use routectl_core::tool_def::offer_chat_search;
use routectl_core::wire_check::EgressKind;
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, Provider, RequestProvenance, Role, ToolDef,
};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use serde_json::{Map, Value, json};

use crate::feature_keys::{SearchNeed, search_need};

const UPSTREAM: &str = "upstream";

#[derive(Debug)]
enum Answers {
    /// The router requires the search and the body forces it, or neither.
    Both(bool),
    /// The two differ on purpose.
    Differ {
        required: bool,
        forced: bool,
        why: &'static str,
    },
}

use Answers::{Both, Differ};

struct Row {
    name: &'static str,
    tools: Vec<ToolDef>,
    choice: Value,
    answers: Answers,
}

fn row(name: &'static str, tools: &[ToolDef], choice: Value, answers: Answers) -> Row {
    let tools = tools.to_vec();
    Row {
        name,
        tools,
        choice,
        answers,
    }
}

fn request(client: RequestProvenance, tools: Vec<ToolDef>, choice: Value) -> ChatRequest {
    let user = Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text("hi".into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: Map::new(),
    };
    let mut req = ChatRequest {
        model: UPSTREAM.into(),
        messages: vec![user].into(),
        max_tokens: Some(64),
        tools: Some(tools),
        tool_choice: Some(choice),
        ..Default::default()
    };
    req.routectl_internal.provenance = client;
    req
}

/// Whether routing requires the search of the target `egress`, and whether the
/// body `provider` builds for it holds the choice `forced`.
fn answers(
    req: &ChatRequest,
    egress: EgressKind,
    provider: &dyn Provider,
    forced: &Value,
) -> (bool, bool) {
    let need = search_need(req, |td| {
        routectl_providers::egress_carries_tool(egress, UPSTREAM, req, td)
    });
    let body = provider.normalize_request(req).expect("body assembles");
    (
        need == Some(SearchNeed::Required),
        body["tool_choice"] == *forced,
    )
}

fn assert_rows(
    client: RequestProvenance,
    egress: EgressKind,
    provider: &dyn Provider,
    forced: &Value,
    rows: Vec<Row>,
) {
    for Row {
        name,
        tools,
        choice,
        answers: expected,
    } in rows
    {
        let req = request(client, tools, choice);

        let got = answers(&req, egress, provider, forced);

        let (want, why) = match expected {
            Both(is_forced) => ((is_forced, is_forced), "the two agree"),
            Differ {
                required,
                forced,
                why,
            } => {
                assert_ne!(required, forced, "{name}: no difference to explain");
                ((required, forced), why)
            }
        };
        assert_eq!(got, want, "{name}: (router requires, body forces); {why}");
    }
}

fn claude() -> Arc<dyn Provider> {
    Arc::new(AnthropicApiProvider::new(AnthropicApiConfig::new(
        "p",
        "synthetic",
    )))
}

fn openai() -> Arc<dyn Provider> {
    let mut cfg = OpenAiResponsesConfig::new("p", "synthetic");
    cfg.auth_kind = AuthKind::ApiKey;
    cfg.persist_cookie_jar = false;
    Arc::new(OpenAiResponsesProvider::new(cfg))
}

fn list(entries: Value) -> Value {
    json!({"type": "allowed_tools", "mode": "required", "tools": entries})
}

fn stray(kind: &str) -> Value {
    json!({"type": kind, "name": "web_search"})
}

const MODE_WORD: &str = "a required call with only the search is sent as the format's own mode";
const DATED: &str = "a dated search from a Responses client is a tool of its own to the converter";

/// A Responses client's choice and a direct Claude target.
#[test]
fn routing_and_the_claude_body_agree_on_a_forced_search() {
    let tool = |declared: Value| {
        CustomTool::from_responses_function(&declared)
            .map_or_else(|| ToolDef::Other(declared.clone()), ToolDef::Custom)
    };
    let look = tool(json!({"type": "function", "name": "look"}));
    let hosted = tool(json!({"type": "web_search"}));
    let freeform =
        tool(json!({"type": "custom", "name": "web_search", "format": {"type": "text"}}));
    let mcp =
        tool(json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"}));
    let dated = tool(json!({"type": "web_search_20250305", "name": "finder"}));
    let own = tool(json!({"type": "web_search", "name": "finder"}));
    let odd = tool(json!({"type": 5}));
    let both = [look.clone(), hosted.clone()];
    let alone = [hosted.clone()];
    let with_dated = [dated, hosted.clone()];
    let search = || json!({"type": "web_search"});
    let function = |name: &str| json!({"type": "function", "function": {"name": name}});
    let selector = json!({"type": "mcp", "server_label": "s", "name": "web_search"});
    let mut named_list = list(json!([search(), {"type": "function", "name": "look"}]));
    named_list["name"] = json!("web_search");
    let rows = vec![
        row("by type", &both, search(), Both(true)),
        row("by name", &both, function("web_search"), Both(true)),
        row("bare name", &both, json!("web_search"), Both(true)),
        row(
            "its own name",
            &[look.clone(), own],
            function("finder"),
            Both(true),
        ),
        row("another function", &both, function("look"), Both(false)),
        row("auto", &both, json!("auto"), Both(false)),
        row("none", &both, json!("none"), Both(false)),
        row("required, both", &both, json!("required"), Both(false)),
        row(
            "required, search alone",
            &alone,
            json!("required"),
            Differ {
                required: true,
                forced: false,
                why: MODE_WORD,
            },
        ),
        row(
            "a freeform tool holds the name",
            &[freeform, hosted.clone()],
            function("web_search"),
            Differ {
                required: false,
                forced: true,
                why: "Claude is not sent the freeform tool, so the name it is sent is the search's",
            },
        ),
        row(
            "a dated search by its name",
            &with_dated,
            function("finder"),
            Differ {
                required: true,
                forced: false,
                why: DATED,
            },
        ),
        row(
            "required list with a dated search",
            &with_dated,
            list(json!([search(), {"type": "web_search_20250305"}])),
            Differ {
                required: true,
                forced: false,
                why: DATED,
            },
        ),
        row(
            "required list of the search",
            &both,
            list(json!([search()])),
            Both(true),
        ),
        row(
            "required list of both",
            &both,
            list(json!([search(), {"type": "function", "name": "look"}])),
            Both(false),
        ),
        row(
            "required list with a function by a bare string",
            &both,
            list(json!([search(), "look"])),
            Both(false),
        ),
        row(
            "required list with a type that is no text",
            &[odd, hosted.clone()],
            list(json!([search(), {"type": 5}])),
            Both(false),
        ),
        row(
            "required list with a remote server's tool of a function's name",
            &both,
            list(json!([search(), {"type": "mcp", "server_label": "s", "name": "look"}])),
            Both(true),
        ),
        row(
            "required list with a stray name",
            &both,
            named_list,
            Both(false),
        ),
        row("auto with a stray name", &both, stray("auto"), Both(false)),
        row("any with a stray name", &both, stray("any"), Both(false)),
        row("none with a stray name", &both, stray("none"), Both(false)),
        row(
            "a remote server's tool of the search's name",
            &[mcp, look, hosted],
            selector,
            Both(false),
        ),
    ];
    let forced = json!({"type": "tool", "name": "web_search"});
    let client = RequestProvenance::ResponsesIngress;
    assert_rows(client, EgressKind::AnthropicApi, &*claude(), &forced, rows);
}

/// A Messages client's choice and an OpenAI Responses target.
#[test]
fn routing_and_the_openai_body_agree_on_a_forced_search() {
    let tool = |declared: Value| serde_json::from_value::<ToolDef>(declared).expect("a tool");
    let look = tool(json!({"name": "look", "input_schema": {"type": "object"}}));
    let same = tool(json!({"name": "web_search", "input_schema": {"type": "object"}}));
    let search = tool(json!({"type": "web_search_20250305", "name": "web_search"}));
    let own = tool(json!({"type": "web_search_20250305", "name": "finder"}));
    let bash = tool(json!({"type": "bash_20250124", "name": "bash"}));
    let freeform = tool(json!({"type": "custom", "custom": {"name": "web_search"}}));
    let both = [look.clone(), search.clone()];
    let named = |name: &str| json!({"type": "tool", "name": name});
    let function = |name: &str| json!({"type": "function", "function": {"name": name}});
    let rows = vec![
        row("by name", &both, named("web_search"), Both(true)),
        row(
            "by name, beside a built-in tool",
            &[bash.clone(), search.clone()],
            named("web_search"),
            Both(true),
        ),
        row(
            "a built-in tool",
            &[bash, search.clone()],
            named("bash"),
            Both(false),
        ),
        row("another function", &both, named("look"), Both(false)),
        row(
            "a function of its name",
            &[same, search.clone()],
            named("web_search"),
            Both(false),
        ),
        row(
            "its own name",
            &[look.clone(), own.clone()],
            named("finder"),
            Both(true),
        ),
        row("auto", &both, json!({"type": "auto"}), Both(false)),
        row("none", &both, json!({"type": "none"}), Both(false)),
        row("any, both", &both, json!({"type": "any"}), Both(false)),
        row(
            "any, search alone",
            std::slice::from_ref(&search),
            json!({"type": "any"}),
            Differ {
                required: true,
                forced: false,
                why: MODE_WORD,
            },
        ),
        row(
            "web_search for a search of another name",
            &[look, own],
            named("web_search"),
            Both(true),
        ),
        row(
            "a search type as the name",
            &both,
            named("web_search_20250305"),
            Both(true),
        ),
        row(
            "no type, a name",
            &both,
            json!({"name": "web_search"}),
            Both(true),
        ),
        row("bare name", &both, json!("web_search"), Both(true)),
        row("Chat form", &both, function("web_search"), Both(true)),
        row(
            "Converse form",
            &both,
            json!({"tool": {"name": "web_search"}}),
            Both(true),
        ),
        row(
            "by type",
            &both,
            json!({"type": "web_search_20250305"}),
            Both(true),
        ),
        row(
            "required list of the search",
            &both,
            list(json!([named("web_search")])),
            Both(true),
        ),
        row(
            "required list with a function by a bare string",
            &both,
            list(json!([named("web_search"), "look"])),
            Both(false),
        ),
        row(
            "a freeform tool holds the name",
            &[freeform, search],
            named("web_search"),
            Both(false),
        ),
        row("auto with a stray name", &both, stray("auto"), Both(false)),
        row("any with a stray name", &both, stray("any"), Both(false)),
        row("none with a stray name", &both, stray("none"), Both(false)),
    ];
    let forced = json!({"type": "web_search"});
    let client = RequestProvenance::AnthropicIngress;
    assert_rows(
        client,
        EgressKind::OpenaiResponses,
        &*openai(),
        &forced,
        rows,
    );
}

/// A Chat client asks for the search by an option, which no target must have,
/// while its choice can still name the search it became.
#[test]
fn a_chat_clients_search_option_is_never_required_even_when_the_body_forces_it() {
    let forced = json!({"type": "tool", "name": "web_search"});
    for (choice, is_forced) in [(json!("web_search"), true), (json!("auto"), false)] {
        let mut req = request(RequestProvenance::OpenaiIngress, vec![], choice.clone());
        offer_chat_search(&mut req, &Map::new());

        let got = answers(&req, EgressKind::AnthropicApi, &*claude(), &forced);

        assert_eq!(got, (false, is_forced), "{choice}");
    }
}

/// A choice of a remote server's tool goes the same way whatever the tool is
/// called: a name the hosted search has changes neither the routing nor a body.
#[test]
fn the_name_of_a_remote_servers_tool_changes_neither_routing_nor_a_body() {
    let tools = || {
        let server =
            json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"});
        vec![
            ToolDef::Other(server),
            ToolDef::Other(json!({"type": "web_search"})),
        ]
    };
    let targets = [
        (EgressKind::AnthropicApi, claude()),
        (EgressKind::OpenaiResponses, openai()),
    ];
    for (egress, provider) in targets {
        let sent = |name: &str| {
            let choice = json!({"type": "mcp", "server_label": "s", "name": name});
            let req = request(RequestProvenance::ResponsesIngress, tools(), choice);
            let need = search_need(&req, |td| {
                routectl_providers::egress_carries_tool(egress, UPSTREAM, &req, td)
            });
            let body = provider.normalize_request(&req).expect("body assembles");
            (need, body)
        };
        let (other_need, mut other) = sent("find");
        let (need, body) = sent("web_search");
        if other["tool_choice"]["name"] == "find" {
            other["tool_choice"]["name"] = json!("web_search");
        }

        assert_eq!(need, other_need, "{egress:?}");
        assert_eq!(body, other, "{egress:?}");
    }
}
