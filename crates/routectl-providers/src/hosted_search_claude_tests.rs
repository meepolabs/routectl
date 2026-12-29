//! The conversion of a Responses client's web search to Claude's and back at
//! the Claude egress: the settings, the choice, the name both formats fight
//! over, what is counted as lost, and which requests and replies it leaves
//! alone. The whole path through the gateway is covered where the ingress
//! lives.

use futures::StreamExt;
use routectl_core::wire_check::EgressKind;
use routectl_core::{
    ChatRequest, ContentPart, CustomTool, Message, MessageContent, OpaqueSseEvent, Provider,
    RequestObservation, RequestProvenance, Role, ToolDef,
};
use serde_json::{Map, Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ClaudeSearches;
use crate::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider, LANE};
use crate::translation_drop_metrics::translation_drop_snapshot;

fn from_client(provenance: RequestProvenance, tools: Vec<ToolDef>) -> ChatRequest {
    let user = Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text("look it up".into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: Map::new(),
    };
    let mut req = ChatRequest {
        model: "upstream".into(),
        messages: vec![user].into(),
        max_tokens: Some(64),
        tools: Some(tools),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

fn codex(tools: Vec<ToolDef>) -> ChatRequest {
    from_client(RequestProvenance::ResponsesIngress, tools)
}

/// OpenAI's search tool with `settings` laid over it.
fn search(settings: Value) -> ToolDef {
    let mut tool = json!({"type": "web_search"});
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

fn body_on(req: &ChatRequest, is_mantle: bool) -> Value {
    crate::anthropic_api::request::normalize("p", req, false, None, false, true, is_mantle)
        .expect("body assembles")
}

fn body(req: &ChatRequest) -> Value {
    body_on(req, false)
}

fn drops(class: &str) -> u64 {
    translation_drop_snapshot()
        .into_iter()
        .find(|entry| entry.lane == LANE && entry.drop_class == class)
        .map_or(0, |entry| entry.drop_count)
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// Claude's tool as sent, with `members` beside its type and name.
fn sent(members: Value) -> Value {
    let mut tool = json!({"type": "web_search_20250305", "name": "web_search"});
    for (key, value) in members.as_object().expect("members") {
        tool[key] = value.clone();
    }
    tool
}

#[test]
fn a_hosted_search_keeps_the_settings_claude_shares_with_it() {
    let location = json!({"type": "approximate", "city": "M\u{fc}nchen", "country": "DE"});
    let rows = [
        ("no settings", json!({}), json!({})),
        ("dated", json!({"type": "web_search_2025_08_26"}), json!({})),
        ("preview", json!({"type": "web_search_preview"}), json!({})),
        (
            "dated preview",
            json!({"type": "web_search_preview_2025_03_11"}),
            json!({}),
        ),
        ("live", json!({"external_web_access": true}), json!({})),
        (
            "cached only",
            json!({"external_web_access": false}),
            json!({}),
        ),
        (
            "domains",
            json!({"filters": {"allowed_domains": ["docs.rs"]}}),
            json!({"allowed_domains": ["docs.rs"]}),
        ),
        (
            "blocked domains beside an empty list",
            json!({"filters": {"allowed_domains": [], "blocked_domains": ["example.com"]}}),
            json!({"blocked_domains": ["example.com"]}),
        ),
        (
            "null settings",
            json!({"filters": null, "user_location": null, "search_context_size": null}),
            json!({}),
        ),
        (
            "null and empty lists",
            json!({"filters": {"allowed_domains": null, "blocked_domains": []}}),
            json!({}),
        ),
        (
            "a location and a cache marker",
            json!({"user_location": location, "cache_control": {"type": "ephemeral"}}),
            json!({"user_location": location, "cache_control": {"type": "ephemeral"}}),
        ),
        (
            "a location without its type",
            json!({"user_location": {"country": "DE"}}),
            json!({"user_location": {"type": "approximate", "country": "DE"}}),
        ),
    ];
    for (name, settings, expected) in rows {
        let before = drops("search_setting_unsupported");

        let body = body(&codex(vec![function("look"), search(settings)]));

        assert_eq!(body["tools"][0]["name"], "look", "{name}");
        assert_eq!(body["tools"][1], sent(expected), "{name}");
        let counted = drops("search_setting_unsupported") - before;
        assert_eq!(counted, 0, "{name}: nothing is lost");
    }
}

#[test]
fn a_search_setting_claude_has_none_for_counts_once() {
    let rows = [
        (
            "context size",
            vec![search(json!({"search_context_size": "low"}))],
        ),
        (
            "token budget",
            vec![search(json!({"return_token_budget": 100}))],
        ),
        (
            "content types",
            vec![search(json!({"search_content_types": ["text", "image"]}))],
        ),
        (
            "indexed pages only",
            vec![search(
                json!({"external_web_access": true, "indexed_web_access": true}),
            )],
        ),
        (
            "another filter",
            vec![search(json!({"filters": {"languages": ["de"]}}))],
        ),
        (
            "two of them",
            vec![search(
                json!({"search_context_size": "low", "return_token_budget": 1}),
            )],
        ),
        (
            "a second search tool",
            vec![
                search(json!({})),
                search(json!({"type": "web_search_preview"})),
            ],
        ),
    ];
    for (name, tools) in rows {
        for is_probe in [false, true] {
            let mut req = codex(tools.clone());
            req.routectl_internal.background_probe = is_probe;
            let before = drops("search_setting_unsupported");

            let body = body(&req);

            assert_eq!(body["tools"], json!([sent(json!({}))]), "{name}");
            let counted = drops("search_setting_unsupported") - before;
            assert_eq!(counted, u64::from(!is_probe), "{name}, probe={is_probe}");
        }
    }
}

#[test]
fn a_choice_that_forces_the_search_is_converted_with_it() {
    let both = || vec![function("look"), search(json!({}))];
    let hosted = || json!({"type": "web_search"});
    let look = || json!({"type": "function", "name": "look"});
    let flat = |mode: &str, tools: Vec<Value>| json!({"type": "allowed_tools", "mode": mode, "tools": tools});
    let nested = json!({"type": "allowed_tools",
                        "allowed_tools": {"mode": "required", "tools": [hosted()]}});
    let forced = json!({"type": "tool", "name": "web_search"});
    // (row, tools, choice, sent; `None` for the client's own unchanged)
    let rows = [
        ("type", both(), hosted(), Some(forced.clone())),
        (
            "another search type",
            both(),
            json!({"type": "web_search_preview"}),
            Some(forced.clone()),
        ),
        (
            "function name",
            both(),
            json!({"type": "function", "function": {"name": "web_search"}}),
            Some(forced.clone()),
        ),
        (
            "bare name",
            both(),
            json!("web_search"),
            Some(forced.clone()),
        ),
        (
            "required list of search",
            both(),
            flat("required", vec![hosted()]),
            Some(forced.clone()),
        ),
        ("nested list", both(), nested, Some(forced.clone())),
        (
            "required list of search and an absent function",
            both(),
            flat(
                "required",
                vec![hosted(), json!({"type": "function", "name": "gone"})],
            ),
            Some(forced.clone()),
        ),
        (
            "required list of both",
            both(),
            flat("required", vec![hosted(), look()]),
            Some(json!({"type": "any"})),
        ),
        (
            "required list of search and a tool of no kind, which is not sent",
            vec![ToolDef::Other(json!({"type": 5})), search(json!({}))],
            flat("required", vec![hosted(), json!({"type": 5})]),
            Some(forced.clone()),
        ),
        (
            "auto list",
            both(),
            flat("auto", vec![hosted()]),
            Some(Value::Null),
        ),
        (
            "required list without search",
            both(),
            flat("required", vec![look()]),
            Some(json!({"type": "tool", "name": "look"})),
        ),
        ("auto", both(), json!("auto"), Some(json!({"type": "auto"}))),
        (
            "required",
            vec![search(json!({}))],
            json!("required"),
            Some(json!({"type": "any"})),
        ),
        (
            "another function",
            both(),
            json!({"type": "function", "function": {"name": "look"}}),
            Some(json!({"type": "tool", "name": "look"})),
        ),
    ];
    for (name, tools, choice, expected) in rows {
        let mut req = codex(tools);
        req.tool_choice = Some(choice.clone());

        let body = body(&req);

        let wire = body["tools"].as_array().expect("tools").last();
        assert_eq!(wire, Some(&sent(json!({}))), "{name}");
        assert_eq!(body["tool_choice"], expected.unwrap_or(choice), "{name}");
        assert!(
            !crate::egress_withholds_choice(EgressKind::AnthropicApi, "upstream", &req),
            "{name}: the router is told the choice goes out"
        );
    }
}

/// Claude tells tools apart by name, so the hosted search stays out beside
/// another tool of its name that is sent.
#[test]
fn a_search_is_left_out_beside_another_tool_of_its_name() {
    let dated = || ToolDef::Other(json!({"type": "web_search_20260209", "name": "web_search"}));
    let freeform = || {
        ToolDef::Other(json!({"type": "custom", "name": "web_search",
                              "format": {"type": "text"}}))
    };
    let rows = [
        ("a function", function("web_search"), false),
        ("Claude's own search, which is not sent", dated(), true),
        ("a freeform tool, which is not sent", freeform(), true),
    ];
    for (name, other, is_sent) in rows {
        for choice in [None, Some(json!({"type": "web_search"}))] {
            let mut req = codex(vec![other.clone(), search(json!({}))]);
            req.tool_choice.clone_from(&choice);

            let body = body(&req);

            let tools = body["tools"].as_array().expect("tools");
            let names: Vec<&Value> = tools.iter().map(|tool| &tool["name"]).collect();
            assert_eq!(names, ["web_search"], "{name}, {choice:?}");
            assert_eq!(tools[0] == sent(json!({})), is_sent, "{name}, {choice:?}");
            let hosted = &req.tools.as_ref().expect("tools")[1];
            assert_eq!(
                crate::egress_carries_tool(EgressKind::AnthropicApi, "upstream", &req, hosted),
                is_sent,
                "{name}, {choice:?}: the router's answer"
            );
            if choice.is_some() {
                let kind = if is_sent { "tool" } else { "auto" };
                assert_eq!(body["tool_choice"]["type"], kind, "{name}");
            }
        }
    }
}

#[test]
fn no_other_client_or_surface_is_sent_the_converted_search() {
    let tools = || vec![function("look"), search(json!({}))];
    let rows = [
        ("mantle", RequestProvenance::ResponsesIngress, true),
        (
            "a Messages client",
            RequestProvenance::AnthropicIngress,
            false,
        ),
        ("a Chat client", RequestProvenance::OpenaiIngress, false),
        ("a library caller", RequestProvenance::Library, false),
    ];
    for (name, provenance, is_mantle) in rows {
        let body = body_on(&from_client(provenance, tools()), is_mantle);

        assert_eq!(body["tools"].as_array().map(Vec::len), Some(1), "{name}");
        assert_eq!(body["tools"][0]["name"], "look", "{name}");
    }
}

/// `none` forbids calls, and Claude's body then carries no tools at all.
#[test]
fn a_choice_that_forbids_calls_sends_no_search() {
    let mut req = codex(vec![function("look"), search(json!({}))]);
    req.tool_choice = Some(json!("none"));

    let body = body(&req);

    assert_eq!(body.get("tools"), None);
    assert_eq!(body.get("tool_choice"), None);
}

// ---------------------------------------------------------------------------
// Reply
// ---------------------------------------------------------------------------

fn used(id: &str, query: &str) -> Value {
    json!({"type": "server_tool_use", "id": id, "name": "web_search", "input": {"query": query}})
}

fn found(id: &str, urls: &[&str]) -> Value {
    let pages: Vec<Value> = urls
        .iter()
        .map(|url| {
            json!({"type": "web_search_result", "url": url, "title": "TITLE-SENTINEL",
                   "encrypted_content": "COPY-SENTINEL"})
        })
        .collect();
    json!({"type": "web_search_tool_result", "tool_use_id": id, "content": pages})
}

fn code() -> [Value; 2] {
    [
        json!({"type": "server_tool_use", "id": "srvtoolu_c", "name": "code_execution",
               "input": {"code": "1"}}),
        json!({"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_c",
               "content": {"type": "code_execution_result", "stdout": "1"}}),
    ]
}

fn message(content: &[Value]) -> Value {
    json!({"id": "msg_1", "type": "message", "role": "assistant", "model": "upstream",
           "content": content, "stop_reason": "end_turn", "stop_sequence": null,
           "usage": {"input_tokens": 3, "output_tokens": 1}})
}

fn frames(blocks: &[Value]) -> Vec<Value> {
    let mut frames = vec![json!({"type": "message_start", "message": message(&[])})];
    for (index, block) in blocks.iter().enumerate() {
        frames.push(json!({"type": "content_block_start", "index": index,
                           "content_block": block}));
        if block["type"] == "thinking" {
            for delta in [
                json!({"type": "thinking_delta", "thinking": block["thinking"]}),
                json!({"type": "signature_delta", "signature": block["signature"]}),
            ] {
                frames.push(json!({"type": "content_block_delta", "index": index,
                                   "delta": delta}));
            }
        }
        frames.push(json!({"type": "content_block_stop", "index": index}));
    }
    frames.push(
        json!({"type": "message_delta", "usage": {"output_tokens": 1},
                       "delta": {"stop_reason": "end_turn", "stop_sequence": null}}),
    );
    frames.push(json!({"type": "message_stop"}));
    frames
}

fn sse(frames: &[Value]) -> ResponseTemplate {
    let wire: String = frames.iter().map(|f| format!("data: {f}\n\n")).collect();
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(wire)
}

fn upstream(blocks: &[Value], streamed: bool) -> ResponseTemplate {
    if streamed {
        sse(&frames(blocks))
    } else {
        ResponseTemplate::new(200).set_body_json(message(blocks))
    }
}

/// Serve `blocks` to `req`; the search items the client's render is handed.
async fn served(blocks: &[Value], req: ChatRequest, streamed: bool) -> Vec<Value> {
    served_by(upstream(blocks, streamed), req, streamed).await
}

/// [`served`] for an upstream that answers with `reply`.
async fn served_by(reply: ResponseTemplate, mut req: ChatRequest, streamed: bool) -> Vec<Value> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    let mut cfg = AnthropicApiConfig::new("p", "synthetic");
    cfg.base_url = server.uri();
    let provider = AnthropicApiProvider::new(cfg);
    if !streamed {
        let resp = provider.complete(req).await.expect("complete");
        let MessageContent::Parts(parts) = &resp.choices[0].message.content else {
            return Vec::new();
        };
        return parts.iter().filter_map(item_of).collect();
    }
    req.stream = Some(true);
    let mut chunks = provider.stream(req).await.expect("stream");
    let mut items = Vec::new();
    while let Some(chunk) = chunks.next().await {
        for event in chunk.expect("chunk").opaque_events {
            if let OpaqueSseEvent::OutputItem { item } = event {
                items.push(item);
            }
        }
    }
    items
}

fn item_of(part: &ContentPart) -> Option<Value> {
    let ContentPart::Other {
        type_tag, extras, ..
    } = part
    else {
        return None;
    };
    let mut item = extras.clone();
    item.insert("type".into(), json!(type_tag));
    (type_tag == "web_search_call").then_some(Value::Object(item))
}

/// What a reply that searched holds and the client is not sent is one loss,
/// however much of it there is. A search that arrives whole is none.
#[tokio::test]
async fn what_a_responses_client_loses_of_a_reply_that_searched_counts_once() {
    const URL: &str = "https://example.com/a";
    let long = format!("https://example.com/{}", "a".repeat(300 * 1024));
    let pair = || vec![used("srvtoolu_1", "q"), found("srvtoolu_1", &[URL])];
    let responses = RequestProvenance::ResponsesIngress;
    let rows = [
        ("a search", pair(), responses, 1, 0),
        (
            "a result with no search",
            vec![found("srvtoolu_9", &[URL])],
            responses,
            0,
            1,
        ),
        (
            "a result sent twice",
            [pair(), vec![found("srvtoolu_1", &[URL])]].concat(),
            responses,
            1,
            1,
        ),
        (
            "another tool beside it",
            [pair(), code().to_vec(), code().to_vec()].concat(),
            responses,
            1,
            1,
        ),
        (
            "another tool before it",
            [code().to_vec(), pair()].concat(),
            responses,
            1,
            1,
        ),
        (
            "too large",
            vec![
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[&long, &long]),
            ],
            responses,
            1,
            1,
        ),
        ("another tool alone", code().to_vec(), responses, 0, 0),
        (
            "a Messages client",
            pair(),
            RequestProvenance::AnthropicIngress,
            0,
            0,
        ),
        (
            "a Chat client",
            pair(),
            RequestProvenance::OpenaiIngress,
            0,
            0,
        ),
    ];
    for (name, blocks, provenance, items, losses) in rows {
        for streamed in [false, true] {
            let slot = RequestObservation::new();
            let mut req = from_client(provenance, vec![]);
            req.tools = None;
            req.routectl_internal.observation = Some(slot.clone());
            let before = drops("output_item_unrepresentable");

            let shown = served(&blocks, req, streamed).await;

            let context = format!("{name}, streamed={streamed}");
            assert_eq!(shown.len(), items, "{context}: {shown:?}");
            let counted = drops("output_item_unrepresentable") - before;
            assert_eq!(counted, losses, "{context}");
            assert_eq!(slot.snapshot().translation_drops, losses, "{context}");
        }
    }
}

fn cited(text: &str, citations: Value) -> Value {
    json!({"type": "text", "text": text, "citations": citations})
}

fn page(url: &str) -> Value {
    json!({"type": "web_search_result_location", "url": url, "title": "TITLE-SENTINEL",
           "cited_text": "TEXT-SENTINEL", "encrypted_index": "COPY-SENTINEL"})
}

/// A citation OpenAI has no form for, one of no text and one past the size
/// limit are one loss a reply. A page cited in OpenAI's form is none.
#[tokio::test]
async fn a_citation_a_responses_client_cannot_be_sent_counts_once() {
    const URL: &str = "https://example.com/a";
    let long = format!("https://example.com/{}", "a".repeat(300 * 1024));
    let of_document = json!({"type": "char_location", "cited_text": "c", "document_index": 0});
    let responses = RequestProvenance::ResponsesIngress;
    let rows = [
        (
            "a page",
            vec![cited("a", json!([page(URL), page(URL)]))],
            responses,
            0,
        ),
        (
            "another kind, twice",
            vec![
                cited("a", json!([of_document, page(URL)])),
                cited("b", json!([of_document])),
            ],
            responses,
            1,
        ),
        ("no text", vec![cited("", json!([page(URL)]))], responses, 1),
        (
            "too large",
            vec![cited("a", json!([page(&long)]))],
            responses,
            1,
        ),
        (
            "a Messages client",
            vec![cited("a", json!([of_document]))],
            RequestProvenance::AnthropicIngress,
            0,
        ),
    ];
    for (name, blocks, provenance, losses) in rows {
        for streamed in [false, true] {
            let slot = RequestObservation::new();
            let mut req = from_client(provenance, vec![]);
            req.tools = None;
            req.routectl_internal.observation = Some(slot.clone());
            let before = drops("citation_unrepresentable");

            served(&blocks, req, streamed).await;

            let context = format!("{name}, streamed={streamed}");
            assert_eq!(
                drops("citation_unrepresentable") - before,
                losses,
                "{context}"
            );
            assert_eq!(slot.snapshot().translation_drops, losses, "{context}");
        }
    }
}

/// Thinking after a search that has no text is one loss a reply for a Chat
/// client that was offered a search, and none for a client that keeps it.
#[tokio::test]
async fn thinking_a_chat_client_cannot_be_sent_counts_once() {
    const URL: &str = "https://example.com/a";
    let late = json!({"type": "redacted_thinking", "data": "d"});
    let searched = [used("srvtoolu_1", "q"), found("srvtoolu_1", &[URL])];
    let after = [&searched[..], &[late.clone(), late.clone()]].concat();
    let before = [&[late][..], &searched].concat();
    let offered = || {
        let mut req = from_client(RequestProvenance::OpenaiIngress, vec![]);
        routectl_core::tool_def::offer_chat_search(&mut req, &Map::new());
        req
    };
    let plain = || from_client(RequestProvenance::OpenaiIngress, vec![function("look")]);
    let rows = [
        ("after a search", &after, offered(), 1),
        ("before it", &before, offered(), 0),
        ("no search offered", &after, plain(), 0),
        ("a Responses client", &after, codex(vec![]), 0),
    ];
    for (name, blocks, req, expected) in rows {
        for streamed in [false, true] {
            let slot = RequestObservation::new();
            let mut req = req.clone();
            req.routectl_internal.observation = Some(slot.clone());
            let before = drops("thinking_after_search_unsupported");

            served(blocks, req, streamed).await;

            let counted = drops("thinking_after_search_unsupported") - before;
            assert_eq!(counted, expected, "{name}, streamed={streamed}");
            assert_eq!(
                slot.snapshot().translation_drops,
                expected,
                "{name}, streamed={streamed}"
            );
        }
    }
}

/// On a target whose missing thinking routectl puts back from its cache by the
/// call it led to, a turn that searched gets back only what stood before the
/// search. The history holds no thinking itself.
#[tokio::test]
async fn thinking_from_after_a_search_is_not_put_back_from_the_cache() {
    const URL: &str = "https://example.com/a";
    let thought = |text: &str| json!({"type": "thinking", "thinking": text, "signature": text});
    let blocks = [
        thought("EARLY"),
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[URL]),
        thought("LATE"),
        json!({"type": "tool_use", "id": "toolu_1", "name": "look", "input": {}}),
    ];
    let mut next = from_client(RequestProvenance::AnthropicIngress, vec![function("look")]);
    let mut turn = next.messages[0].clone();
    turn.role = Role::Assistant;
    turn.content = MessageContent::Null;
    turn.tool_calls = Some(vec![json!({"id": "toolu_1", "type": "function",
        "function": {"name": "look", "arguments": "{}"}})]);
    let mut answer = next.messages[0].clone();
    answer.role = Role::Tool;
    answer.tool_call_id = Some("toolu_1".into());
    next.messages = vec![next.messages[0].clone(), turn, answer].into();
    next.provider_extras = Some(json!({"context_management": {"edits": [
        {"type": "clear_thinking_20251015", "keep": "all"}]}}));
    let rows = [
        ("offered", true, vec!["EARLY"]),
        ("not offered", false, vec!["EARLY", "LATE"]),
    ];
    for (name, is_offered, expected) in rows {
        for streamed in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(upstream(&blocks, streamed))
                .up_to_n_times(1)
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .respond_with(upstream(&[], false))
                .mount(&server)
                .await;
            let mut cfg = AnthropicApiConfig::new("claude", "synthetic");
            cfg.base_url = server.uri();
            cfg.context_management = true;
            let provider = AnthropicApiProvider::new(cfg);
            let look = vec![function("look")];
            let mut req = from_client(RequestProvenance::OpenaiIngress, look);
            if is_offered {
                routectl_core::tool_def::offer_chat_search(&mut req, &Map::new());
            }

            if streamed {
                req.stream = Some(true);
                let mut chunks = provider.stream(req).await.expect("stream");
                while let Some(chunk) = chunks.next().await {
                    chunk.expect("chunk");
                }
            } else {
                provider.complete(req).await.expect("complete");
            }

            provider.complete(next.clone()).await.expect("next");
            let received = server.received_requests().await.expect("recording");
            let sent: Value = serde_json::from_slice(&received[1].body).expect("body");
            let blocks = sent["messages"][1]["content"].as_array().expect("blocks");
            let thoughts = blocks.iter().filter_map(|block| block["thinking"].as_str());
            let thoughts: Vec<&str> = thoughts.collect();
            assert_eq!(thoughts, expected, "{name}, streamed={streamed}");
        }
    }
}

/// A citation that comes when no text block is open has no text to stand on.
#[tokio::test]
async fn a_streamed_citation_after_its_block_closed_counts_as_lost() {
    let late = |frames: &mut Vec<Value>, at: usize| {
        let citation = page("https://example.com/a");
        let delta = json!({"type": "citations_delta", "citation": citation});
        frames.insert(
            at,
            json!({"type": "content_block_delta", "index": 0, "delta": delta}),
        );
    };
    // The frames of one block: message_start, its start, its stop, the end.
    for (name, at, losses) in [("inside its block", 2, 0), ("after it", 3, 1)] {
        let mut frames = frames(&[json!({"type": "text", "text": "a"})]);
        late(&mut frames, at);
        let mut req = codex(vec![]);
        req.tools = None;
        let before = drops("citation_unrepresentable");

        served_by(sse(&frames), req, true).await;

        let counted = drops("citation_unrepresentable") - before;
        assert_eq!(counted, losses, "{name}");
    }
}

/// Citations stop at the limit on one block, and count with the searches
/// toward the limit on one reply.
#[test]
fn the_citations_of_one_claude_reply_stay_inside_the_capture_limits() {
    let url = |at: usize| format!("https://example.com/{at}/{}", "a".repeat(100 * 1024));
    let mut searches = ClaudeSearches::default();
    searches.open_text(None);
    searches.push_text("ab");
    for at in 0..3 {
        searches.cite(&page(&url(at)));
    }
    assert!(
        searches.lost_citation(),
        "the third is past one block's limit"
    );
    assert_eq!(searches.close_text().len(), 2);

    let mut searches = ClaudeSearches::default();
    for at in 0..30 {
        let id = format!("srvtoolu_{at}");
        searches.open_block(&used(&id, "q"));
        searches.close_block();
        searches.open_block(&found(&id, &[&url(at)]));
        searches.close_block();
    }
    assert!(!searches.lost_citation());
    let mut held = 0;
    for at in 0..30 {
        searches.open_text(Some(&json!([page(&url(at))])));
        searches.push_text("a");
        held += searches.close_text().len();
    }
    assert!(searches.lost_citation());
    assert!((5..=11).contains(&held), "{held} beside 30 searches");
}

/// A log line may name the kinds of block lost, never what a search asked for
/// or found.
#[tokio::test]
#[tracing_test::traced_test]
async fn no_query_address_or_copy_of_a_claude_search_is_logged() {
    let long = format!("https://URL-SENTINEL.example/{}", "a".repeat(300 * 1024));
    let mut blocks = vec![
        used("srvtoolu_1", "QUERY-SENTINEL"),
        found("srvtoolu_1", &["https://URL-SENTINEL.example/a", &long]),
        found("srvtoolu_9", &["https://URL-SENTINEL.example/b"]),
    ];
    blocks.extend(code());
    blocks.push(cited(
        "a",
        json!([page("https://URL-SENTINEL.example/c"),
               {"type": "char_location", "cited_text": "TEXT-SENTINEL"}]),
    ));
    for streamed in [false, true] {
        let mut req = codex(vec![]);
        req.tools = None;

        let shown = served(&blocks, req, streamed).await;

        assert!(
            json!(shown).to_string().contains("URL-SENTINEL"),
            "the client is shown it"
        );
    }
    assert!(
        logs_contain("code_execution_tool_result"),
        "the kinds are logged"
    );
    assert!(logs_contain("past the size limit"), "the cut is logged");
    assert!(logs_contain("dropping citations"), "the loss is logged");
    logs_assert(|lines: &[&str]| {
        let mut ours = lines.iter().filter(|line| line.contains("routectl"));
        match ours.find(|line| line.contains("-SENTINEL")) {
            Some(line) => Err(line.chars().take(200).collect()),
            None => Ok(()),
        }
    });
}

/// Every id is unique in its reply, whatever Claude calls the searches, plain,
/// and no longer than OpenAI takes back.
#[test]
fn own_item_ids_are_unique_plain_and_short() {
    let long = "x".repeat(500);
    let mut searches = ClaudeSearches::default();
    let mut seen = std::collections::BTreeSet::new();
    for id in [
        "srvtoolu_1",
        "srvtoolu_1",
        "",
        "caf\u{e9}/\u{6771}",
        &long,
        &long,
    ] {
        assert!(searches.open_block(&used(id, "q")));
        assert_eq!(searches.close_block(), None, "a call alone makes no item");
        assert!(searches.open_block(&found(id, &[])));

        let item = searches.close_block().expect("the item");

        let own = item["id"].as_str().expect("id").to_owned();
        let rest = own.strip_prefix("ws_routectl_").expect("prefix");
        assert!(
            rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{own}"
        );
        assert!(own.len() <= 64, "{own}");
        assert!(seen.insert(own.clone()), "{own} twice");
    }
}

/// The addresses of one reply's searches stop at the limit on everything a
/// stream may hold, and streamed input past the limit on one block is cut.
#[test]
fn the_searches_of_one_claude_reply_stay_inside_the_capture_limits() {
    let url = format!("https://example.com/{}", "a".repeat(200 * 1024));
    let mut searches = ClaudeSearches::default();
    let mut held = 0;
    for at in 0..40 {
        let id = format!("srvtoolu_{at}");
        searches.open_block(&used(&id, "q"));
        searches.close_block();
        searches.open_block(&found(&id, &[&url]));
        let item = searches.close_block().expect("the item");
        held += item["action"]["sources"].to_string().len();
        assert_eq!(item["status"], "completed");
    }
    assert!(
        held > 3 * 1024 * 1024 && held <= 4 * 1024 * 1024 + 40 * 64,
        "{held}"
    );

    let mut searches = ClaudeSearches::default();
    searches.open_block(&used("srvtoolu_1", ""));
    searches.push_input("{\"query\":\"");
    for _ in 0..40 {
        searches.push_input(&"\u{e9}".repeat(16 * 1024));
    }
    searches.push_input("\"}");
    searches.close_block();
    let items = searches.unanswered();
    assert_eq!(items[0]["action"]["query"], "");
    assert_eq!(items[0]["status"], "incomplete");
}

/// Input that streams in parts wins over what the opening carried.
#[test]
fn a_query_comes_from_the_streamed_input_else_from_the_opening() {
    let rows = [
        (
            "streamed",
            vec!["", "{\"query\":\"caf", "\u{e9}\"}"],
            "caf\u{e9}",
        ),
        ("opening only", vec![], "opening"),
        ("not JSON", vec!["{\"query\":"], ""),
    ];
    for (name, parts, query) in rows {
        let mut searches = ClaudeSearches::default();
        searches.open_block(&used("srvtoolu_1", "opening"));
        for part in parts {
            searches.push_input(part);
        }
        searches.close_block();

        let items = searches.unanswered();

        assert_eq!(items[0]["action"]["query"], query, "{name}");
    }
}

/// Thinking goes back among the parts of a reply that searched or cites a
/// page. Any other reply keeps its parts as they were.
#[test]
fn thinking_is_put_among_the_parts_of_a_converted_reply_alone() {
    let thinking = json!({"type": "thinking", "thinking": "hm", "signature": "sig"});
    let plain = json!({"type": "text", "text": "Open."});
    let page = page("https://example.com/a");
    let rows = [
        ("plain", vec![plain.clone()], false),
        (
            "searched",
            vec![used("srvtoolu_1", "q"), found("srvtoolu_1", &[]), plain],
            true,
        ),
        ("cites a page", vec![cited("Open.", json!([page]))], true),
    ];
    for (name, rest, is_converted) in rows {
        let blocks = [vec![thinking.clone()], rest.clone()].concat();
        let places = super::thinking_places(&message(&blocks));
        let mut parts: Vec<ContentPart> =
            serde_json::from_value(Value::Array(rest)).expect("parts");

        let converted = ClaudeSearches::default().convert_parts(&mut parts, places);

        assert_eq!(converted, is_converted, "{name}");
        let sent = serde_json::to_value(&parts).expect("parts serialize");
        let kinds: Vec<&Value> = sent
            .as_array()
            .expect("parts")
            .iter()
            .map(|part| &part["type"])
            .collect();
        let held = kinds.iter().filter(|kind| **kind == "thinking").count();
        assert_eq!(held, usize::from(is_converted), "{name}: {kinds:?}");
    }
}

/// Each place stands for one reasoning detail of the reply, so a block that
/// becomes no detail has none.
#[test]
fn thinking_places_pair_with_the_reasoning_details_of_the_reply() {
    let blocks = [
        json!({"type": "thinking", "thinking": ""}),
        json!({"type": "thinking", "thinking": "one"}),
        json!({"type": "redacted_thinking", "data": "opaque"}),
        json!({"type": "text", "text": "Open."}),
        json!({"type": "thinking", "thinking": "", "signature": "sig"}),
    ];
    let body = message(&blocks);

    let places = super::thinking_places(&body);

    let reply = crate::anthropic_api::response::normalize("test", body).expect("reply parses");
    let details = &reply.choices[0].message.reasoning_details;
    assert_eq!(details.len(), 3);
    assert_eq!(places.len(), details.len());
}

/// Claude is sent no choice of a remote server's tool. What it is sent instead,
/// and every count, are the same whatever the tool is called.
#[test]
fn a_remote_servers_tool_of_the_searchs_name_is_left_out_like_any_other() {
    use crate::translation_drop_metrics::translation_policy_action_snapshot;
    type Counts = std::collections::BTreeMap<&'static str, u64>;
    let counts = || -> Counts {
        let drops = translation_drop_snapshot();
        let drops = drops
            .into_iter()
            .map(|entry| (entry.drop_class, entry.drop_count));
        let policy = translation_policy_action_snapshot();
        let policy = policy
            .into_iter()
            .map(|entry| (entry.policy_class, entry.action_count));
        drops.chain(policy).collect()
    };
    let sent = |name: &str| {
        let mut req = codex(vec![function("look"), search(json!({}))]);
        req.tool_choice = Some(json!({"type": "mcp", "server_label": "s", "name": name}));
        let before = counts();
        let body = body(&req);
        let mut added = counts();
        for (class, count) in &mut added {
            *count -= before.get(class).copied().unwrap_or_default();
        }
        added.retain(|_, count| *count > 0);
        (body, added)
    };

    let other = sent("find");
    let named = sent("web_search");

    assert_eq!(named, other);
    assert_eq!(other.1, Counts::from([("hosted_mcp_tool_withheld", 1)]));
}
