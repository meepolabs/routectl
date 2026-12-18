//! End-to-end handling of malformed tool call / tool result pairing.
//!
//! Chat completions, messages (streaming and not), messages count_tokens and
//! responses forward a malformed transcript to the first target unchanged:
//! exactly ONE upstream call, carrying the offending item, and the
//! upstream's answer reaches the client. Each alias is a two-target chain
//! whose entries each have their own counting wiremock upstream, both able
//! to serve, so a refused dispatch or a fallback hop shows up in the
//! per-entry received-request counts. A paired control request through the
//! same servers proves the counters see traffic. A well-formed pair whose
//! id is outside the upstream's id charset still reaches the upstream as a
//! matched pair.
//!
//! Every transcript in the committed driver corpus passes pairing
//! validation. The private captured corpus is checked only by an ignored
//! diagnostic run by exact name, which ends UNAVAILABLE, UNUSABLE,
//! DIFFERENCE or with a pass count line.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::http::HeaderMap;
use routectl_cli::ingress::IngressAdapter;
use routectl_cli::ingress::anthropic::AnthropicIngress;
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, ServerConfig};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

use common::replay::{
    CorpusCounts, DiagnosticOutcome, Fixture, FixtureOutcome, ReplayTally, current_meta,
    discover_driver_fixtures, driver_root, load_private_corpus, parse_fixture_canonical,
    plant_fixture_with_bodies, unpinned_ingress_skip_reason,
};

const OPENAI_ALIAS: &str = "openai-chain";
const ANTHROPIC_ALIAS: &str = "anthropic-chain";

/// The four upstreams behind the two aliases, one per chain entry, so a
/// call reaching the fallback instead of the primary shows up per server.
struct Upstreams {
    openai_primary: MockServer,
    openai_fallback: MockServer,
    anthropic_primary: MockServer,
    anthropic_fallback: MockServer,
}

struct Harness {
    base: String,
    upstreams: Upstreams,
}

/// An openai-compat upstream answering both a streaming and a plain chat
/// completion.
async fn openai_upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse(OPENAI_SSE))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(openai_completion()))
        .mount(&server)
        .await;
    server
}

/// An anthropic upstream answering count_tokens, a streaming and a plain
/// message.
async fn anthropic_upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages/count_tokens"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 7})))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse(ANTHROPIC_SSE))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(anthropic_message()))
        .mount(&server)
        .await;
    server
}

/// Every request body `server` received, parsed.
async fn bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("request recording on")
        .iter()
        .map(|r| serde_json::from_slice(&r.body).expect("upstream body is JSON"))
        .collect()
}

impl Harness {
    async fn start() -> Self {
        let upstreams = Upstreams {
            openai_primary: openai_upstream().await,
            openai_fallback: openai_upstream().await,
            anthropic_primary: anthropic_upstream().await,
            anthropic_fallback: anthropic_upstream().await,
        };
        let config = chain_config(&upstreams);
        let base = spawn(config).await;
        Self { base, upstreams }
    }

    async fn post(&self, route: &str, body: &Value) -> (u16, Value) {
        let resp = reqwest::Client::new()
            .post(format!("{}{route}", self.base))
            .json(body)
            .send()
            .await
            .expect("request reaches routectl");
        let status = resp.status().as_u16();
        let text = resp.text().await.expect("response body");
        let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, parsed)
    }

    /// The `(primary, fallback)` upstreams behind `alias`.
    fn chain_of(&self, alias: &str) -> (&MockServer, &MockServer) {
        match alias {
            OPENAI_ALIAS => (
                &self.upstreams.openai_primary,
                &self.upstreams.openai_fallback,
            ),
            ANTHROPIC_ALIAS => (
                &self.upstreams.anthropic_primary,
                &self.upstreams.anthropic_fallback,
            ),
            other => panic!("no chain behind alias {other}"),
        }
    }

    /// `(primary, fallback)` request counts behind `alias`.
    async fn chain_calls(&self, alias: &str) -> (usize, usize) {
        let (primary, fallback) = self.chain_of(alias);
        (bodies(primary).await.len(), bodies(fallback).await.len())
    }

    /// Post `body` and require it to be forwarded: a 200 to the client and
    /// exactly one request, to its alias's primary upstream and none to the
    /// fallback, whose `messages` carry `needle`.
    async fn assert_forwarded_once(&self, route: &str, body: &Value, needle: &str) {
        let alias = body["model"].as_str().expect("body names its alias");

        let (status, response) = self.post(route, body).await;

        assert_eq!(status, 200, "{route}: {response}");
        let (primary, fallback) = self.chain_of(alias);
        let primary_bodies = bodies(primary).await;
        assert_eq!(
            (primary_bodies.len(), bodies(fallback).await.len()),
            (1, 0),
            "{route}: (primary, fallback) calls: the primary serves, no fallback hop"
        );
        assert!(
            primary_bodies[0]["messages"].to_string().contains(needle),
            "{route}: the upstream received the transcript unchanged: {}",
            primary_bodies[0]
        );
    }
}

fn sse(body: &'static str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .append_header("content-type", "text/event-stream")
        .set_body_string(body)
}

const OPENAI_SSE: &str = concat!(
    "data: {\"id\":\"s1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
);

const ANTHROPIC_SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-haiku-4-5\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

fn anthropic_message() -> Value {
    json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": "claude-haiku-4-5",
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 5, "output_tokens": 1}
    })
}

async fn spawn(config: Arc<Config>) -> String {
    let config = common::isolate_usage_db(config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        routectl_cli::server::serve_on_listener(config, listener, None)
            .await
            .expect("server failed");
    });
    common::readiness::await_health(&base).await;
    base
}

fn chain_config(upstreams: &Upstreams) -> Arc<Config> {
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    for (name, upstream) in [
        ("oa-primary", &upstreams.openai_primary),
        ("oa-fallback", &upstreams.openai_fallback),
    ] {
        providers.insert(
            name.to_string(),
            ProviderEntry::openai_compat(upstream.uri(), common::file_ref("test-key")),
        );
        models.insert(format!("{name}-model"), ModelEntry::new(name, "gpt-4o"));
    }
    for (name, upstream) in [
        ("an-primary", &upstreams.anthropic_primary),
        ("an-fallback", &upstreams.anthropic_fallback),
    ] {
        providers.insert(
            name.to_string(),
            ProviderEntry::anthropic_api(common::file_ref("test-key"))
                .with_base_url(upstream.uri()),
        );
        models.insert(
            format!("{name}-model"),
            ModelEntry::new(name, "claude-haiku-4-5"),
        );
    }
    let mut aliases = BTreeMap::new();
    aliases.insert(
        OPENAI_ALIAS.to_string(),
        AliasValue::Chain(vec!["oa-primary-model".into(), "oa-fallback-model".into()]),
    );
    aliases.insert(
        ANTHROPIC_ALIAS.to_string(),
        AliasValue::Chain(vec!["an-primary-model".into(), "an-fallback-model".into()]),
    );
    Arc::new(Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    })
}

fn openai_completion() -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "created": 0,
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "ok"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}
    })
}

/// OpenAI chat body whose `role: tool` result names a call that was never made.
fn openai_orphan_result(stream: bool) -> Value {
    json!({
        "model": OPENAI_ALIAS,
        "stream": stream,
        "messages": [
            {"role": "user", "content": "q"},
            {"role": "tool", "tool_call_id": "call_missing", "content": "r"}
        ]
    })
}

/// Anthropic body whose assistant `tool_use` is never answered.
fn anthropic_trailing_call(stream: bool) -> Value {
    json!({
        "model": ANTHROPIC_ALIAS,
        "max_tokens": 64,
        "stream": stream,
        "messages": [
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}}
            ]}
        ]
    })
}

#[tokio::test]
async fn chat_completions_forward_an_orphan_result_once() {
    for stream in [false, true] {
        let h = Harness::start().await;

        h.assert_forwarded_once(
            "/v1/chat/completions",
            &openai_orphan_result(stream),
            "call_missing",
        )
        .await;
    }
}

#[tokio::test]
async fn messages_forward_a_trailing_call_once() {
    for stream in [false, true] {
        let h = Harness::start().await;

        h.assert_forwarded_once("/v1/messages", &anthropic_trailing_call(stream), "toolu_1")
            .await;
    }
}

#[tokio::test]
async fn count_tokens_forwards_a_trailing_call_once() {
    let h = Harness::start().await;

    h.assert_forwarded_once(
        "/v1/messages/count_tokens",
        &anthropic_trailing_call(false),
        "toolu_1",
    )
    .await;
}

#[tokio::test]
async fn count_tokens_forwards_an_id_less_tool_result_part_once() {
    let rows = [
        (
            "empty id",
            json!({"type": "tool_result", "tool_use_id": "", "content": "r"}),
        ),
        ("absent id", json!({"type": "tool_result", "content": "r"})),
    ];
    for (name, block) in rows {
        // Arrange
        let h = Harness::start().await;
        let body = json!({
            "model": ANTHROPIC_ALIAS,
            "messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}}
                ]},
                {"role": "user", "content": [block]}
            ]
        });

        // Act
        let (status, response) = h.post("/v1/messages/count_tokens", &body).await;

        // Assert
        assert_eq!(status, 200, "{name}: {response}");
        let (primary, fallback) = h.chain_of(ANTHROPIC_ALIAS);
        let sent = bodies(primary).await;
        assert_eq!(
            (sent.len(), bodies(fallback).await.len()),
            (1, 0),
            "{name}: (primary, fallback) calls: the primary serves, no local refusal"
        );
        assert_eq!(
            sent[0]["messages"][2]["content"],
            json!([block]),
            "{name}: the upstream received the client's tool_result block unchanged"
        );
    }
}

#[tokio::test]
async fn responses_forward_an_orphan_function_call_output_once() {
    let h = Harness::start().await;
    let body = json!({
        "model": OPENAI_ALIAS,
        "input": [
            {"type": "message", "role": "user", "content": "q"},
            {"type": "function_call_output", "call_id": "call_missing", "output": "r"}
        ]
    });

    h.assert_forwarded_once("/v1/responses", &body, "call_missing")
        .await;
}

#[tokio::test]
async fn paired_transcripts_reach_the_upstream() {
    // Arrange: the positive control for the one-call counts above.
    let h = Harness::start().await;
    let chat = json!({
        "model": OPENAI_ALIAS,
        "messages": [
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "lookup", "arguments": "{}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "r"}
        ]
    });
    let count = json!({
        "model": ANTHROPIC_ALIAS,
        "messages": [
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": "r"}
            ]}
        ]
    });

    // Act
    let (chat_status, chat_body) = h.post("/v1/chat/completions", &chat).await;
    let (count_status, count_body) = h.post("/v1/messages/count_tokens", &count).await;

    // Assert
    assert_eq!(chat_status, 200, "{chat_body}");
    assert_eq!(count_status, 200, "{count_body}");
    assert_eq!(
        h.chain_calls(OPENAI_ALIAS).await,
        (1, 0),
        "chat (primary, fallback)"
    );
    assert_eq!(
        h.chain_calls(ANTHROPIC_ALIAS).await,
        (1, 0),
        "count_tokens (primary, fallback)"
    );
}

#[tokio::test]
async fn messages_keep_a_rewritten_tool_id_paired_across_content_blocks() {
    // Arrange: an OpenAI-origin id the anthropic wire charset cannot carry.
    let h = Harness::start().await;
    let body = json!({
        "model": ANTHROPIC_ALIAS,
        "max_tokens": 64,
        "messages": [
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "call.a:1", "name": "lookup", "input": {}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call.a:1", "content": "r"}
            ]}
        ]
    });

    // Act
    let (status, response) = h.post("/v1/messages", &body).await;

    // Assert
    assert_eq!(status, 200, "{response}");
    let (primary, fallback) = h.chain_of(ANTHROPIC_ALIAS);
    let sent = bodies(primary).await;
    assert_eq!((sent.len(), bodies(fallback).await.len()), (1, 0));
    let messages = &sent[0]["messages"];
    assert_eq!(messages[1]["content"][0]["id"], "esc_call_2ea_3a1");
    assert_eq!(
        messages[2]["content"][0]["tool_use_id"], "esc_call_2ea_3a1",
        "the tool_result names the same wire id as its tool_use: {messages}"
    );
}

/// Whether a canonical transcript carries at least one tool call on any
/// carrier -- the density check that keeps the corpus test below from
/// passing on a corpus of plain-text turns.
fn carries_tool_call(req: &routectl_core::ChatRequest) -> bool {
    req.messages.iter().any(|m| {
        m.tool_calls.as_ref().is_some_and(|c| !c.is_empty())
            || matches!(&m.content, routectl_core::MessageContent::Parts(parts)
                if parts.iter().any(|p| p.type_tag() == "tool_use"))
    })
}

#[test]
fn every_committed_fixture_transcript_passes_pairing_validation() {
    // Arrange: the committed driver corpus only.
    let driver = discover_driver_fixtures(&driver_root()).expect("driver corpus readable");

    // Act
    let mut validated = 0_usize;
    let mut with_tools = 0_usize;
    for fixture in &driver.fixtures {
        let Some(req) =
            parse_fixture_canonical(fixture).unwrap_or_else(|e| panic!("{}: {e}", fixture.name))
        else {
            continue;
        };
        if let Err(e) = routectl_core::validate_tool_pairing(&req.messages) {
            panic!("fixture {} rejected: {e}", fixture.name);
        }
        validated += 1;
        with_tools += usize::from(carries_tool_call(&req));
    }

    // Assert
    eprintln!("[tool-pairing] fixtures accepted={validated} with_tool_calls={with_tools}");
    assert!(validated > 0, "no replay fixture was validated");
    assert!(with_tools > 0, "no validated fixture carried a tool call");
}

/// Pairing verdict for one fixture: skipped when it pins no ingress,
/// a failure line carrying only the bounded parse class or the
/// [`routectl_core::ToolPairingError`] Display, which holds no tool
/// content and no raw id.
fn pairing_outcome(fixture: &Fixture) -> Result<FixtureOutcome, String> {
    let Some(req) = parse_fixture_canonical(fixture)? else {
        return Ok(FixtureOutcome::Skipped(unpinned_ingress_skip_reason()));
    };
    routectl_core::validate_tool_pairing(&req.messages).map_err(|e| format!("rejected: {e}"))?;
    Ok(FixtureOutcome::Asserted)
}

/// Validate tool pairing over every fixture of the private corpus at
/// `root` and classify the run.
fn private_pairing_at(root: &Path) -> DiagnosticOutcome {
    let corpus = match load_private_corpus(root) {
        Ok(corpus) => corpus,
        Err(unavailable) => return unavailable.into(),
    };
    let mut tally = ReplayTally::for_corpus(&corpus);
    for fixture in &corpus.fixtures {
        tally.record("tool-pairing", &fixture.name, pairing_outcome(fixture));
    }
    tally.outcome()
}

#[test]
#[ignore = "reads the private captured corpus; see docs/DEVELOPMENT.md \"Explicit runs\""]
fn every_private_fixture_transcript_passes_pairing_validation() {
    private_pairing_at(&common::replay::local_root())
        .conclude("every_private_fixture_transcript_passes_pairing_validation");
}

const SENTINEL: &str = "sentinel-body-value-5c1e";

fn plant_transcript(root: &Path, name: &str, meta: &Value, messages: &Value) {
    let ingress = json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "messages": messages});
    plant_fixture_with_bodies(&root.join(name), meta, &ingress, &ingress);
}

fn paired_messages() -> Value {
    json!([
        {"role": "user", "content": "q"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}}
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "r"}
        ]}
    ])
}

fn counts_of(outcome: &DiagnosticOutcome) -> CorpusCounts {
    match outcome {
        DiagnosticOutcome::Unusable(c) | DiagnosticOutcome::Pass(c) => *c,
        DiagnosticOutcome::Difference { counts, .. } => *counts,
        DiagnosticOutcome::Unavailable(_) => CorpusCounts::default(),
    }
}

#[test]
fn private_pairing_over_an_absent_root_is_unavailable() {
    let tmp = tempdir().unwrap();

    let outcome = private_pairing_at(&tmp.path().join("captured"));

    assert_eq!(outcome.prefix(), "UNAVAILABLE", "{}", outcome.report("t"));
}

#[test]
fn private_pairing_over_an_empty_root_is_unusable() {
    let tmp = tempdir().unwrap();

    let outcome = private_pairing_at(tmp.path());

    assert_eq!(
        outcome,
        DiagnosticOutcome::Unusable(CorpusCounts::default())
    );
}

#[test]
fn private_pairing_skips_a_fixture_with_no_pinned_ingress() {
    let tmp = tempdir().unwrap();
    let mut meta = current_meta();
    meta["ingress_kind"] = json!("");
    plant_transcript(tmp.path(), "a", &meta, &paired_messages());

    let outcome = private_pairing_at(tmp.path());

    assert_eq!(outcome.prefix(), "UNUSABLE", "{}", outcome.report("t"));
    assert_eq!(counts_of(&outcome).skipped, 1);
}

#[test]
fn private_pairing_passes_a_paired_transcript() {
    let tmp = tempdir().unwrap();
    plant_transcript(tmp.path(), "a", &current_meta(), &paired_messages());

    let outcome = private_pairing_at(tmp.path());

    assert_eq!(outcome.prefix(), "PASS", "{}", outcome.report("t"));
    assert_eq!(counts_of(&outcome).asserted, 1);
}

#[test]
fn private_pairing_reports_an_orphan_tool_result_as_a_difference() {
    // Arrange: one paired fixture beside one whose result names no call.
    let tmp = tempdir().unwrap();
    plant_transcript(tmp.path(), "a", &current_meta(), &paired_messages());
    let orphan = json!([
        {"role": "user", "content": "q"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}}
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": SENTINEL, "content": "r"}
        ]}
    ]);
    plant_transcript(tmp.path(), "b", &current_meta(), &orphan);

    // Act
    let outcome = private_pairing_at(tmp.path());

    // Assert
    let report = outcome.report("t");
    assert_eq!(outcome.prefix(), "DIFFERENCE", "{report}");
    assert_eq!(counts_of(&outcome).asserted, 1, "{report}");
    assert!(report.contains("fixture `b`"), "{report}");
    assert!(!report.contains("fixture `a`"), "{report}");
    assert!(report.contains("(orphan_result)"), "{report}");
    assert!(!report.contains(SENTINEL), "{report}");
}

#[test]
fn a_failing_body_value_never_reaches_the_pairing_difference_message() {
    // Arrange
    let tmp = tempdir().unwrap();
    let ingress = json!({"model": "claude-sonnet-4-5", "max_tokens": SENTINEL, "messages": []});
    let leaked = AnthropicIngress
        .parse_request(&HeaderMap::new(), &serde_json::to_vec(&ingress).unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        leaked.contains(SENTINEL),
        "control: the parse error text quotes the value: {leaked}"
    );
    plant_fixture_with_bodies(&tmp.path().join("a"), &current_meta(), &ingress, &ingress);

    // Act
    let outcome = private_pairing_at(tmp.path());

    // Assert
    let report = outcome.report("t");
    assert_eq!(outcome.prefix(), "DIFFERENCE", "{report}");
    assert!(report.contains("fixture `a`"), "{report}");
    assert!(!report.contains(SENTINEL), "{report}");
}
