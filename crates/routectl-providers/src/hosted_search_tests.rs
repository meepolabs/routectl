//! The conversion of a web search between Claude's format and OpenAI
//! Responses at each egress: the settings, the choice, what is counted as
//! lost, the ids, and which requests and replies it leaves alone. The whole
//! path through the gateway is covered where the ingress lives.

use std::sync::Arc;

use futures::StreamExt;
use routectl_core::wire_check::{EditKind, EditSite, EgressKind, Leg, WireTap};
use routectl_core::{
    ChatRequest, ContentPart, CustomTool, Message, MessageContent, OpaqueSseEvent, Provider,
    RequestObservation, RequestProvenance, Role, ToolDef,
};
use serde_json::{Map, Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{ConvertedReply, OWN_ID_PREFIX, counts_as_search};
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use crate::openai_responses::{AuthKind, OpenAiResponsesConfig};
use crate::translation_drop_metrics::translation_drop_snapshot;

const LANE: &str = "openai-responses";

fn message(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: Map::new(),
    }
}

fn user(text: &str) -> Message {
    message(Role::User, MessageContent::Text(text.into()))
}

fn from_client(provenance: RequestProvenance, tools: Vec<ToolDef>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "upstream".into(),
        messages: vec![user("look it up")].into(),
        max_tokens: Some(64),
        tools: Some(tools),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

fn from_messages_client(tools: Vec<ToolDef>) -> ChatRequest {
    from_client(RequestProvenance::AnthropicIngress, tools)
}

fn claude_search(settings: Value) -> ToolDef {
    let mut tool = json!({"type": "web_search_20250305", "name": "web_search"});
    for (key, value) in settings.as_object().expect("settings") {
        tool[key] = value.clone();
    }
    ToolDef::Other(tool)
}

fn function(name: &str) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: name.into(),
        description: None,
        input_schema: json!({"type": "object"}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: Map::new(),
        chat_function: None,
    })
}

fn config(auth_kind: AuthKind) -> OpenAiResponsesConfig {
    let mut cfg = OpenAiResponsesConfig::new("responses:test", "literal:test");
    cfg.auth_kind = auth_kind;
    cfg.account_id = Some("acct".into());
    cfg.persist_cookie_jar = false;
    cfg
}

fn body(auth_kind: AuthKind, req: &ChatRequest) -> Value {
    let request = crate::openai_responses::request::translate(&config(auth_kind), req);
    serde_json::to_value(request.expect("translates")).expect("serializes")
}

fn drops(lane: &str, class: &str) -> u64 {
    translation_drop_snapshot()
        .into_iter()
        .find(|entry| entry.lane == lane && entry.drop_class == class)
        .map_or(0, |entry| entry.drop_count)
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

#[test]
fn a_dated_search_tool_keeps_the_settings_openai_shares_with_it() {
    let location = json!({"type": "approximate", "city": "M\u{fc}nchen", "country": "DE"});
    let rows = [
        ("no settings", json!({}), json!({"type": "web_search"})),
        (
            "a later date",
            json!({"type": "web_search_20260209"}),
            json!({"type": "web_search"}),
        ),
        (
            "allowed domains",
            json!({"allowed_domains": ["docs.rs"]}),
            json!({"type": "web_search", "filters": {"allowed_domains": ["docs.rs"]}}),
        ),
        (
            "blocked domains beside an empty list",
            json!({"allowed_domains": [], "blocked_domains": ["example.com"]}),
            json!({"type": "web_search", "filters": {"blocked_domains": ["example.com"]}}),
        ),
        (
            "empty and null settings",
            json!({"allowed_domains": [], "blocked_domains": null, "user_location": null}),
            json!({"type": "web_search"}),
        ),
        (
            "a location and a cache marker",
            json!({"user_location": location, "cache_control": {"type": "ephemeral"}}),
            json!({"type": "web_search", "user_location": location}),
        ),
        // Not Claude's search: sent as written.
        (
            "an undated type",
            json!({"type": "web_search_latest"}),
            json!({"type": "web_search_latest", "name": "web_search"}),
        ),
        (
            "another tool",
            json!({"type": "web_fetch_20250910", "name": "web_fetch"}),
            json!({"type": "web_fetch_20250910", "name": "web_fetch"}),
        ),
    ];
    for (name, settings, expected) in rows {
        for auth_kind in [AuthKind::ApiKey, AuthKind::ChatgptOauth] {
            let req = from_messages_client(vec![function("look"), claude_search(settings.clone())]);

            let body = body(auth_kind, &req);

            assert_eq!(body["tools"][0]["name"], "look", "{name}, {auth_kind:?}");
            assert_eq!(body["tools"][1], expected, "{name}, {auth_kind:?}");
        }
    }
}

#[test]
fn a_choice_by_the_search_tools_name_means_a_function_of_that_name_when_there_is_one() {
    let named = json!({"type": "tool", "name": "web_search"});
    let same_name = vec![function("web_search"), claude_search(json!({}))];
    let second_search = || claude_search(json!({"name": "wide_search"}));
    let second_named = json!({"type": "tool", "name": "wide_search"});
    let rows = [
        (
            "the search alone",
            vec![claude_search(json!({}))],
            named.clone(),
            json!({"type": "web_search"}),
        ),
        (
            "beside a function of that name",
            same_name.clone(),
            named,
            json!({"type": "function", "name": "web_search"}),
        ),
        (
            "another function",
            vec![function("look"), claude_search(json!({}))],
            json!({"type": "tool", "name": "look"}),
            json!({"type": "function", "name": "look"}),
        ),
        (
            "the second of two searches",
            vec![claude_search(json!({})), second_search()],
            second_named.clone(),
            json!({"type": "web_search"}),
        ),
        (
            "the second search beside a function of its name",
            vec![
                claude_search(json!({})),
                second_search(),
                function("wide_search"),
            ],
            second_named,
            json!({"type": "function", "name": "wide_search"}),
        ),
        (
            "any tool",
            same_name,
            json!({"type": "any"}),
            json!("required"),
        ),
    ];
    for (name, tools, choice, expected) in rows {
        let count = tools.len();
        let mut req = from_messages_client(tools);
        req.tool_choice = Some(choice);

        let body = body(AuthKind::ApiKey, &req);

        assert_eq!(body["tool_choice"], expected, "{name}");
        assert_eq!(
            body["tools"].as_array().map(Vec::len),
            Some(count),
            "{name}"
        );
    }
}

#[test]
fn a_search_limit_is_sent_only_where_it_means_the_same_and_counts_where_it_is_not() {
    let limited = || claude_search(json!({"max_uses": 8}));
    let code = || ToolDef::Other(json!({"type": "code_execution_20250825", "name": "code"}));
    // (row, tools, login, limit sent, losses)
    let rows = [
        ("alone", vec![limited()], AuthKind::ApiKey, json!(8), 0),
        (
            "beside a function",
            vec![function("look"), limited()],
            AuthKind::ApiKey,
            json!(8),
            0,
        ),
        (
            "beside another built-in tool",
            vec![limited(), code()],
            AuthKind::ApiKey,
            Value::Null,
            1,
        ),
        (
            "on the ChatGPT login",
            vec![limited()],
            AuthKind::ChatgptOauth,
            Value::Null,
            1,
        ),
        (
            "no limit",
            vec![claude_search(json!({"max_uses": null}))],
            AuthKind::ChatgptOauth,
            Value::Null,
            0,
        ),
        (
            "a setting OpenAI has none for",
            vec![claude_search(json!({"allowed_callers": ["direct"]}))],
            AuthKind::ApiKey,
            Value::Null,
            1,
        ),
    ];
    for (name, tools, auth_kind, sent, losses) in rows {
        let before = drops(LANE, "search_setting_unsupported");

        let body = body(auth_kind, &from_messages_client(tools));

        assert_eq!(body["max_tool_calls"], sent, "{name}");
        let counted = drops(LANE, "search_setting_unsupported") - before;
        assert_eq!(counted, losses, "{name}");
    }
}

#[test]
fn the_source_list_is_asked_for_unless_the_operator_set_include() {
    let reasoning = "reasoning.encrypted_content";
    let sources = "web_search_call.action.sources";
    let search = || vec![claude_search(json!({}))];
    let rows = [
        ("a search", search(), None, json!([reasoning, sources])),
        (
            "no search",
            vec![function("look")],
            None,
            json!([reasoning]),
        ),
        (
            "an operator's list",
            search(),
            Some(json!({"include": ["message.output_text.logprobs"]})),
            json!(["message.output_text.logprobs"]),
        ),
        (
            "an operator's empty list",
            search(),
            Some(json!({"include": []})),
            Value::Null,
        ),
    ];
    for (name, tools, extras, expected) in rows {
        for auth_kind in [AuthKind::ApiKey, AuthKind::ChatgptOauth] {
            let mut req = from_messages_client(tools.clone());
            req.provider_extras = extras.clone();

            let body = body(auth_kind, &req);

            assert_eq!(body["include"], expected, "{name}, {auth_kind:?}");
        }
    }
}

/// Only a Messages client's request to OpenAI itself is converted.
#[test]
fn no_other_client_or_surface_has_its_search_converted() {
    let tool = || claude_search(json!({"max_uses": 8}));
    for provenance in [
        RequestProvenance::ResponsesIngress,
        RequestProvenance::OpenaiIngress,
        RequestProvenance::Library,
    ] {
        let body = body(AuthKind::ApiKey, &from_client(provenance, vec![tool()]));

        let ToolDef::Other(as_sent) = tool() else {
            unreachable!()
        };
        assert_eq!(body["tools"], json!([as_sent]), "{provenance:?}");
        assert_eq!(body["max_tool_calls"], Value::Null, "{provenance:?}");
        assert_eq!(
            body["include"],
            json!(["reasoning.encrypted_content"]),
            "{provenance:?}"
        );
    }

    let mantle = body(
        AuthKind::BedrockMantle,
        &from_messages_client(vec![function("look"), tool()]),
    );
    assert_eq!(mantle["tools"].as_array().map(Vec::len), Some(1));
    assert_eq!(mantle["tools"][0]["name"], "look");
    assert_eq!(mantle["max_tool_calls"], Value::Null);
    assert_eq!(mantle["include"], json!(["reasoning.encrypted_content"]));
}

/// What the router asks ahead of the body agrees with the converted body.
#[test]
fn the_router_is_told_what_the_converted_body_carries() {
    let mut req = from_messages_client(vec![claude_search(json!({}))]);
    req.tool_choice = Some(json!({"type": "tool", "name": "web_search"}));
    let tool = &req.tools.as_ref().expect("tools")[0];
    for auth_kind in [AuthKind::ApiKey, AuthKind::ChatgptOauth] {
        let egress = EgressKind::OpenaiResponses;

        let body = body(auth_kind, &req);

        let shipped = crate::withheld_capability::ShippedControls::responses(&body);
        assert_eq!(
            body["tools"],
            json!([{"type": "web_search"}]),
            "{auth_kind:?}"
        );
        assert!(shipped.forced_choice, "{auth_kind:?}");
        assert!(
            crate::egress_carries_tool(egress, "upstream", &req, tool),
            "{auth_kind:?}"
        );
        assert!(
            !crate::egress_withholds_choice(egress, "upstream", &req),
            "{auth_kind:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Reply
// ---------------------------------------------------------------------------

fn search_item(id: &str, urls: &[&str]) -> Value {
    let sources: Vec<Value> = urls
        .iter()
        .map(|url| json!({"type": "url", "url": url}))
        .collect();
    json!({"type": "web_search_call", "id": id, "status": "completed",
           "action": {"type": "search", "query": "q", "sources": sources}})
}

fn id_of(blocks: &[Value; 2]) -> &str {
    let id = blocks[0]["id"].as_str().expect("id");
    assert_eq!(blocks[1]["tool_use_id"], id, "one id on both blocks");
    id
}

#[test]
fn own_ids_are_valid_and_unique_whatever_the_upstream_calls_its_items() {
    let long = "x".repeat(10_000);
    let mut reply = ConvertedReply::default();
    let mut seen = std::collections::BTreeSet::new();
    for item_id in ["ws_1", "ws_1", "", "", "caf\u{e9}-\u{6771}/\"\n", &long] {
        let blocks = reply.convert(&search_item(item_id, &[]), true);
        let blocks = blocks.expect("a search");

        let id = id_of(&blocks);
        let rest = id.strip_prefix(OWN_ID_PREFIX).expect("own prefix");
        assert!(
            !rest.is_empty()
                && rest.len() <= 100
                && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{item_id:?}: {id}"
        );
        assert!(seen.insert(id.to_owned()), "{item_id:?}: {id} twice");
    }

    // Two replies whose items have ids never share one.
    let other = ConvertedReply::default().convert(&search_item("ws_2", &[]), true);
    assert!(!seen.contains(id_of(&other.expect("a search"))));
}

#[test]
fn only_a_finished_search_counts() {
    let item = |status: Option<&str>, action: Value| {
        let mut item = json!({"type": "web_search_call", "id": "ws_1", "action": action});
        if let Some(status) = status {
            item["status"] = json!(status);
        }
        item
    };
    let search = || json!({"type": "search", "query": "q"});
    // (row, item, sent as finished, counts)
    let rows = [
        ("completed", item(Some("completed"), search()), true, true),
        (
            "no action",
            item(Some("completed"), Value::Null),
            true,
            true,
        ),
        ("no status, finished", item(None, search()), true, true),
        ("no status, only opened", item(None, search()), false, false),
        ("failed", item(Some("failed"), search()), true, false),
        (
            "in progress",
            item(Some("in_progress"), search()),
            false,
            false,
        ),
        (
            "a page opened",
            item(Some("completed"), json!({"type": "open_page"})),
            true,
            false,
        ),
        (
            "a find in a page",
            item(Some("completed"), json!({"type": "find_in_page"})),
            true,
            false,
        ),
        (
            "an unknown action",
            item(Some("completed"), json!({"type": "future"})),
            true,
            false,
        ),
        (
            "another item",
            json!({"type": "custom_tool_call", "status": "completed"}),
            true,
            false,
        ),
    ];
    for (name, item, is_final, counts) in rows {
        assert_eq!(counts_as_search(&item, is_final), counts, "{name}");
    }
}

/// Each search is held to the limit of one block and all of them to the limit
/// of one stream, however the size is spread.
#[test]
fn the_searches_of_one_reply_stay_inside_the_capture_limits() {
    let page = format!("https://example.com/{}", "a".repeat(50_000));
    let many: Vec<&str> = vec![page.as_str(); 20];
    let mut reply = ConvertedReply::default();
    let mut total = 0;
    let mut last = Value::Null;
    for n in 0..40 {
        let blocks = reply.convert(&search_item(&format!("ws_{n}"), &many), true);
        let [_, result] = blocks.expect("a search");
        let size = result["content"].to_string().len();
        assert!(size <= 257 * 1024, "search {n} holds {size} bytes");
        total += size;
        last = result["content"].clone();
    }
    assert!(total <= 4200 * 1024, "the reply holds {total} bytes");
    assert_eq!(
        last["error_code"], "unavailable",
        "a search with no room never reads as one that found nothing"
    );
    assert!(reply.take_cut(), "the loss is reported");
    assert!(!reply.take_cut(), "and once");

    let tiny = vec!["a"; 300_000];
    let [_, result] = ConvertedReply::default()
        .convert(&search_item("ws_1", &tiny), true)
        .expect("a search");
    let size = result["content"].to_string().len();
    assert!(size <= 513 * 1024, "many small sources hold {size} bytes");
}

/// One cited title shared by many sources, and what each search keeps of it.
/// A source that does not fit is passed over: a later, smaller one is shown.
#[test]
fn a_long_title_shared_by_many_sources_is_cut_and_the_rest_is_shown() {
    const LONG: &str = "https://example.com/long";
    const SMALL: &str = "https://example.com/small";
    let titled = |title: &str| {
        let mut message = cited_message("msg_1", &[LONG]);
        message["content"][0]["annotations"][0]["title"] = json!(title);
        ConvertedReply::of_output(&[message])
    };
    // Written out, a control character takes six bytes.
    let rows = [
        ("plain", "a".repeat(1024 * 1024)),
        ("escaped", "\u{1}".repeat(100 * 1024)),
    ];
    for (name, title) in rows {
        let mut urls = vec![LONG; 50];
        urls.push(SMALL);
        let item = search_item("ws_1", &urls);
        let mut reply = titled(&title);

        let [_, result] = reply.convert(&item, true).expect("a search");

        let shown = json!([{"type": "web_search_result", "url": SMALL, "title": SMALL}]);
        assert_eq!(result["content"], shown, "{name}");
        assert!(reply.take_cut(), "{name}: the loss is reported");
        assert!(counts_as_search(&item, true), "{name}");

        let [_, result] = titled(&title)
            .convert(&search_item("ws_1", &[LONG; 50]), true)
            .expect("a search");
        assert_eq!(result["content"]["error_code"], "unavailable", "{name}");
    }
}

/// A search is filled up to its limit as its results are written out, with
/// what needs escaping counted, and not one result less.
#[test]
fn a_search_holds_every_result_that_fits_its_limit() {
    const LIMIT: usize = 256 * 1024;
    let url = "https://example.com/\"caf\u{e9}\"\n";
    let mut message = cited_message("msg_1", &[url]);
    message["content"][0]["annotations"][0]["title"] = json!("\u{1}\u{6771}\\ title");
    let mut reply = ConvertedReply::of_output(&[message]);

    let [used, result] = reply
        .convert(&search_item("ws_1", &vec![url; 5_000]), true)
        .expect("a search");

    let results = result["content"].as_array().expect("results");
    let each = results[0].to_string().len();
    let held = used["input"]["query"].to_string().len() + results.len() * each;
    assert!(
        held <= LIMIT && held + each > LIMIT,
        "{held} bytes, {each} each"
    );
    assert!(reply.take_cut());
}

fn cited_message(id: &str, urls: &[&str]) -> Value {
    let annotations: Vec<Value> = urls
        .iter()
        .map(|url| {
            json!({"type": "url_citation", "url": url, "title": "TITLE-SENTINEL",
                   "start_index": 0, "end_index": 1})
        })
        .collect();
    json!({"type": "message", "id": id, "role": "assistant", "status": "completed",
           "content": [{"type": "output_text", "text": "ok", "annotations": annotations}]})
}

fn upstream(items: &[Value]) -> ResponseTemplate {
    let mut frames = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let opening = json!({"type": item["type"], "id": item["id"], "status": "in_progress"});
        frames.push(
            json!({"type": "response.output_item.added", "output_index": index,
                           "item": opening}),
        );
        for (at, part) in (0_usize..).zip(item["content"].as_array().into_iter().flatten()) {
            frames.push(
                json!({"type": "response.output_text.delta", "output_index": index,
                       "content_index": at, "delta": part["text"]}),
            );
        }
        frames.push(
            json!({"type": "response.output_item.done", "output_index": index,
                           "item": item}),
        );
    }
    frames.push(json!({"type": "response.completed", "response": {
        "id": "resp_1", "status": "completed", "model": "upstream", "output": items,
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}}}));
    let wire: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(wire)
}

/// Serve `items` to `req`, and return the opaque content the client's render
/// is handed.
async fn served(items: &[Value], mut req: ChatRequest, streamed: bool) -> String {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(upstream(items))
        .mount(&server)
        .await;
    let mut cfg = config(AuthKind::ApiKey);
    cfg.auth = Arc::new(routectl_core::StaticToken::new("synthetic"));
    cfg.base_url = server.uri();
    let provider = provider_with_scratch_jar(cfg);
    if !streamed {
        let resp = provider.complete(req).await.expect("complete");
        return serde_json::to_string(&resp.choices[0].message.content).expect("content");
    }
    req.stream = Some(true);
    let mut chunks = provider.stream(req).await.expect("stream");
    let mut out = String::new();
    while let Some(chunk) = chunks.next().await {
        for event in chunk.expect("chunk").opaque_events {
            if let OpaqueSseEvent::ContentBlockStart { raw_data, .. } = event {
                out.push_str(&String::from_utf8(raw_data).expect("utf-8"));
            }
        }
    }
    out
}

fn observed(provenance: RequestProvenance) -> (ChatRequest, RequestObservation) {
    let slot = RequestObservation::new();
    let mut req = from_client(provenance, vec![]);
    req.tools = None;
    req.routectl_internal.observation = Some(slot.clone());
    (req, slot)
}

#[tokio::test]
async fn citations_count_once_per_reply_for_a_messages_client_alone() {
    const URL: &str = "https://example.com/a";
    let cited = [
        search_item("ws_1", &[URL]),
        cited_message("msg_1", &[URL, URL]),
        cited_message("msg_2", &[URL]),
    ];
    let plain = [cited_message("msg_1", &[])];
    let messages = RequestProvenance::AnthropicIngress;
    let rows = [
        ("cited", &cited[..], messages, 1),
        ("not cited", &plain[..], messages, 0),
        (
            "a Responses client",
            &cited[..],
            RequestProvenance::ResponsesIngress,
            0,
        ),
    ];
    for (name, items, provenance, expected) in rows {
        for streamed in [false, true] {
            let (req, slot) = observed(provenance);
            let before = drops(LANE, "citation_unrepresentable");

            served(items, req, streamed).await;

            let counted = drops(LANE, "citation_unrepresentable") - before;
            assert_eq!(counted, expected, "{name}, streamed={streamed}");
            assert_eq!(
                slot.snapshot().translation_drops,
                expected,
                "{name}, streamed={streamed}: the request's own count"
            );
        }
    }
}

/// A citation of another kind, and one of no text the client has, are one loss
/// a reply for a Chat client that was offered a search. A page cited on the
/// text is none, and without the search the reply counts nothing.
#[tokio::test]
async fn a_citation_a_chat_client_cannot_be_sent_counts_once() {
    const URL: &str = "https://example.com/a";
    let cited = cited_message("msg_1", &[URL]);
    let mut others = cited.clone();
    others["content"][0]["annotations"] = json!([
        {"type": "file_citation", "file_id": "f", "index": 0},
        {"type": "url_citation", "url": URL, "title": "t", "start_index": 900, "end_index": 901}]);
    let offered = vec![routectl_core::tool_def::chat_search_tool(&Map::new())];
    let rows = [
        ("a page", &cited, offered.clone(), 0),
        ("two others", &others, offered, 1),
        (
            "two others, no search offered",
            &others,
            vec![function("look")],
            0,
        ),
    ];
    for (name, item, tools, expected) in rows {
        for streamed in [false, true] {
            let (mut req, slot) = observed(RequestProvenance::OpenaiIngress);
            req.tools = Some(tools.clone());
            let before = drops(LANE, "citation_unrepresentable");

            served(std::slice::from_ref(item), req, streamed).await;

            let counted = drops(LANE, "citation_unrepresentable") - before;
            assert_eq!(counted, expected, "{name}, streamed={streamed}");
            assert_eq!(
                slot.snapshot().translation_drops,
                expected,
                "{name}, streamed={streamed}"
            );
        }
    }
}

/// A page opened is a loss as before; a search that did not all fit is one
/// too. A converted search is none.
#[tokio::test]
async fn what_a_messages_client_loses_of_a_search_counts_once() {
    let long = format!("https://example.com/{}", "a".repeat(300 * 1024));
    let page = json!({"type": "web_search_call", "id": "ws_1", "status": "completed",
                      "action": {"type": "open_page", "url": "https://example.com"}});
    let rows = [
        (
            "converted",
            vec![search_item("ws_1", &["https://example.com"])],
            0,
        ),
        ("pages opened", vec![page.clone(), page], 1),
        (
            "too large",
            vec![search_item("ws_1", &[&long]), search_item("ws_2", &[&long])],
            1,
        ),
    ];
    for (name, items, expected) in rows {
        for streamed in [false, true] {
            let (req, _) = observed(RequestProvenance::AnthropicIngress);
            let before = drops(LANE, "output_item_unrepresentable");

            served(&items, req, streamed).await;

            let counted = drops(LANE, "output_item_unrepresentable") - before;
            assert_eq!(counted, expected, "{name}, streamed={streamed}");
        }
    }
}

/// A log line may say that a search was converted or cut, never what it
/// asked for or found.
#[tokio::test]
#[tracing_test::traced_test]
async fn no_query_address_or_title_of_a_search_is_logged() {
    let long = format!("https://URL-SENTINEL.example/{}", "a".repeat(300 * 1024));
    let mut item = search_item("ws_1", &["https://URL-SENTINEL.example/a", &long]);
    item["action"]["query"] = json!("QUERY-SENTINEL");
    let items = [
        item,
        cited_message("msg_1", &["https://URL-SENTINEL.example/a"]),
    ];
    for streamed in [false, true] {
        let (req, _) = observed(RequestProvenance::AnthropicIngress);

        let shown = served(&items, req, streamed).await;

        assert!(shown.contains("URL-SENTINEL"), "the client is shown it");
    }
    assert!(logs_contain("past the size limit"), "the cut is logged");
    assert!(
        logs_contain("dropping citations"),
        "the citations are logged"
    );
    logs_assert(|lines: &[&str]| {
        let of_this_crate = lines.iter().filter(|l| l.contains("routectl"));
        match of_this_crate
            .filter(|line| line.contains("-SENTINEL"))
            .map(|line| line.chars().take(200).collect::<String>())
            .next()
        {
            Some(line) => Err(format!("logged: {line}")),
            None => Ok(()),
        }
    });
}

// ---------------------------------------------------------------------------
// Later turns
// ---------------------------------------------------------------------------

fn block(type_tag: &str, members: Value) -> ContentPart {
    ContentPart::Other {
        type_tag: type_tag.into(),
        cache_control: None,
        extras: members.as_object().expect("members").clone(),
    }
}

fn used(id: &str) -> ContentPart {
    block(
        "server_tool_use",
        json!({"id": id, "name": "web_search", "input": {"query": "q"}}),
    )
}

fn result(id: &str, content: &Value) -> ContentPart {
    block(
        "web_search_tool_result",
        json!({"tool_use_id": id, "content": content}),
    )
}

type Lane = (&'static str, fn(&ChatRequest) -> Value);

fn bedrock_body(shape: BedrockApiShape, req: &ChatRequest) -> Value {
    let cfg = BedrockConfig {
        id: "bedrock:test".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-haiku-4-5".into(),
        api_shape: shape,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    };
    if shape == BedrockApiShape::Invoke {
        return crate::bedrock::invoke::normalize_request(&cfg, req).expect("invoke body");
    }
    crate::bedrock::converse::normalize_request(&cfg, req).expect("converse body")
}

/// Every body Claude reads. The Mantle one is the same assembly.
const CLAUDE_LANES: [Lane; 3] = [
    ("anthropic", |req| {
        crate::anthropic_api::request::normalize("test", req, false, None, false, true, false)
            .expect("messages body")
    }),
    ("bedrock-invoke", |req| {
        bedrock_body(BedrockApiShape::Invoke, req)
    }),
    ("bedrock-converse", |req| {
        bedrock_body(BedrockApiShape::Converse, req)
    }),
];

#[test]
fn converted_search_blocks_are_declared_and_counted_once_on_every_claude_lane() {
    let own = format!("{OWN_ID_PREFIX}1_ws_1");
    let mut req = from_messages_client(vec![function("look")]);
    req.messages = vec![
        user("first"),
        message(
            Role::Assistant,
            MessageContent::Parts(vec![used(&own), result(&own, &json!([])), used(&own)]),
        ),
        user("second"),
        message(
            Role::Assistant,
            MessageContent::Parts(vec![used(&own), result(&own, &json!([]))]),
        ),
        user("third"),
    ]
    .into();
    for (lane, build) in CLAUDE_LANES {
        for is_probe in [false, true] {
            let tap = WireTap::admitted();
            req.routectl_internal.wire_tap = Some(tap.clone());
            req.routectl_internal.background_probe = is_probe;
            let before = drops(lane, "foreign_search_result");

            let body = build(&req);

            assert!(!body.to_string().contains(&own), "{lane}: {body}");
            let sent = tap.take_request();
            let edits = sent.edits(Leg::Request);
            for path in [
                "/messages/1/content/0",
                "/messages/1/content/2",
                "/messages/3/content/1",
            ] {
                assert!(
                    edits.iter().any(|edit| edit.path() == path
                        && edit.site() == EditSite::DialectFieldStrip
                        && edit.kind() == EditKind::Remove),
                    "{lane}: {path} undeclared"
                );
            }
            // Only the anthropic lane leaves a background probe uncounted.
            let expected = u64::from(!(is_probe && lane == "anthropic"));
            let counted = drops(lane, "foreign_search_result") - before;
            assert_eq!(counted, expected, "{lane}, probe={is_probe}");
        }
    }
}

/// The id alone decides, and each block by itself: Claude's own searches stay,
/// the failed and the empty ones that have no encrypted copy included.
#[test]
fn only_blocks_with_an_own_id_are_left_out_of_a_claude_body() {
    let own = format!("{OWN_ID_PREFIX}1_ws_1");
    let theirs = "srvtoolu_01ABC";
    let error = json!({"type": "web_search_tool_result_error", "error_code": "unavailable"});
    let rows = [
        ("Claude's call", used(theirs), true),
        ("Claude's empty result", result(theirs, &json!([])), true),
        ("Claude's failed result", result(theirs, &error), true),
        ("our call alone", used(&own), false),
        ("our result alone", result(&own, &json!([])), false),
    ];
    for (name, part, stays) in rows {
        for (lane, build) in CLAUDE_LANES {
            let mut req = from_messages_client(vec![function("look")]);
            let text = ContentPart::Known(routectl_core::KnownContentPart::Text {
                text: "answer".into(),
                citations: None,
                cache_control: None,
                extras: Map::new(),
            });
            let turn = MessageContent::Parts(vec![part.clone(), text]);
            req.messages = vec![user("a"), message(Role::Assistant, turn), user("b")].into();
            let before = drops(lane, "foreign_search_result");

            let body = build(&req);

            let content = body["messages"][1]["content"].as_array().expect("content");
            assert_eq!(
                content.len(),
                1 + usize::from(stays),
                "{name}, {lane}: {body}"
            );
            assert_eq!(
                content.last().expect("text")["text"],
                "answer",
                "{name}, {lane}"
            );
            let counted = drops(lane, "foreign_search_result") - before;
            assert_eq!(counted, u64::from(!stays), "{name}, {lane}");
        }
    }
}
