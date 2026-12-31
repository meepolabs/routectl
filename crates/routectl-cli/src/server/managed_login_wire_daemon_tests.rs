//! What the live wire check says about a Messages request served on a managed
//! Anthropic login, end to end: a real daemon, real HTTP into its ingress, the
//! real egress with its cloak against a mock upstream, and the findings read
//! back from the health panel.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::stream::BoxStream;
use routectl_core::wire_check::Leg;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Provider, Result, StaticToken};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, ResolvedModel, Router};
use routectl_usage::test_support::start_writer;
use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::capability_rebuild::{WarmOutcome, warm_capability_registry_from_ledger};
use super::ledger_reader::epoch_ms_now;
use super::test_support::drain_usage_writer_strict;
use super::wire_loss_daemon_tests::{ALIAS, Daemon};

const PROVIDER: &str = "p";
const NICKNAME: &str = "m";
const UPSTREAM: &str = "upstream";
const SESSION_HEADER: &str = "x-claude-code-session-id";

/// Damage done to a sent body before the check reads it.
type Damage = fn(&mut Value);

/// The managed login's real egress. The body recorded for the check is
/// `damage`d after it was sent; the bytes sent and the edits declared are the
/// egress's own.
struct Egress {
    inner: AnthropicApiProvider,
    damage: Damage,
}

#[async_trait::async_trait]
impl Provider for Egress {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn normalize_request(&self, req: &ChatRequest) -> Result<Value> {
        self.inner.normalize_request(req)
    }
    fn normalize_response(&self, raw: Value) -> Result<ChatResponse> {
        self.inner.normalize_response(raw)
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let tap = req.routectl_internal.wire_tap.clone().expect("a tap");
        let served = self.inner.complete(req).await?;
        let recorded = tap.take_request();
        let mut body: Value =
            serde_json::from_slice(recorded.request().expect("a body")).expect("JSON");
        (self.damage)(&mut body);
        tap.deposit(serde_json::to_vec(&body).expect("serialize").into());
        for edit in recorded.edits(Leg::Request) {
            tap.declare(edit.clone());
        }
        Ok(served)
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.inner.stream(req).await
    }
}

fn managed_login(upstream: &MockServer) -> AnthropicApiProvider {
    let addr = *upstream.address();
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: PROVIDER.into(),
        auth: Arc::new(StaticToken::new("synthetic-login")),
        base_url: format!("http://api.anthropic.com:{}", addr.port()),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AuthKind::OauthBearer,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: Some("synthetic-session".into()),
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: true,
        mantle: None,
    })
    .with_host_resolved_to_for_tests(addr)
}

/// Serve `client` on a managed login. Returns the body the upstream received
/// and the check's findings as `<class> <path>`, sorted.
async fn served(client: &Value, is_claude_code: bool, damage: Damage) -> (Value, Vec<String>) {
    served_after(client, is_claude_code, damage, &[]).await
}

/// [`served`] by a daemon that starts knowing the upstream refuses the server
/// tools `refused` names, and so leaves them out of the request.
async fn served_after(
    client: &Value,
    is_claude_code: bool,
    damage: Damage,
    refused: &[&str],
) -> (Value, Vec<String>) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}
        })))
        .mount(&upstream)
        .await;
    let entry = ProviderEntry::anthropic_api(crate::test_secret::file_ref("k"));
    let mut config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), entry)]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        ..Default::default()
    };
    config.retry.max_attempts = 1;
    let egress = Egress {
        inner: managed_login(&upstream),
        damage,
    };
    let mut router = Router::new(Arc::new(config.clone()));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(egress),
            UPSTREAM,
        )),
    )]));
    if !refused.is_empty() {
        learn_refusals(&router, refused).await;
    }
    let daemon = Daemon::spawn(config, router).await;
    let mut request = reqwest::Client::new()
        .post(format!("{}/v1/messages", daemon.base_url))
        .header("anthropic-version", "2023-06-01")
        .json(client);
    if is_claude_code {
        request = request.header(SESSION_HEADER, "synthetic-client-session");
    }
    let reply = request.send().await.expect("the daemon answers");
    let status = reply.status();
    let text = reply.text().await.unwrap_or_default();
    assert!(status.is_success(), "{client}: {status} {text}");
    let rows = daemon.wire_check_rows().await;
    daemon.shutdown().await;
    let received = upstream.received_requests().await.expect("recording");
    let sent = serde_json::from_slice(&received[0].body).expect("a JSON body");
    let outcomes: Vec<&str> = rows["checks"]
        .as_array()
        .expect("check rows")
        .iter()
        .filter_map(|row| row["outcome"].as_str())
        .collect();
    assert!(
        !outcomes.is_empty() && outcomes.iter().all(|o| ["clean", "loss"].contains(o)),
        "the attempt was compared whole: {rows}"
    );
    let mut findings: Vec<String> = rows["loss_findings"]
        .as_array()
        .expect("loss finding rows")
        .iter()
        .filter(|row| row["leg"] == "request")
        .map(|row| {
            format!(
                "{} {}",
                row["path_class"].as_str().unwrap_or_default(),
                row["path"].as_str().unwrap_or_default()
            )
        })
        .collect();
    findings.sort_unstable();
    (sent, findings)
}

/// Have `router` start knowing `refused`, read from a ledger as a start reads
/// it.
async fn learn_refusals(router: &Router, refused: &[&str]) {
    let dir = tempfile::tempdir().expect("ledger scratch");
    let db = dir.path().join("usage.db");
    let (usage, writer) = start_writer(db.clone(), CHANNEL_CAPACITY, 0);
    let catalog = i64::from(router.catalog_version());
    let overlay = i64::try_from(router.overlay_revision()).expect("a small revision");
    let ts = epoch_ms_now();
    let learned = refused.iter().map(|capability| CapabilityEvent {
        ts,
        lane_key: format!("{PROVIDER}#{UPSTREAM}"),
        capability: (*capability).to_string(),
        verdict: "broken".to_string(),
        phase: "f1".to_string(),
        source: "live".to_string(),
        tier: "self-identifying".to_string(),
        evidence_class: None,
        upstream_token: None,
        catalog_version: catalog,
        overlay_revision: overlay,
        provider_kind: Some("anthropic-api".to_string()),
        vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
    });
    let events: Vec<CapabilityEvent> =
        std::iter::once(CapabilityEvent::tombstone(ts, catalog, overlay))
            .chain(learned)
            .collect();
    let rows = events.len();
    let (committed, warmed) = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                (
                    usage.commit_capability_events_blocking(events, 1),
                    warm_capability_registry_from_ledger(&db, router, &usage).outcome,
                )
            })
            .join()
            .expect("ledger thread")
    });
    assert_eq!(committed, BatchCommit::Committed { rows }, "premise");
    assert_eq!(warmed, WarmOutcome::Replayed, "premise");
    drop(usage);
    drain_usage_writer_strict(writer).await;
}

fn client_body(extra: Value) -> Value {
    let mut body = json!({
        "model": ALIAS, "max_tokens": 16,
        "messages": [{"role": "user", "content": "hi"}]
    });
    if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
        body.extend(extra);
    }
    body
}

fn tool(name: &str, field: &str) -> Value {
    json!({
        "name": name,
        "description": format!("about {field}"),
        "input_schema": {
            "type": "object",
            "properties": {field: {"type": "string", "description": format!("the {field}")}},
            "required": [field]
        }
    })
}

/// Sent in the order `mcp__alpha`, `mcp__kilo`, `mcp__mike`, `mcp__zulu`: the
/// first, third and fourth move, two of them renamed.
fn shuffled_tools() -> Value {
    json!([
        tool("zulu", "zone"),
        tool("kilo", "key"),
        tool("mcp__alpha", "area"),
        tool("mike", "mark"),
    ])
}

fn names(body: &Value) -> Vec<&str> {
    let tools = body["tools"].as_array().expect("tools");
    tools.iter().filter_map(|t| t["name"].as_str()).collect()
}

fn with_tools(tools: &Value) -> Value {
    client_body(json!({"system": "rules", "tools": tools}))
}

/// Thirty tools whose sent order is far from the client's, every third one
/// named with the prefix already.
fn many_tools() -> Value {
    (0..30)
        .map(|n| {
            let name = format!("t{:02}", (n * 7) % 30);
            let prefix = if n % 3 == 0 { "mcp__" } else { "" };
            tool(&format!("{prefix}{name}"), &format!("field_{n}"))
        })
        .collect()
}

#[tokio::test]
async fn a_renamed_and_sorted_tool_list_is_no_finding() {
    let rows = [
        ("some moved, some renamed", shuffled_tools()),
        ("many", many_tools()),
        (
            "none renamed",
            json!([
                tool("mcp__b", "bay"),
                tool("mcp__c", "cap"),
                tool("mcp__a", "area")
            ]),
        ),
        (
            "equal but for the name",
            json!([tool("b", "same"), tool("c", "same"), tool("a", "same")]),
        ),
    ];
    for (name, tools) in rows {
        let client = with_tools(&tools);

        let (sent, findings) = served(&client, false, |_| {}).await;

        assert!(names(&sent).is_sorted(), "{name}: {sent}");
        assert!(!names(&client).is_sorted(), "{name}: premise");
        assert_eq!(names(&sent).len(), names(&client).len(), "{name}");
        assert_eq!(findings, Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn a_tool_list_that_keeps_its_order_is_no_finding() {
    let opaque = json!({"type": "web_search_20250305", "name": "web_search"});
    let rows = [
        ("one tool", json!([tool("b", "bay")])),
        (
            "a name used twice",
            json!([tool("b", "bay"), tool("a", "area"), tool("b", "bed")]),
        ),
        (
            "an opaque tool",
            json!([tool("b", "bay"), opaque, tool("a", "area")]),
        ),
    ];
    for (name, tools) in rows {
        let (sent, findings) = served(&with_tools(&tools), false, |_| {}).await;

        let kept: Vec<&Value> = sent["tools"].as_array().expect("tools").iter().collect();
        for (at, tool) in tools.as_array().expect("tools").iter().enumerate() {
            assert_eq!(kept[at]["input_schema"], tool["input_schema"], "{name}");
        }
        assert_eq!(findings, Vec::<String>::new(), "{name}");
    }
}

fn sent_tools(body: &mut Value) -> &mut Vec<Value> {
    body["tools"].as_array_mut().expect("tools")
}

/// The sent list is `mcp__alpha`, `mcp__kilo`, `mcp__mike`, `mcp__zulu`, which
/// the client sent at 2, 1, 3 and 0.
#[tokio::test]
async fn a_change_inside_a_moved_tool_is_reported_once_at_that_tool() {
    let rows: [(&str, Damage, &[&str]); 8] = [
        (
            "description",
            |body| sent_tools(body)[3]["description"] = json!("other"),
            &["changed /tools/0/description"],
        ),
        (
            "schema property",
            |body| {
                sent_tools(body)[0]["input_schema"]["properties"]["area"]["type"] =
                    json!("integer");
            },
            &["changed /tools/2/input_schema/properties/*/type"],
        ),
        (
            "required entry",
            |body| sent_tools(body)[3]["input_schema"]["required"][0] = json!("other"),
            &["changed /tools/0/input_schema/required/0"],
        ),
        (
            "member added",
            |body| sent_tools(body)[2]["strict"] = json!(true),
            &["added /tools/3/strict"],
        ),
        (
            "member removed",
            |body| {
                let tool = sent_tools(body)[3].as_object_mut().expect("a tool");
                tool.remove("description").expect("a description");
            },
            &["missing /tools/0/description"],
        ),
        (
            "moved tool dropped",
            |body| {
                sent_tools(body).remove(3);
            },
            &["missing /tools/0"],
        ),
        (
            "first sent tool dropped",
            |body| {
                sent_tools(body).remove(0);
            },
            &["missing /tools/2"],
        ),
        (
            "tool added",
            |body| sent_tools(body).insert(1, tool("mcp__bravo", "bay")),
            &["added /tools/1"],
        ),
    ];
    for (name, damage, expected) in rows {
        let (_, findings) = served(&with_tools(&shuffled_tools()), false, damage).await;

        assert_eq!(findings, expected, "{name}");
    }
}

#[tokio::test]
async fn an_order_nobody_declared_is_reported() {
    let sorted = json!([
        tool("mcp__a", "area"),
        tool("mcp__b", "bay"),
        tool("mcp__c", "cap"),
    ]);
    for is_claude_code in [false, true] {
        let (_, findings) = served(&with_tools(&sorted), is_claude_code, |body| {
            sent_tools(body).rotate_left(1);
        })
        .await;

        // A client that is not Claude Code has the same list, already in order.
        assert_eq!(findings, ["moved /tools/0"], "{is_claude_code}");
    }

    let (_, findings) = served(&with_tools(&shuffled_tools()), false, |body| {
        sent_tools(body).swap(0, 3);
    })
    .await;
    assert!(
        findings.contains(&"missing /tools/0".to_string()),
        "beside a declared sort: {findings:?}"
    );
}

#[tokio::test]
async fn a_change_of_system_nobody_declared_is_reported() {
    for is_claude_code in [false, true] {
        let (_, findings) = served(&client_body(json!({})), is_claude_code, |body| {
            let system = body["system"].as_array_mut().expect("system");
            system.push(json!({"type": "text", "text": "x"}));
        })
        .await;

        assert_eq!(findings, ["added /system/1"], "{is_claude_code}");
    }
    let (_, findings) = served(&client_body(json!({})), false, |body| {
        body["system"] = json!("x");
    })
    .await;
    assert_eq!(findings, ["added /system"], "a string in its place");
}

#[tokio::test]
async fn the_identity_line_is_no_finding_whatever_system_the_client_sent() {
    let turn_first = json!([
        {"role": "system", "content": "note"},
        {"role": "user", "content": "hi"}
    ]);
    let turn_later = json!([
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "ok"},
        {"role": "user", "content": "go"},
        {"role": "system", "content": "note"}
    ]);
    let rows = [
        ("no system", json!({})),
        ("null", json!({"system": null})),
        ("empty string", json!({"system": ""})),
        ("blank string", json!({"system": " \n"})),
        ("string", json!({"system": "rules"})),
        ("empty array", json!({"system": []})),
        (
            "blocks",
            json!({"system": [{"type": "text", "text": "rules"}]}),
        ),
        ("leading system turn", json!({"messages": turn_first})),
        ("later system turn", json!({"messages": turn_later})),
        (
            "string and a leading system turn",
            json!({"system": "rules", "messages": turn_first}),
        ),
    ];
    let mut reported = Vec::new();
    for (name, extra) in rows {
        for is_claude_code in [false, true] {
            let (sent, findings) =
                served(&client_body(extra.clone()), is_claude_code, |_| {}).await;

            assert!(
                sent["system"][0]["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("You are Claude Code")),
                "{name}: {sent}"
            );
            if !findings.is_empty() {
                reported.push(format!(
                    "{name}, claude code {is_claude_code}: {findings:?}"
                ));
            }
        }
    }
    assert_eq!(reported, Vec::<String>::new());
}

/// A client whose tools are `tools`. Its own cache marker keeps routectl from
/// placing one on a tool.
fn with_marked_turn(tools: &Value) -> Value {
    client_body(json!({
        "tools": tools,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hi", "cache_control": {"type": "ephemeral"}}
        ]}]
    }))
}

/// Tools the egress withholds and tools a learned refusal removes, in every
/// place beside tools that are renamed and sorted.
fn lists_with_tools_left_out() -> Vec<(&'static str, Vec<Value>, Vec<&'static str>)> {
    let withheld =
        || json!({"type": "mcp", "server_label": "x", "server_url": "https://mcp.example.test"});
    let search = || json!({"type": "web_search_20250305", "name": "web_search"});
    let advisor = || json!({"type": "advisor", "name": "advisor"});
    let c = || tool("c", "cap");
    let b = || tool("b", "bay");
    let a = || tool("mcp__a", "area");
    let both = vec!["advisor", "web_search"];
    vec![
        ("withheld first", vec![withheld(), c(), b(), a()], vec![]),
        (
            "withheld in the middle",
            vec![c(), withheld(), b(), a()],
            vec![],
        ),
        ("withheld last", vec![c(), b(), a(), withheld()], vec![]),
        (
            "search removed first",
            vec![search(), c(), b(), a()],
            vec!["web_search"],
        ),
        (
            "learned removal first",
            vec![advisor(), c(), b(), a()],
            vec!["advisor"],
        ),
        (
            "learned removal in the middle",
            vec![c(), advisor(), b(), a()],
            vec!["advisor"],
        ),
        (
            "every step, the learned removal first",
            vec![advisor(), c(), search(), b(), withheld(), a()],
            both.clone(),
        ),
        (
            "every step, the withheld tool first",
            vec![withheld(), search(), c(), advisor(), b(), a()],
            both,
        ),
    ]
}

#[tokio::test]
async fn tools_left_out_beside_a_sorted_list_are_no_finding() {
    for (name, tools, refused) in lists_with_tools_left_out() {
        let client = with_marked_turn(&json!(tools));

        let (sent, findings) = served_after(&client, false, |_| {}, &refused).await;

        assert_eq!(names(&sent), ["mcp__a", "mcp__b", "mcp__c"], "{name}");
        assert_eq!(findings, Vec::<String>::new(), "{name}");
    }
}

/// `mcp__c` is sent last, and the client's `c` stands behind or before the
/// tools that were left out.
#[tokio::test]
async fn a_change_beside_tools_left_out_is_reported_at_the_clients_index() {
    let rows: [(Damage, &str); 3] = [
        (
            |body| sent_tools(body)[2]["description"] = json!("other"),
            "changed /tools/{}/description",
        ),
        (
            |body| sent_tools(body)[2]["input_schema"]["required"][0] = json!("other"),
            "changed /tools/{}/input_schema/required/0",
        ),
        (
            |body| {
                sent_tools(body).remove(2);
            },
            "missing /tools/{}",
        ),
    ];
    for (name, tools, refused) in lists_with_tools_left_out() {
        let at = tools
            .iter()
            .position(|tool| tool["name"] == "c")
            .expect("the tool");
        let client = with_marked_turn(&json!(tools));
        for (damage, expected) in rows {
            let (_, findings) = served_after(&client, false, damage, &refused).await;

            assert_eq!(
                findings,
                [expected.replace("{}", &at.to_string())],
                "{name}"
            );
        }
    }
}

/// A Claude Code client's tools are renamed and not sorted.
#[tokio::test]
async fn a_rename_beside_tools_left_out_is_declared_at_the_clients_index() {
    for (name, tools, refused) in lists_with_tools_left_out() {
        let client = with_marked_turn(&json!(tools));

        let (_, findings) = served_after(&client, true, |_| {}, &refused).await;
        assert_eq!(findings, Vec::<String>::new(), "{name}");
    }

    let tools = json!([
        {"type": "mcp", "server_label": "x", "server_url": "https://mcp.example.test"},
        tool("b", "bay"),
        tool("mcp__a", "area"),
        tool("c", "cap"),
    ]);
    let (_, findings) = served(&with_marked_turn(&tools), true, |body| {
        sent_tools(body)[1]["name"] = json!("mcp__other");
    })
    .await;
    assert_eq!(findings, ["changed /tools/2/name"]);
}
