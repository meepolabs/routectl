//! Cache markers on a request some of whose tools were left out, through the
//! real egress body and the live wire check: routectl's own marker and a marker
//! member it strips are no finding, a real difference beside them is one at the
//! client's index, and a refused marker is undone wherever its tool is sent.

use std::time::{Duration, Instant};

use routectl_core::RequestProvenance;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};

use super::*;
use crate::learned_capability::{EntryVerdict, ExportedEntry};

const EVERY_ATTEMPT: WireCheckParams = WireCheckParams::sampling_for_tests(1000, 1);
const SCOPE_BETA: &str = "prompt-caching-scope-2026-01-05";
#[cfg(feature = "bedrock")]
const INVOKE: &str = "format = \"bedrock-invoke\"\n\
    cloud = { name = \"aws\", region = \"us-east-1\" }\n\
    credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";

// ---------------------------------------------------------------------------
// Tools and requests
// ---------------------------------------------------------------------------

fn advisor() -> Value {
    json!({"type": "advisor", "name": "advisor"})
}

fn dated_advisor() -> Value {
    json!({"type": "advisor_20250101", "name": "second_advisor"})
}

fn search() -> Value {
    json!({"type": "web_search_20250305", "name": "web_search"})
}

/// A tool the Anthropic egress itself withholds.
fn withheld() -> Value {
    json!({"type": "mcp", "server_label": "x", "server_url": "https://mcp.example.test"})
}

fn custom(name: &str) -> Value {
    json!({"name": name, "description": name, "input_schema": {"type": "object"}})
}

fn with_marker(mut tool: Value, marker: Value) -> Value {
    tool["cache_control"] = marker;
    tool
}

/// The marked custom tool whose `scope` is stripped.
fn scoped() -> Value {
    with_marker(
        custom("scoped"),
        json!({"type": "ephemeral", "scope": "global"}),
    )
}

/// A built-in tool, whose marker is sent as the client wrote it.
fn bash() -> Value {
    with_marker(
        json!({"type": "bash_20250124", "name": "bash"}),
        json!({"type": "ephemeral", "scope": "global"}),
    )
}

fn request_of(tools: &[Value]) -> ChatRequest {
    let client = json!({
        "model": ALIAS,
        "max_tokens": 16,
        "tools": tools,
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}],
    });
    let mut req: ChatRequest = serde_json::from_value(client.clone()).expect("a request");
    req.routectl_internal.provenance = RequestProvenance::AnthropicIngress;
    req.routectl_internal.ingress_wire = Some(IngressWire {
        dialect: IngressDialect::Anthropic,
        client_version: None,
        bytes: serde_json::to_vec(&client).expect("serialize").into(),
    });
    req
}

fn place_of(tools: &[Value], name: &str) -> usize {
    tools
        .iter()
        .position(|tool| tool["name"] == name)
        .expect("the tool")
}

fn tool_mut<'v>(body: &'v mut Value, name: &str) -> &'v mut Value {
    body["tools"]
        .as_array_mut()
        .expect("tools")
        .iter_mut()
        .find(|tool| tool["name"] == name)
        .expect("the tool")
}

fn names(body: &Value) -> Vec<&str> {
    let tools = body["tools"].as_array().expect("tools");
    tools.iter().filter_map(|t| t["name"].as_str()).collect()
}

/// The names of the tools a body marks.
fn marked(body: &Value) -> Vec<&str> {
    let tools = body["tools"].as_array().expect("tools");
    tools
        .iter()
        .filter(|tool| tool.get("cache_control").is_some())
        .filter_map(|tool| tool["name"].as_str())
        .collect()
}

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// Have the first target known to refuse `keys`.
fn know_refused(router: &Router, keys: &[&str]) {
    let now = Instant::now();
    let provider_kind = router.config.providers["p0"].kind_str();
    let entries = keys.iter().map(|key| ExportedEntry {
        provider_kind: provider_kind.into(),
        state_key: "p0#upstream".into(),
        feature_key: (*key).into(),
        verdict: EntryVerdict::Negative,
        signal: SignalTier::SelfIdentifying,
        observations: 1,
        first_seen: now,
        last_seen: now,
        expires_at: now + Duration::from_hours(48),
        evidence_class: None,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        in_flight: false,
        consecutive_failed_probes: 0,
    });
    router
        .learned_capabilities
        .import_entries(entries.collect());
}

/// `<class> <path>` of every difference the check could not explain, sorted.
fn differences(router: &Router) -> Vec<String> {
    let mut found: Vec<String> = router
        .wire_check_snapshot()
        .findings
        .iter()
        .filter_map(|f| Some(format!("{} {}", f.class?.label(), f.path.as_str())))
        .collect();
    found.sort_unstable();
    found
}

/// The body the lane's real egress sends for `req`.
fn egress<const ON_INVOKE: bool>(req: &ChatRequest, client: Value) -> Value {
    #[cfg(feature = "bedrock")]
    if ON_INVOKE {
        return invoke_body(req);
    }
    let mut body = anthropic_egress(req, client);
    // This lane sends its betas in a header.
    body.as_object_mut()
        .expect("a body")
        .remove("anthropic_beta");
    body
}

#[cfg(feature = "bedrock")]
fn invoke_body(req: &ChatRequest) -> Value {
    use routectl_providers::bedrock::{
        BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth::ResolvedCreds,
    };
    let key = ["left", "out", "test", "key"].join("-");
    let cfg = BedrockConfig {
        id: "bedrock:p0".into(),
        region: "us-east-1".into(),
        model_id: "anthropic.wire-model".into(),
        api_shape: BedrockApiShape::Invoke,
        creds: BedrockCreds::BearerKey { key: key.clone() },
        user_agent: None,
        header_extras: Vec::new(),
    };
    BedrockProvider::new(cfg, ResolvedCreds::Bearer { key })
        .expect("canonical region")
        .normalize_request(req)
        .expect("the egress builds a body")
}

// ---------------------------------------------------------------------------
// A stripped marker member
// ---------------------------------------------------------------------------

/// Tool lists around the scoped tool, and the names of those that are sent.
fn lists_around_the_scoped_tool() -> Vec<(&'static str, Vec<Value>, Vec<&'static str>)> {
    vec![
        (
            "none left out",
            vec![bash(), scoped()],
            vec!["bash", "scoped"],
        ),
        (
            "learned removal before",
            vec![advisor(), bash(), scoped()],
            vec!["bash", "scoped"],
        ),
        (
            "search removed before",
            vec![search(), bash(), scoped()],
            vec!["bash", "scoped"],
        ),
        (
            "removals before and behind",
            vec![
                advisor(),
                bash(),
                search(),
                scoped(),
                dated_advisor(),
                custom("plain"),
            ],
            vec!["bash", "scoped", "plain"],
        ),
        (
            "learned removal last",
            vec![bash(), scoped(), advisor()],
            vec!["bash", "scoped"],
        ),
    ]
}

/// Serve `tools` on a lane that refuses the advisor, the search and the beta
/// `scope` needs. Returns the body sent and the check's differences.
async fn served_without_scope(block: &str, shape: Shape, tools: &[Value]) -> (Value, Vec<String>) {
    let provider = ScriptedProvider::new(Some(shape), |_| Ok(()));
    let router =
        router(block, true, &[Arc::clone(&provider)]).with_wire_check_params(EVERY_ATTEMPT);
    let beta = crate::beta_capability::beta_capability_key(SCOPE_BETA).expect("well formed");
    know_refused(&router, &["advisor", "web_search", &beta]);
    let mut req = request_of(tools);
    req.anthropic_beta = vec![SCOPE_BETA.to_string()];

    let outcome = dispatch(&router, Surface::Complete, req).await;

    assert!(outcome.served, "premise: served");
    let sent = provider.sent.lock().clone();
    assert_eq!(sent.len(), 1, "premise: one attempt");
    (sent[0].clone(), differences(&router))
}

async fn a_stripped_member_is_no_difference<const ON_INVOKE: bool>(block: &str) {
    for (name, tools, sent_names) in lists_around_the_scoped_tool() {
        let (sent, found) = served_without_scope(block, egress::<ON_INVOKE>, &tools).await;

        assert_eq!(names(&sent), sent_names, "{name}: premise");
        let scoped = &sent["tools"][place_of(sent["tools"].as_array().expect("tools"), "scoped")];
        assert_eq!(
            scoped["cache_control"],
            json!({"type": "ephemeral"}),
            "{name}: premise"
        );
        assert_eq!(found, Vec::<String>::new(), "{name}");
    }
}

/// Damage to a sent body, the tool it hits, and the finding below that tool.
fn damages<const ON_INVOKE: bool>() -> [(Shape, &'static str, &'static str, &'static str); 4] {
    [
        (
            |req, client| {
                let mut body = egress::<ON_INVOKE>(req, client);
                tool_mut(&mut body, "scoped")["description"] = json!("other");
                body
            },
            "scoped",
            "changed",
            "/description",
        ),
        (
            |req, client| {
                let mut body = egress::<ON_INVOKE>(req, client);
                let tool = tool_mut(&mut body, "scoped").as_object_mut();
                tool.expect("a tool").remove("cache_control");
                body
            },
            "scoped",
            "missing",
            "/cache_control",
        ),
        (
            |req, client| {
                let mut body = egress::<ON_INVOKE>(req, client);
                let marker = tool_mut(&mut body, "bash")["cache_control"].as_object_mut();
                marker.expect("a marker").remove("scope");
                body
            },
            "bash",
            "missing",
            "/cache_control/scope",
        ),
        (
            |req, client| {
                let mut body = egress::<ON_INVOKE>(req, client);
                tool_mut(&mut body, "bash")["cache_control"]["type"] = json!("other");
                body
            },
            "bash",
            "changed",
            "/cache_control/type",
        ),
    ]
}

async fn a_difference_beside_a_stripped_member_is_reported<const ON_INVOKE: bool>(block: &str) {
    for (name, tools, _) in lists_around_the_scoped_tool() {
        for (shape, hit, class, below) in damages::<ON_INVOKE>() {
            let (_, found) = served_without_scope(block, shape, &tools).await;

            let at = place_of(&tools, hit);
            assert_eq!(found, [format!("{class} /tools/{at}{below}")], "{name}");
        }
    }
}

#[tokio::test]
async fn a_stripped_marker_member_beside_left_out_tools_is_no_finding() {
    a_stripped_member_is_no_difference::<false>(ANTHROPIC).await;
}

#[tokio::test]
async fn a_real_difference_beside_a_stripped_marker_member_is_reported() {
    a_difference_beside_a_stripped_member_is_reported::<false>(ANTHROPIC).await;
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn a_stripped_marker_member_beside_left_out_tools_is_no_finding_on_invoke() {
    a_stripped_member_is_no_difference::<true>(INVOKE).await;
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn a_real_difference_beside_a_stripped_marker_member_is_reported_on_invoke() {
    a_difference_beside_a_stripped_member_is_reported::<true>(INVOKE).await;
}

// ---------------------------------------------------------------------------
// routectl's own marker
// ---------------------------------------------------------------------------

/// Whether the attempt still carries the search.
fn carries_search(req: &ChatRequest) -> bool {
    req.tools
        .iter()
        .flatten()
        .any(|tool| matches!(tool, ToolDef::Other(v) if v["type"] == "web_search_20250305"))
}

fn refuse_search_while_carried(req: &ChatRequest) -> Result<()> {
    if !carries_search(req) {
        return Ok(());
    }
    let message = "'upstream' does not support tool types: web_search_20250305. \
        Did you mean one of bash_20250124, custom?";
    let body = json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": message},
    });
    Err(Error::upstream("scripted", 400, body.to_string()))
}

/// Refuse the search, then a marker on a custom tool, named by its place in the
/// body that was sent.
fn refuse_search_then_marker(req: &ChatRequest) -> Result<()> {
    refuse_search_while_carried(req)?;
    let sent = req
        .tools
        .iter()
        .flatten()
        .filter(|tool| !matches!(tool, ToolDef::Other(v) if v["type"] == "mcp"));
    let marked = sent
        .enumerate()
        .find(|(_, tool)| matches!(tool, ToolDef::Custom(c) if c.cache_control.is_some()));
    match marked {
        Some((at, _)) => Err(rejection(&format!("tools.{at}.cache_control"))),
        None => Ok(()),
    }
}

/// Serve `tools`, with routectl's markers on and `known` refusals learned.
async fn served_with_own_marker(
    shape: Shape,
    answer: Answer,
    surface: Surface,
    known: &[&str],
    req: ChatRequest,
) -> (Vec<Value>, Router, Outcome) {
    let provider = ScriptedProvider::new(Some(shape), answer);
    let router =
        router(ANTHROPIC, true, &[Arc::clone(&provider)]).with_wire_check_params(EVERY_ATTEMPT);
    know_refused(&router, known);
    let outcome = dispatch(&router, surface, req).await;
    let sent = provider.sent.lock().clone();
    (sent, router, outcome)
}

/// Lists around the custom tool `b`, which routectl marks. The advisor is left
/// out before the marker is placed, the search on a retry after it.
fn lists_around_the_marked_tool() -> Vec<(&'static str, Vec<Value>)> {
    vec![
        ("none left out", vec![custom("a"), custom("b")]),
        ("search first", vec![search(), custom("a"), custom("b")]),
        ("search between", vec![custom("a"), search(), custom("b")]),
        ("search last", vec![custom("a"), custom("b"), search()]),
        (
            "learned removal last",
            vec![custom("a"), custom("b"), advisor()],
        ),
        (
            "search first, learned removal last",
            vec![search(), custom("a"), custom("b"), advisor()],
        ),
        (
            "a second search behind",
            vec![search(), custom("a"), custom("b"), {
                let mut second = search();
                second["name"] = json!("second_search");
                second
            }],
        ),
        (
            "withheld by the egress",
            vec![withheld(), custom("a"), custom("b")],
        ),
        (
            "withheld by the egress beside a search",
            vec![withheld(), custom("a"), search(), custom("b")],
        ),
    ]
}

#[tokio::test]
async fn an_own_marker_beside_left_out_tools_is_no_finding() {
    for (name, tools) in lists_around_the_marked_tool() {
        let (sent, router, outcome) = served_with_own_marker(
            anthropic_egress,
            refuse_search_while_carried,
            Surface::Complete,
            &["advisor"],
            request_of(&tools),
        )
        .await;

        assert!(outcome.served, "{name}");
        let last = sent.last().expect("a body");
        assert_eq!(names(last), ["a", "b"], "{name}: premise");
        assert_eq!(marked(last), ["b"], "{name}: premise");
        assert_eq!(differences(&router), Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn a_marker_nobody_declared_is_reported_at_the_clients_index() {
    for (name, tools) in lists_around_the_marked_tool() {
        let (sent, router, _) = served_with_own_marker(
            |req, client| {
                let mut body = anthropic_egress(req, client);
                tool_mut(&mut body, "a")["cache_control"] = json!({"type": "ephemeral"});
                body
            },
            refuse_search_while_carried,
            Surface::Complete,
            &["advisor"],
            request_of(&tools),
        )
        .await;

        let expected = format!("added /tools/{}/cache_control", place_of(&tools, "a"));
        assert_eq!(differences(&router), vec![expected; sent.len()], "{name}");
    }
}

// ---------------------------------------------------------------------------
// A refused marker
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_refused_marker_is_undone_wherever_its_tool_is_sent() {
    for surface in SURFACES {
        for (name, tools) in lists_around_the_marked_tool() {
            let name = format!("{surface:?} {name}");

            let (sent, router, outcome) = served_with_own_marker(
                anthropic_egress,
                refuse_search_then_marker,
                surface,
                &["advisor"],
                request_of(&tools),
            )
            .await;

            assert!(outcome.served, "{name}: served");
            let [.., refused, retry] = sent.as_slice() else {
                panic!("{name}: the attempt was re-sent");
            };
            assert_eq!(marked(refused), ["b"], "{name}: premise");
            let mut expected = refused.clone();
            tool_mut(&mut expected, "b")
                .as_object_mut()
                .expect("a tool")
                .remove("cache_control");
            assert_eq!(*retry, expected, "{name}: only the marker is gone");
            assert_eq!(
                rejections(&router.wire_check_snapshot()).last(),
                Some(&("routectl_added", FieldRepairOutcome::Repaired)),
                "{name}"
            );
            assert_eq!(
                warned(&outcome.events).last().map(|w| w.2.as_str()),
                Some("cache_placement"),
                "{name}"
            );
            assert_eq!(differences(&router), Vec::<String>::new(), "{name}");
        }
    }
}

/// A client `null` where the marked tool is sent is another tool's, so it does
/// not stand in the way of the undo.
#[tokio::test]
async fn the_undo_reads_the_marked_tool_of_the_client_not_the_one_at_the_sent_place() {
    let tools = [with_marker(search(), Value::Null), custom("b")];

    let (sent, _, outcome) = served_with_own_marker(
        anthropic_egress,
        refuse_search_then_marker,
        Surface::Complete,
        &[],
        request_of(&tools),
    )
    .await;

    assert!(outcome.served);
    assert_eq!(sent.len(), 3);
    assert_eq!(marked(&sent[2]), Vec::<&str>::new());
}

/// A marker the client's body holds and the request does not is left alone:
/// undoing routectl's would not restore what the client sent.
#[tokio::test]
async fn a_marker_the_undo_would_not_restore_is_left_on() {
    for tools in [
        vec![search(), custom("a"), custom("b")],
        vec![custom("a"), custom("b")],
    ] {
        let mut req = request_of(&tools);
        let mut client = tools.clone();
        let at = place_of(&client, "b");
        client[at] = with_marker(
            client[at].clone(),
            json!({"type": "ephemeral", "ttl": "1h"}),
        );
        req = with_client_member(req, "tools", json!(client));

        let (sent, _, outcome) = served_with_own_marker(
            anthropic_egress,
            refuse_search_then_marker,
            Surface::Complete,
            &[],
            req,
        )
        .await;

        assert!(!outcome.served);
        assert_eq!(marked(sent.last().expect("a body")), ["b"]);
    }
}

#[tokio::test]
async fn a_refused_marker_of_the_client_is_never_taken_off() {
    let marked_b = || with_marker(custom("b"), json!({"type": "ephemeral"}));
    for tools in [
        vec![custom("a"), marked_b()],
        vec![search(), custom("a"), marked_b()],
        vec![search(), marked_b(), custom("a")],
    ] {
        let (sent, _, outcome) = served_with_own_marker(
            anthropic_egress,
            refuse_search_then_marker,
            Surface::Complete,
            &["advisor"],
            request_of(&tools),
        )
        .await;

        assert!(!outcome.served);
        for body in &sent {
            assert_eq!(marked(body), ["b"]);
        }
    }
}
