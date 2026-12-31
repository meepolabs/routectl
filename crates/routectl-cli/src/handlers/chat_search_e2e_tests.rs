//! A Chat client's `web_search_options`: the search each target is sent, what
//! a target without one loses, and where the request goes when a target
//! refuses it. Every request runs through the real `ingress_handle`.
//! Upstreams are loopback mocks; no test leaves the host.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Bytes, to_bytes};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy};
use routectl_testkit::{CapturedEvent, with_capture};
use routectl_usage::CHANNEL_CAPACITY;
use routectl_usage::test_support::start_writer;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::codex_search_e2e_tests::{text, upstream_with};
use super::ingress_handle::ingress_handle;
use super::reply_content_e2e_tests::chat_reply;
use super::zero_detection_tests::{
    ALIAS, BedrockShape, Case, Egress, Ingress, PROVIDER, UPSTREAM, anthropic_complete,
    anthropic_provider, bedrock_case, case, chat_complete, chat_provider, converse_complete,
    json_headers, responses_provider, responses_stream, router_for,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

// ---------------------------------------------------------------------------
// One request and its ledger row
// ---------------------------------------------------------------------------

/// What one request left behind.
pub(super) struct Served {
    pub(super) client: Vec<u8>,
    /// The bodies the upstream received.
    pub(super) sent: Vec<Value>,
    /// The losses its ledger row names, as `lane/class`.
    pub(super) losses: Vec<String>,
    /// The search count of the row.
    pub(super) searches: Option<String>,
    pub(super) events: Vec<CapturedEvent>,
    /// The text of every column of the row.
    pub(super) row: String,
}

impl Served {
    /// The warnings of the request, less the one that says what a target was
    /// seen to do for the first time, whoever asked.
    pub(super) fn warnings(&self) -> Vec<&str> {
        const LEARNED: &str = "response-evidence capability observation acted";
        let warned = self
            .events
            .iter()
            .filter(|e| e.level <= tracing::Level::WARN && e.message != LEARNED);
        warned.map(|e| e.message.as_str()).collect()
    }
}

/// Serve `probe`, a Chat client's request, and wait for its ledger row.
pub(super) async fn served(probe: &Case) -> Served {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(probe.upstream.clone())
        .mount(&server)
        .await;
    Box::pin(served_by(probe, &server)).await
}

/// As [`served`], by the mocks already on `server`.
async fn served_by(probe: &Case, server: &MockServer) -> Served {
    let router = router_for(probe, &server.uri()).await;
    let dir = tempfile::tempdir().expect("ledger dir");
    let path = dir.path().join("usage.db");
    let (usage, _writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test_with_usage(swap, usage.clone());
    let body = Ok(Bytes::from(probe.body.to_string()));
    let exchange = Box::pin(async {
        let resp = ingress_handle(state, json_headers(), None, body, OpenAiIngress).await;
        let status = resp.status();
        let client = to_bytes(resp.into_body(), usize::MAX).await.expect("body");
        assert!(status.is_success(), "{status} {client:?}");
        client.to_vec()
    });
    let (client, events) = with_capture(exchange).await;
    let deadline = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
    while usage.counters().persisted() < 1 {
        assert!(Instant::now() < deadline, "the row never landed");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let db = routectl_usage::open(path).expect("open ledger");
    let (extra, searches, row): (Option<String>, _, _) = db
        .conn()
        .query_row("SELECT * FROM requests", [], |row| {
            let columns = 0..row.as_ref().column_count();
            let texts = columns.filter_map(|at| row.get::<_, String>(at).ok());
            let texts: Vec<String> = texts.collect();
            Ok((
                row.get("extra")?,
                row.get("server_tool_use")?,
                texts.join("\n"),
            ))
        })
        .expect("one row");
    let extra: Value = extra.map_or(Value::Null, |e| serde_json::from_str(&e).expect("extra"));
    let losses = extra["translation_kinds"]["dropped"].as_array().cloned();
    let received = server.received_requests().await.expect("recording");
    Served {
        client,
        sent: received
            .iter()
            .map(|r| serde_json::from_slice(&r.body).expect("upstream body"))
            .collect(),
        losses: losses
            .into_iter()
            .flatten()
            .map(|loss| loss.as_str().expect("a name").to_owned())
            .collect(),
        searches,
        events,
        row,
    }
}

/// A Chat request with `option` and the members of `more`.
pub(super) fn asking(option: &Value, more: &Value, streamed: bool) -> Value {
    let mut body = json!({"model": ALIAS, "max_tokens": 64, "stream": streamed,
        "messages": [{"role": "user", "content": "hi"}], "web_search_options": option});
    for (key, value) in more.as_object().expect("members") {
        body[key] = value.clone();
    }
    body
}

pub(super) fn function(name: &str) -> Value {
    json!({"type": "function", "function": {"name": name, "parameters": {"type": "object"}}})
}

/// Claude's answer of a request that ran no search.
fn plain_claude(streamed: bool) -> ResponseTemplate {
    upstream_with(&[text("ok")], "end_turn", &json!({}), streamed)
}

fn on_claude(option: &Value, more: &Value, streamed: bool) -> Case {
    let body = asking(option, more, streamed);
    let reply = plain_claude(streamed);
    case("claude", Ingress::Chat, body, reply, anthropic_provider)
}

fn on_openai(login: Egress, option: &Value, more: &Value, streamed: bool) -> Case {
    let body = asking(option, more, streamed);
    let mut probe = case(
        "openai",
        Ingress::Chat,
        body,
        responses_stream(),
        responses_provider,
    );
    probe.egress = login;
    probe
}

const OPENAI_LOSS: &str = "openai-responses/search_setting_unsupported";
const CLAUDE_LOSS: &str = "anthropic/search_setting_unsupported";

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// The option goes out as the target's own search tool, its location flat and
/// a setting the target has none for counted once.
#[tokio::test]
async fn the_option_reaches_openai_and_claude_as_their_own_search_tool() {
    let city = json!({"type": "approximate", "approximate": {"city": "Z\u{fc}rich",
        "country": "CH", "region": null, "timezone": "Europe/Zurich"}});
    let flat = json!({"type": "approximate", "city": "Z\u{fc}rich", "country": "CH",
                      "timezone": "Europe/Zurich"});
    // (row, option, settings at OpenAI, at Claude, loss at OpenAI, at Claude)
    let rows = [
        ("empty", json!({}), json!({}), json!({}), false, false),
        (
            "full",
            json!({"search_context_size": "low", "user_location": city}),
            json!({"search_context_size": "low", "user_location": flat}),
            json!({"user_location": flat}),
            false,
            true,
        ),
        (
            "location alone",
            json!({"user_location": city}),
            json!({"user_location": flat}),
            json!({"user_location": flat}),
            false,
            false,
        ),
        (
            "nulls",
            json!({"search_context_size": null, "user_location": null}),
            json!({}),
            json!({}),
            false,
            false,
        ),
        (
            "an empty location",
            json!({"user_location": {"type": "approximate", "approximate": {}}}),
            json!({}),
            json!({}),
            false,
            false,
        ),
        (
            "unknown members",
            json!({"depth": 3, "type": "x", "user_location": {"type": "approximate",
                   "approximate": {"country": "CH", "zip": "8000"}}}),
            json!({"user_location": {"type": "approximate", "country": "CH"}}),
            json!({"user_location": {"type": "approximate", "country": "CH"}}),
            true,
            true,
        ),
        (
            "members of a wrong type",
            json!({"search_context_size": 1, "user_location": "CH"}),
            json!({}),
            json!({}),
            true,
            true,
        ),
        (
            "a location of another kind",
            json!({"user_location": {"type": "exact", "approximate": {"country": "CH"}}}),
            json!({}),
            json!({}),
            true,
            true,
        ),
    ];
    let with = |own: Value, settings: &Value| {
        let mut tool = own;
        for (key, value) in settings.as_object().expect("settings") {
            tool[key] = value.clone();
        }
        tool
    };
    let logins = [
        ("api key", Egress::Entry(responses_provider)),
        ("chatgpt login", Egress::ResponsesChatgptOauth),
    ];
    for (row, option, at_openai, at_claude, openai_loses, claude_loses) in &rows {
        for streamed in [false, true] {
            for beside in [json!({}), json!({"tools": [function("look")]})] {
                let is_alone = beside == json!({});
                for (login, egress) in &logins {
                    // Act
                    let probe = on_openai(*egress, option, &beside, streamed);
                    let served = served(&probe).await;

                    // Assert
                    let context = format!("{row}, {login}, alone={is_alone}, stream={streamed}");
                    let search = with(json!({"type": "web_search"}), at_openai);
                    let look = json!({"type": "function", "name": "look",
                                      "parameters": {"type": "object"}});
                    let tools = if is_alone {
                        json!([search])
                    } else {
                        json!([look, search])
                    };
                    assert_eq!(served.sent.len(), 1, "{context}");
                    let sent = &served.sent[0];
                    assert_eq!(sent["tools"], tools, "{context}");
                    assert_eq!(sent["tool_choice"], Value::Null, "{context}");
                    assert_eq!(sent["max_tool_calls"], Value::Null, "{context}");
                    assert_eq!(sent["web_search_options"], Value::Null, "{context}");
                    let losses: &[&str] = if *openai_loses { &[OPENAI_LOSS] } else { &[] };
                    assert_eq!(served.losses, losses, "{context}");
                    assert!(
                        !served.sent[0].to_string().contains("action.sources"),
                        "{context}"
                    );
                    assert_eq!(served.warnings(), [""; 0], "{context}");
                }

                // Act
                let served = served(&on_claude(option, &beside, streamed)).await;

                // Assert
                let context = format!("{row}, claude, alone={is_alone}, stream={streamed}");
                let own = json!({"type": "web_search_20250305", "name": "web_search"});
                let search = with(own, at_claude);
                let look = json!({"name": "look", "input_schema": {"type": "object"}});
                let tools = if is_alone {
                    json!([search])
                } else {
                    json!([look, search])
                };
                assert_eq!(served.sent.len(), 1, "{context}");
                assert_eq!(served.sent[0]["tools"], tools, "{context}");
                assert_eq!(served.sent[0]["tool_choice"], Value::Null, "{context}");
                assert_eq!(
                    chat_reply(&served.client, streamed).content,
                    "ok",
                    "{context}"
                );
                assert_eq!(served.searches, None, "{context}: none ran");
                assert!(!served.row.contains("Z\u{fc}rich"), "{context}: the ledger");
                // A TRACE line holds the whole body, as every request's does.
                let names_it = |e: &&CapturedEvent| {
                    e.level < tracing::Level::TRACE && format!("{e:?}").contains("Z\u{fc}rich")
                };
                assert_eq!(
                    served.events.iter().filter(names_it).count(),
                    0,
                    "{context}"
                );
                let losses: &[&str] = if *claude_loses { &[CLAUDE_LOSS] } else { &[] };
                assert_eq!(served.losses, losses, "{context}");
                assert_eq!(served.warnings(), [""; 0], "{context}");
            }
        }
    }
}

/// An option that is no object asks for nothing: it stays a member of the
/// client's own format, which another format's target is not sent and counts.
#[tokio::test]
async fn an_option_that_is_no_object_is_treated_as_any_other_unknown_member() {
    for option in [Value::Null, json!("high"), json!([]), json!(true)] {
        let api_key = Egress::Entry(responses_provider);
        let probes = [
            (
                "openai-responses",
                on_openai(api_key, &option, &json!({}), false),
            ),
            ("anthropic", on_claude(&option, &json!({}), false)),
        ];
        for (lane, probe) in probes {
            // Act
            let served = served(&probe).await;

            // Assert
            assert_eq!(served.sent[0]["tools"], Value::Null, "{lane}, {option}");
            let loss = format!("{lane}/foreign_dialect_extra");
            assert_eq!(served.losses, [loss], "{lane}, {option}");
        }
    }
}

fn gemini_provider(base: &str) -> ProviderEntry {
    ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
}

pub(super) fn gemini_complete() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                        "finishReason": "STOP", "index": 0}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4}
    }))
}

/// Every target with no search to send answers the request without one, and
/// the request counts one loss. A Chat target is sent the option as written
/// and loses nothing.
#[tokio::test]
async fn a_target_without_a_search_answers_without_it_and_counts_the_loss_once() {
    let option = json!({"search_context_size": "low", "depth": 3});
    let of = |egress: Egress, reply: ResponseTemplate, more: &Value| {
        let body = asking(&option, more, false);
        let mut probe = case("lane", Ingress::Chat, body, reply, chat_provider);
        probe.egress = egress;
        probe
    };
    let bedrock = |shape: BedrockShape, reply: ResponseTemplate, more: &Value| {
        let mut probe = bedrock_case("bedrock", shape, asking(&option, more, false), reply);
        probe.ingress = Ingress::Chat;
        probe
    };
    let hosted = "hosted_web_search_unrepresentable";
    for more in [json!({}), json!({"tools": [function("look")]})] {
        let rows = [
            (
                "claude on mantle",
                of(Egress::AnthropicMantle, anthropic_complete(), &more),
                vec![format!("anthropic/{hosted}")],
            ),
            (
                "bedrock invoke",
                bedrock(BedrockShape::Invoke, anthropic_complete(), &more),
                vec![format!("bedrock-invoke/{hosted}")],
            ),
            (
                "bedrock converse",
                bedrock(BedrockShape::Converse, converse_complete(), &more),
                vec!["bedrock-converse/builtin_tool_unrepresentable".into()],
            ),
            (
                "openai on mantle",
                of(Egress::ResponsesMantle, responses_stream(), &more),
                vec!["openai-responses/unknown_member_withheld".into()],
            ),
            (
                "gemini",
                of(Egress::Entry(gemini_provider), gemini_complete(), &more),
                vec![format!("gemini/{hosted}")],
            ),
            (
                "chat",
                of(Egress::Entry(chat_provider), chat_complete(), &more),
                vec![],
            ),
            (
                "chat on mantle",
                of(Egress::ChatMantle, chat_complete(), &more),
                vec![],
            ),
        ];
        for (lane, probe, losses) in rows {
            // Act
            let served = served(&probe).await;

            // Assert
            let context = format!("{lane}, {more}");
            assert_eq!(served.losses, losses, "{context}");
            let [sent] = &served.sent[..] else {
                panic!("{context}: {} requests", served.sent.len());
            };
            let sent_option = &sent["web_search_options"];
            if losses.is_empty() {
                assert_eq!(sent_option, &option, "{context}");
                assert_eq!(served.warnings(), [""; 0], "{context}");
            } else {
                assert!(
                    !sent.to_string().contains("web_search"),
                    "{context}: {sent}"
                );
            }
            let has_look = sent.to_string().contains("\"look\"");
            assert_eq!(has_look, more != json!({}), "{context}: {sent}");
        }
    }
}

/// Claude tells tools apart by name, so the client's own function called
/// `web_search` keeps the search out there. OpenAI is sent both.
#[tokio::test]
async fn a_function_of_the_searchs_name_keeps_the_search_out_at_claude_alone() {
    let more = json!({"tools": [function("web_search")]});

    let claude = served(&on_claude(&json!({}), &more, false)).await;
    let api_key = Egress::Entry(responses_provider);
    let openai = served(&on_openai(api_key, &json!({}), &more, false)).await;

    assert_eq!(
        claude.sent[0]["tools"],
        json!([{"name": "web_search", "input_schema": {"type": "object"}}])
    );
    assert_eq!(
        claude.losses,
        ["anthropic/hosted_web_search_unrepresentable"]
    );
    assert_eq!(
        openai.sent[0]["tools"],
        json!([{"type": "function", "name": "web_search", "parameters": {"type": "object"}},
               {"type": "web_search"}])
    );
    assert_eq!(openai.losses, [""; 0]);
}

/// A search tool the client declares itself keeps its settings, or has them
/// counted as any other, whatever members the client writes on it, and the
/// option beside it offers no second one.
#[tokio::test]
async fn a_search_tool_the_client_declares_is_never_taken_for_the_option() {
    let filters = json!({"allowed_domains": ["example.com"]});
    let marked = |more: &Value| {
        let mut tool = json!({"type": "web_search", "web_search_options": {}});
        for (key, value) in more.as_object().expect("members") {
            tool[key] = value.clone();
        }
        tool
    };
    let restricted = marked(&json!({"filters": filters}));
    let bare = marked(&json!({}));
    let claude_tool = json!({"type": "web_search_20250305", "name": "web_search",
                             "allowed_domains": ["example.com"]});
    let at_openai = Egress::Entry(responses_provider);
    let mut claude_marked = claude_tool.clone();
    claude_marked["web_search_options"] = json!({});
    for option in [json!({}), Value::Null] {
        // A Chat client.
        let more = json!({"tools": [restricted]});
        let openai = served(&on_openai(at_openai, &option, &more, false)).await;
        let sent = openai.sent[0]["tools"].as_array().expect("tools");
        assert_eq!(sent.len(), 1, "{option}: {sent:?}");
        assert_eq!(sent[0]["filters"], filters, "{option}");

        let claude = served(&on_claude(&option, &more, false)).await;
        assert!(
            claude.losses.iter().any(|l| l.contains("hosted")),
            "{option}"
        );
        assert_eq!(claude.sent[0]["tools"], json!([]), "{option}");

        // On a Chat target a tool that looks just like the option's counts.
        for tool in [&restricted, &bare] {
            let body = asking(&option, &json!({"tools": [tool]}), false);
            let mut probe = case("chat", Ingress::Chat, body, chat_complete(), chat_provider);
            let lost = served(&probe).await;
            probe.body["tools"] = json!([{"type": "web_search"}]);
            let plain = served(&probe).await;
            assert_eq!(lost.warnings(), plain.warnings(), "{option}, {tool}");
            assert_eq!(lost.losses, plain.losses, "{option}, {tool}");
            assert!(!plain.losses.is_empty(), "{option}: the control lost it");
        }
    }

    // A Responses and a Messages client, whose own search tools are converted.
    let input = json!([{"type": "message", "role": "user", "content": "hi"}]);
    let codex = json!({"model": ALIAS, "input": input, "tools": [restricted]});
    let reply = plain_claude(false);
    let probe = case(
        "codex",
        Ingress::Responses,
        codex,
        reply,
        anthropic_provider,
    );
    let sent = received_upstream(&probe).await;
    assert_eq!(sent["tools"][0], claude_tool);
    let code = json!({"model": ALIAS, "max_tokens": 64, "tools": [claude_marked],
                      "messages": [{"role": "user", "content": "hi"}]});
    let reply = responses_stream();
    let probe = case(
        "claude code",
        Ingress::Anthropic,
        code,
        reply,
        responses_provider,
    );
    let sent = received_upstream(&probe).await;
    assert_eq!(
        sent["tools"],
        json!([{"type": "web_search", "filters": filters}])
    );
}

/// The body the upstream of `probe` is sent, whatever its client speaks.
async fn received_upstream(probe: &Case) -> Value {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(probe.upstream.clone())
        .mount(&server)
        .await;
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(
        router_for(probe, &server.uri()).await,
    )));
    let body = Ok(Bytes::from(probe.body.to_string()));
    let resp = match probe.ingress {
        Ingress::Responses => {
            ingress_handle(state, json_headers(), None, body, ResponsesIngress).await
        }
        _ => ingress_handle(state, json_headers(), None, body, AnthropicIngress).await,
    };
    assert!(resp.status().is_success(), "{}", resp.status());
    let received = server.received_requests().await.expect("recording");
    serde_json::from_slice(&received[0].body).expect("upstream body")
}

/// An operator's own `web_search_options` for a Claude target stays on the body
/// as written, beside the search the client's option became. The client's own
/// is never on it.
#[tokio::test]
async fn an_operators_own_option_stays_on_the_body_for_claude() {
    fn with_operators_option() -> ModelEntry {
        ModelEntry::new(PROVIDER, UPSTREAM)
            .with_payload_extras(json!({"web_search_options": {"operator": "own"}}))
    }
    let search = json!([{"type": "web_search_20250305", "name": "web_search"}]);
    for streamed in [false, true] {
        let mut probe = on_claude(&json!({}), &json!({}), streamed);
        let without = served(&probe).await;
        probe.model = with_operators_option;

        let with = served(&probe).await;

        let own = json!({"operator": "own"});
        assert_eq!(
            with.sent[0]["web_search_options"], own,
            "streamed={streamed}"
        );
        assert_eq!(with.sent[0]["tools"], search, "streamed={streamed}");
        assert_eq!(
            without.sent[0].get("web_search_options"),
            None,
            "streamed={streamed}"
        );
        assert_eq!(without.sent[0]["tools"], search, "streamed={streamed}");
    }
}

/// The search is offered where the client leaves the choice to the model. A
/// choice that demands a call, or lists the tools that may be called, means
/// tools the client can run, and one that forbids calls forbids this one: the
/// request goes out as if the option were not there, and its loss is counted.
#[tokio::test]
async fn a_choice_that_is_not_the_models_leaves_the_search_out() {
    let look = json!([function("look")]);
    let named = json!({"type": "function", "function": {"name": "look"}});
    let list = |mode: &str| json!({"type": "allowed_tools", "allowed_tools": {"mode": mode, "tools": [named]}});
    // (row, choice, whether the client has a tool, whether a search is offered)
    let rows = [
        ("auto", json!("auto"), true, true),
        ("auto alone", json!("auto"), false, true),
        ("null", Value::Null, true, true),
        ("an optional list", list("auto"), true, false),
        ("required", json!("required"), true, false),
        ("required alone", json!("required"), false, false),
        ("one function", named.clone(), true, false),
        ("a required list", list("required"), true, false),
        ("none", json!("none"), true, false),
        ("none alone", json!("none"), false, false),
    ];
    for (row, choice, has_tool, is_offered) in rows {
        let mut more = json!({"tool_choice": choice});
        if has_tool {
            more["tools"] = look.clone();
        }
        let api_key = Egress::Entry(responses_provider);
        let probe = |lane: &str, option: &Value| match lane {
            "anthropic" => on_claude(option, &more, false),
            _ => on_openai(api_key, option, &more, false),
        };
        for lane in ["anthropic", "openai-responses"] {
            // Act
            let with = served(&probe(lane, &json!({}))).await;
            let without = served(&probe(lane, &Value::Null)).await;

            // Assert
            let context = format!("{row}, {lane}");
            let searches = with.sent[0]["tools"].to_string().contains("web_search");
            assert_eq!(searches, is_offered, "{context}");
            if is_offered {
                let count = |sent: &Value| sent["tools"].as_array().map_or(0, Vec::len);
                assert_eq!(
                    count(&with.sent[0]),
                    count(&without.sent[0]) + 1,
                    "{context}"
                );
                assert!(!with.losses.concat().contains("foreign"), "{context}");
            } else {
                assert_eq!(with.sent, without.sent, "{context}");
                assert_eq!(with.losses, without.losses, "{context}");
                let loss = format!("{lane}/foreign_dialect_extra");
                assert!(with.losses.contains(&loss), "{context}: {:?}", with.losses);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Routing
// ---------------------------------------------------------------------------

/// A chain of `providers`, each aimed at its own mock, that answers `turns`
/// requests of `body`; how often each mock was sent a search, or was not.
async fn after_turns(
    providers: Vec<(ProviderEntry, MockServer)>,
    overrides: &str,
    body: &Value,
    turns: usize,
) -> Vec<Vec<bool>> {
    let sent = bodies_after_turns(providers, overrides, body, turns).await;
    let has_search = |body: &Value| body.to_string().contains("web_search");
    let searched = |bodies: &Vec<Value>| bodies.iter().map(has_search).collect();
    sent.iter().map(searched).collect()
}

/// The bodies each of `providers` was sent, as in [`after_turns`].
async fn bodies_after_turns(
    providers: Vec<(ProviderEntry, MockServer)>,
    overrides: &str,
    body: &Value,
    turns: usize,
) -> Vec<Vec<Value>> {
    let (statuses, sent) = answers_after_turns(providers, overrides, body, turns).await;
    assert_eq!(statuses, vec![200; turns]);
    sent
}

/// The status the client got for each turn, and the bodies each of `providers`
/// was sent.
async fn answers_after_turns(
    providers: Vec<(ProviderEntry, MockServer)>,
    overrides: &str,
    body: &Value,
    turns: usize,
) -> (Vec<u16>, Vec<Vec<Value>>) {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let mut config = Config {
        retry,
        ..Default::default()
    };
    if !overrides.is_empty() {
        config.capability = toml::from_str(overrides).expect("capability settings");
    }
    let mut chain = Vec::new();
    let mut servers = Vec::new();
    for (at, (entry, server)) in providers.into_iter().enumerate() {
        config.providers.insert(format!("p{at}"), entry);
        let model = ModelEntry::new(format!("p{at}"), "upstream");
        config.models.insert(format!("m{at}"), model);
        chain.push(format!("m{at}"));
        servers.push(server);
    }
    config
        .aliases
        .insert(ALIAS.into(), AliasValue::Chain(chain));
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let router = crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        Arc::new(routectl_auth::MemoryStore::new()),
        cookies.path().join("jar.json"),
        false,
    )
    .await
    .expect("build router");
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));
    let mut statuses = Vec::new();
    for _ in 0..turns {
        let body = Ok(Bytes::from(body.to_string()));
        let state = Arc::clone(&state);
        let resp = ingress_handle(state, json_headers(), None, body, OpenAiIngress).await;
        statuses.push(resp.status().as_u16());
        to_bytes(resp.into_body(), usize::MAX).await.expect("body");
    }
    let mut sent = Vec::new();
    for server in servers {
        let received = server.received_requests().await.expect("recording");
        let bodies = received.iter().map(|r| serde_json::from_slice(&r.body));
        sent.push(bodies.map(|body| body.expect("upstream body")).collect());
    }
    (statuses, sent)
}

/// The search never moves the request: not off a target that has none, not
/// after a refusal that names the search, on this turn or an earlier one, and
/// not under `unsupported`. The refusing target is asked again without it.
#[tokio::test]
async fn the_option_never_moves_a_request() {
    for streamed in [false, true] {
        for more in [json!({}), json!({"tools": [function("look")]})] {
            let refusing = || async {
                let server = MockServer::start().await;
                let refusal = ResponseTemplate::new(400).set_body_json(json!({
                    "type": "error", "error": {"type": "invalid_request_error",
                    "message": "'upstream' does not support tool types: web_search_20250305. \
                                Did you mean one of bash_20250124, custom?"}}));
                Mock::given(method("POST"))
                    .respond_with(move |sent: &wiremock::Request| {
                        if String::from_utf8_lossy(&sent.body).contains("web_search") {
                            refusal.clone()
                        } else {
                            plain_claude(streamed)
                        }
                    })
                    .mount(&server)
                    .await;
                (anthropic_provider(&server.uri()), server)
            };
            let answering = |provider: fn(&str) -> ProviderEntry, reply: ResponseTemplate| async move {
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .respond_with(reply)
                    .mount(&server)
                    .await;
                (provider(&server.uri()), server)
            };
            let openai = || answering(responses_provider, responses_stream());
            let claude = || answering(anthropic_provider, plain_claude(streamed));
            let body = asking(&json!({}), &more, streamed);
            let context = format!("{more}, streamed={streamed}");
            let unsupported = "[overrides.p0]\nunsupported = [\"web_search\"]\n";

            // Act
            let refused = after_turns(vec![refusing().await, openai().await], "", &body, 2).await;
            let switched_off =
                after_turns(vec![claude().await, openai().await], unsupported, &body, 1).await;
            let off_at_openai =
                after_turns(vec![openai().await, claude().await], unsupported, &body, 1).await;
            let gemini = answering(gemini_provider, gemini_complete()).await;
            let without = if streamed {
                None
            } else {
                Some(after_turns(vec![gemini, openai().await], "", &body, 1).await)
            };

            // Assert
            assert_eq!(refused, [vec![true, false, false], vec![]], "{context}");
            assert_eq!(switched_off, [vec![false], vec![]], "{context}");
            assert_eq!(off_at_openai, [vec![false], vec![]], "{context}");
            let stays = without.is_none_or(|sent| sent == [vec![false], vec![]]);
            assert!(stays, "{context}: a target without a search");
        }
    }
}

/// A refusal of the search by an OpenAI target is in no words routectl knows,
/// so the target is asked again without it on every turn, and keeps the
/// request. Listing the search as `unsupported` saves the refused attempt.
#[tokio::test]
async fn an_openai_refusal_costs_an_attempt_until_the_search_is_listed_unsupported() {
    let unsupported = "[overrides.p0]\nunsupported = [\"web_search\"]\n";
    for streamed in [false, true] {
        for (overrides, has_next, first) in [
            ("", false, &[true, false, true, false][..]),
            ("", true, &[true, false, true, false]),
            (unsupported, false, &[false, false]),
            (unsupported, true, &[false, false]),
        ] {
            // Arrange
            let refusing = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(|sent: &wiremock::Request| {
                    if String::from_utf8_lossy(&sent.body).contains("web_search") {
                        ResponseTemplate::new(400).set_body_json(json!({"error": {
                            "message": "this tool cannot be used here", "param": "tools",
                            "type": "invalid_request_error", "code": null}}))
                    } else {
                        responses_stream()
                    }
                })
                .mount(&refusing)
                .await;
            let mut chain = vec![(responses_provider(&refusing.uri()), refusing)];
            if has_next {
                let server = MockServer::start().await;
                Mock::given(method("POST"))
                    .respond_with(plain_claude(streamed))
                    .mount(&server)
                    .await;
                chain.push((anthropic_provider(&server.uri()), server));
            }
            let body = asking(&json!({}), &json!({}), streamed);

            // Act
            let (got, sent) = answers_after_turns(chain, overrides, &body, 2).await;

            // Assert
            let context = format!("{overrides:?}, next={has_next}, streamed={streamed}");
            let searches = |bodies: &Vec<Value>| -> Vec<bool> {
                let mut has = Vec::new();
                has.extend(bodies.iter().map(|b| b.to_string().contains("web_search")));
                has
            };
            assert_eq!(got, [200, 200], "{context}");
            assert_eq!(searches(&sent[0]), first, "{context}");
            assert!(sent.get(1).is_none_or(Vec::is_empty), "{context}");
        }
    }
}

/// `web_search` listed as `unsupported` for a Chat target is about a tool that
/// target is never sent: the client's own option still reaches it as written.
#[tokio::test]
async fn unsupported_leaves_the_option_of_a_chat_target_alone() {
    let unsupported = "[overrides.p0]\nunsupported = [\"web_search\"]\n";
    for more in [json!({}), json!({"tools": [function("look")]})] {
        let mut sent = Vec::new();
        for overrides in ["", unsupported] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(chat_complete())
                .mount(&server)
                .await;
            let target = vec![(chat_provider(&server.uri()), server)];
            let body = asking(&json!({"search_context_size": "low"}), &more, false);
            sent.push(bodies_after_turns(target, overrides, &body, 1).await);
        }
        let option = &sent[0][0][0]["web_search_options"];
        assert_eq!(option, &json!({"search_context_size": "low"}), "{more}");
        assert_eq!(sent[1], sent[0], "{more}");
    }
}

/// A search left out after a refusal, in words routectl knows or not, is a loss
/// of the request that lost it.
#[tokio::test]
async fn a_search_the_target_refused_counts_as_lost() {
    for message in [
        "'upstream' does not support tool types: web_search_20250305. \
         Did you mean one of bash_20250124, custom?",
        "Web search is not enabled for this organization.",
    ] {
        let refusal = json!({"type": "error", "error": {"type": "invalid_request_error",
        "message": message}});
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(wiremock::matchers::body_string_contains("web_search"))
            .respond_with(ResponseTemplate::new(400).set_body_json(refusal))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(anthropic_complete())
            .mount(&server)
            .await;
        let probe = on_claude(&json!({}), &json!({}), false);

        // Act
        let served = Box::pin(served_by(&probe, &server)).await;

        // Assert
        assert_eq!(served.sent.len(), 2);
        assert_eq!(served.losses, ["anthropic/foreign_dialect_extra"]);
    }
}
