//! Replay-driven ingress contract test.
//!
//! Walks every fixture under `tests/fixtures/captured/`, mounts the
//! captured upstream response in a wiremock server, drives the
//! matching egress provider's `complete()` against it, runs the
//! resulting canonical `ChatResponse` through `AnthropicIngress::
//! render_response`, and asserts the rendered JSON body matches the
//! captured `egress_response` structurally.
//!
//! Current scope: the response render is anthropic-only, non-stream
//! fixtures only. The REQUEST leg parses through the adapter named by
//! `meta.ingress_kind`; the render leg still goes through
//! `AnthropicIngress`, so a fixture captured on another ingress dialect
//! compares an Anthropic-shape render against its own dialect's captured
//! response and is expected to diverge until the render leg dispatches
//! too. Stream fixtures captured today have empty
//! `egress_response`/`upstream_response` slots (the capture rig does
//! not write stream bodies yet); this test skips them with an info
//! log so the rest of the corpus still runs. Bedrock egress is also
//! out of scope.
//!
//! Openai-responses ingress replay is deferred from the current scope:
//! `OpenAiResponsesProvider::complete()` always sets `stream:true`
//! and consumes SSE, so a wiremock returning a captured
//! post-extraction JSON body breaks the eventsource parser. Replay
//! of that egress arrives once the capture rig writes a raw-SSE
//! variant (or the test driver wraps the JSON in a synthetic event
//! stream).
//!
//! The set of models whose replay needs a per-model overlay no fixture
//! field pins is bypassed -- see the "Corpus scope" section in
//! `docs/REPLAY-FIXTURES.md`.
//!
//! The captured/ corpus is per-contributor and gitignored, so
//! `ingress_replay_all` is an ignored diagnostic run by exact name (see
//! docs/DEVELOPMENT.md "Explicit runs"). It is a thin wrapper over
//! [`ingress_replay_at`], which ends in `UNAVAILABLE:` (root absent or
//! unreadable), `UNUSABLE:` (nothing loaded or nothing asserted, for
//! example a corpus of only out-of-scope captures), `DIFFERENCE:` (any
//! fixture failed), or a pass that prints one count line. The
//! non-ignored tests below drive every outcome from synthetic corpora in
//! tempdirs.

mod common;

use std::path::Path;
use std::sync::Arc;

use routectl_cli::ingress::IngressAdapter;
use routectl_cli::ingress::anthropic::AnthropicIngress;
use routectl_core::{Provider, StaticToken};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::replay::{
    CorpusCounts, DiagnosticOutcome, Fixture, FixtureOutcome, ReplayTally, bounded_body_diff,
    current_meta, enrichment_skip_reason, error_class, json_error_class, load_private_corpus,
    local_root, parse_fixture_canonical, plant_fixture_with_bodies, provider_kind_label,
    unpinned_ingress_skip_reason, write_response_bodies,
};

/// Description of which path + content-type the egress provider hits
/// upstream. Wiremock matches on these to serve the captured response.
struct EgressMount {
    method_str: &'static str,
    path_str: &'static str,
}

/// Map a provider kind to its upstream wiremock route. Returns
/// `Ok(None)` for kinds that are recognized but out of current
/// scope (bedrock variants, openai-responses); an unknown kind is
/// treated as a fixture authoring bug and surfaces as an `Err`.
///
/// NOTE: this match must stay in lockstep with
/// `build_provider_for_kind` below and
/// `replay_egress.rs::normalize_for_kind` -- when adding or renaming
/// a kind, edit all three.
fn mount_for_kind(kind: &str) -> Result<Option<EgressMount>, String> {
    match kind {
        "anthropic" => Ok(Some(EgressMount {
            method_str: "POST",
            path_str: "/v1/messages",
        })),
        "openai-compat" => Ok(Some(EgressMount {
            method_str: "POST",
            path_str: "/chat/completions",
        })),
        // openai-responses ingress replay is deferred; see the module doc for the SSE-shape rationale.
        "openai-responses" => Ok(None),
        // Bedrock egress replay is out of current scope.
        "bedrock-invoke" | "bedrock-converse" => Ok(None),
        other => Err(format!(
            "unknown provider_kind {}",
            provider_kind_label(other)
        )),
    }
}

/// Build the egress provider for a given kind, pointed at the
/// wiremock server. Returns `Ok(None)` for kinds that are recognized
/// but out of current scope; an unknown kind surfaces as an `Err`
/// and fails the test.
///
/// NOTE: keep in lockstep with `mount_for_kind` and
/// `replay_egress.rs::normalize_for_kind`.
fn build_provider_for_kind(
    kind: &str,
    base_url: String,
) -> Result<Option<Box<dyn Provider>>, String> {
    match kind {
        "anthropic" => Ok(Some(Box::new(AnthropicApiProvider::new(
            AnthropicApiConfig {
                id: "anthropic-replay".into(),
                auth: Arc::new(StaticToken::new("test-key")),
                base_url,
                anthropic_version: "2023-06-01".into(),
                auth_kind: AuthKind::ApiKey,
                header_extras: Vec::new(),
                user_agent: None,
                forward_client_headers: Vec::new(),
                context_management: false,
                session_id: None,
                cloak: CloakConfig::default(),
                use_forwarded_bearer: false,
                client_identity: false,

                mantle: None,
            },
        )))),
        "openai-compat" => Ok(Some(Box::new(OpenAiCompatProvider::new(
            OpenAiCompatConfig::new("openai-compat-replay", base_url, "test-key"),
        )))),
        // FUTURE: replace with provider construction when SSE-aware ingress replay lands (see mount_for_kind comment).
        "openai-responses" => Ok(None),
        "bedrock-invoke" | "bedrock-converse" => Ok(None),
        other => Err(format!(
            "unknown provider_kind {}",
            provider_kind_label(other)
        )),
    }
}

/// Mount a wiremock handler returning the captured upstream body on
/// `<method> <path>` and return the running mock server.
async fn mount_upstream(mount: &EgressMount, body: Vec<u8>, content_type: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method(mount.method_str))
        .and(path(mount.path_str))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", content_type)
                .set_body_bytes(body),
        )
        .mount(&server)
        .await;
    server
}

/// Drive one non-stream fixture end-to-end and compare the rendered
/// ingress response against the captured `egress_response.json`.
async fn run_non_stream_fixture(fixture: &Fixture) -> Result<FixtureOutcome, String> {
    if fixture.upstream_response_bytes.is_empty() {
        return Ok(FixtureOutcome::Skipped(
            "no captured upstream_response; ingress side cannot be exercised".into(),
        ));
    }
    if fixture.egress_response_bytes.is_empty() {
        return Ok(FixtureOutcome::Skipped(
            "no captured egress_response; nothing to compare against".into(),
        ));
    }

    // Parse before mounting: an unpinned or unknown ingress dialect
    // decides the fixture's fate without a wiremock server ever starting.
    let Some(canonical) = parse_fixture_canonical(fixture)? else {
        return Ok(FixtureOutcome::Skipped(unpinned_ingress_skip_reason()));
    };

    let Some(mount) = mount_for_kind(&fixture.meta.provider_kind)? else {
        return Ok(FixtureOutcome::Skipped(format!(
            "provider_kind {} out of current scope",
            provider_kind_label(&fixture.meta.provider_kind),
        )));
    };

    let server = mount_upstream(
        &mount,
        fixture.upstream_response_bytes.clone(),
        "application/json",
    )
    .await;
    let Some(provider) = build_provider_for_kind(&fixture.meta.provider_kind, server.uri())? else {
        return Ok(FixtureOutcome::Skipped(format!(
            "provider_kind {} has no current-scope builder",
            provider_kind_label(&fixture.meta.provider_kind),
        )));
    };

    let response = provider
        .complete(canonical)
        .await
        .map_err(|e| format!("provider.complete failed: {}", error_class(&e)))?;
    let rendered_bytes = AnthropicIngress.render_response(response).map_err(|e| {
        format!(
            "AnthropicIngress.render_response failed: {}",
            error_class(&e)
        )
    })?;
    let rendered: Value = serde_json::from_slice(&rendered_bytes).map_err(|e| {
        format!(
            "rendered ingress response parse failed: {}",
            json_error_class(&e)
        )
    })?;

    let expected: Value = serde_json::from_slice(&fixture.egress_response_bytes).map_err(|e| {
        format!(
            "egress_response.json parse failed: {}",
            json_error_class(&e)
        )
    })?;
    if let Some(summary) = bounded_body_diff(&rendered, &expected, &[]) {
        return Err(format!("rendered ingress response mismatch: {summary}"));
    }
    Ok(FixtureOutcome::Asserted)
}

/// Drive one fixture, dispatching to the stream or non-stream path
/// based on `meta.stream`. Stream fixtures are skipped pending the
/// capture rig writing stream bodies.
async fn run_fixture(fixture: &Fixture) -> Result<FixtureOutcome, String> {
    if let Some(reason) = enrichment_skip_reason(fixture) {
        return Ok(FixtureOutcome::Skipped(reason));
    }
    if fixture.meta.stream {
        return Ok(FixtureOutcome::Skipped(
            "stream fixture; stream-body capture deferred".into(),
        ));
    }
    run_non_stream_fixture(fixture).await
}

/// Replay every fixture of the private corpus at `root` through its
/// egress and the Anthropic render, and classify the run.
async fn ingress_replay_at(root: &Path) -> DiagnosticOutcome {
    let corpus = match load_private_corpus(root) {
        Ok(corpus) => corpus,
        Err(unavailable) => return unavailable.into(),
    };
    let mut tally = ReplayTally::for_corpus(&corpus);
    for fixture in &corpus.fixtures {
        tally.record("replay_ingress", fixture, run_fixture(fixture).await);
    }
    tally.outcome()
}

#[tokio::test]
#[ignore = "reads the private captured corpus; see docs/DEVELOPMENT.md \"Explicit runs\""]
async fn ingress_replay_all() {
    ingress_replay_at(&local_root())
        .await
        .conclude("ingress_replay_all");
}

const SENTINEL: &str = "sentinel-body-value-7f3a";

fn ingress_body() -> Value {
    json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hello"}],
    })
}

/// An Anthropic Messages response as the upstream returns it.
fn upstream_response() -> Value {
    json!({
        "id": "msg_synthetic_01",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5",
        "content": [{"type": "text", "text": "hi there"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 5, "output_tokens": 3},
    })
}

/// The response the client receives for [`upstream_response`], written
/// out by hand.
fn matching_egress_response() -> Value {
    json!({
        "id": "msg_synthetic_01",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5",
        "content": [{"type": "text", "text": "hi there"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 5, "output_tokens": 3},
    })
}

fn plant(root: &Path, name: &str, model: &str, ingress: &Value, egress: &Value) {
    let dir = root.join(name);
    let mut meta = current_meta();
    meta["model"] = json!(model);
    plant_fixture_with_bodies(&dir, &meta, ingress, &json!({"model": model}));
    write_response_bodies(&dir, &upstream_response(), egress);
}

#[tokio::test]
async fn absent_root_is_unavailable() {
    let tmp = tempdir().unwrap();

    let outcome = ingress_replay_at(&tmp.path().join("captured")).await;

    assert_eq!(outcome.prefix(), "UNAVAILABLE");
}

#[tokio::test]
async fn empty_root_is_unusable() {
    let tmp = tempdir().unwrap();

    let outcome = ingress_replay_at(tmp.path()).await;

    assert_eq!(
        outcome,
        DiagnosticOutcome::Unusable(CorpusCounts::default())
    );
}

#[tokio::test]
async fn corpus_of_only_enrichment_dependent_models_is_unusable() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "deepseek-chat",
        &ingress_body(),
        &matching_egress_response(),
    );

    let outcome = ingress_replay_at(tmp.path()).await;

    assert_eq!(outcome.prefix(), "UNUSABLE");
    assert_eq!(
        outcome.counts().expect("the run walked a corpus").skipped,
        1
    );
}

#[tokio::test]
async fn matching_corpus_passes_with_one_asserted() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &matching_egress_response(),
    );

    let outcome = ingress_replay_at(tmp.path()).await;

    assert_eq!(outcome.prefix(), "PASS", "{}", outcome.report("t"));
    assert_eq!(
        outcome.counts().expect("the run walked a corpus").asserted,
        1
    );
}

#[tokio::test]
async fn planted_egress_response_mismatch_is_a_difference() {
    let tmp = tempdir().unwrap();
    let mut egress = matching_egress_response();
    egress["stop_reason"] = json!("max_tokens");
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &egress,
    );

    let outcome = ingress_replay_at(tmp.path()).await;

    assert_eq!(outcome.prefix(), "DIFFERENCE");
    assert!(outcome.report("t").contains("stop_reason"));
}

#[tokio::test]
async fn a_failing_body_value_never_reaches_the_difference_message() {
    let tmp = tempdir().unwrap();
    let ingress = json!({"model": "claude-sonnet-4-5", "max_tokens": SENTINEL, "messages": []});
    let leaked = AnthropicIngress
        .parse_request(
            &axum::http::HeaderMap::new(),
            &serde_json::to_vec(&ingress).unwrap(),
        )
        .unwrap_err()
        .to_string();
    assert!(
        leaked.contains(SENTINEL),
        "control: the parse error text quotes the value: {leaked}"
    );
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress,
        &matching_egress_response(),
    );

    let outcome = ingress_replay_at(tmp.path()).await;

    let report = outcome.report("t");
    assert_eq!(outcome.prefix(), "DIFFERENCE", "{report}");
    assert!(report.contains("fixture `<fixture #1 len=1>`"), "{report}");
    assert!(!report.contains(SENTINEL), "{report}");
}

/// The one failure line of a DIFFERENCE run.
fn only_failure(outcome: &DiagnosticOutcome) -> String {
    let report = outcome.report("t");
    let DiagnosticOutcome::Difference { failures, .. } = outcome else {
        panic!("expected DIFFERENCE, got {report}");
    };
    assert_eq!(failures.len(), 1, "{report}");
    failures[0].clone()
}

/// Replace the planted fixture's raw response file `file`.
fn overwrite(root: &Path, name: &str, file: &str, bytes: &[u8]) {
    std::fs::write(root.join(name).join(file), bytes).unwrap();
}

/// An upstream response the anthropic egress cannot normalize, because its
/// `content` is a string: `provider.complete` fails with a parse error
/// that quotes the string, and the failure line carries the class alone.
#[tokio::test]
async fn a_provider_complete_failure_reports_its_class_only() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &matching_egress_response(),
    );
    let mut upstream = upstream_response();
    upstream["content"] = json!(SENTINEL);
    overwrite(
        tmp.path(),
        "a",
        "upstream_response.json",
        &serde_json::to_vec(&upstream).unwrap(),
    );
    let display = serde_json::from_value::<Vec<u8>>(json!(SENTINEL))
        .unwrap_err()
        .to_string();
    assert!(
        display.contains(SENTINEL),
        "control: a serde type error quotes the value: {display}"
    );

    let outcome = ingress_replay_at(tmp.path()).await;

    assert_eq!(
        only_failure(&outcome),
        "fixture `<fixture #1 len=1>`: provider.complete failed: normalize-response"
    );
}

/// An upstream body that is not JSON at all fails inside the egress with
/// the response status; the line carries the class and that status.
#[tokio::test]
async fn a_non_json_upstream_body_reports_the_upstream_class_and_status() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &matching_egress_response(),
    );
    overwrite(
        tmp.path(),
        "a",
        "upstream_response.json",
        format!("{SENTINEL} not json").as_bytes(),
    );

    let outcome = ingress_replay_at(tmp.path()).await;

    assert_eq!(
        only_failure(&outcome),
        "fixture `<fixture #1 len=1>`: provider.complete failed: upstream(status=200)"
    );
}

/// A captured `egress_response.json` that does not parse reports the JSON
/// error category and position only. A serde syntax error names no input
/// text, so the control is that its Display is not what the line prints.
#[tokio::test]
async fn an_unparseable_egress_response_reports_its_json_class_only() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &matching_egress_response(),
    );
    let broken = format!("{{\"id\": {SENTINEL}}}");
    overwrite(tmp.path(), "a", "egress_response.json", broken.as_bytes());
    let display = serde_json::from_slice::<Value>(broken.as_bytes())
        .unwrap_err()
        .to_string();

    let outcome = ingress_replay_at(tmp.path()).await;

    let line = only_failure(&outcome);
    assert_eq!(
        line,
        "fixture `<fixture #1 len=1>`: egress_response.json parse failed: json Syntax error at line 1 column 8"
    );
    assert!(!line.contains(&display), "{line}");
}

/// Captured kinds outside the vocabulary fail closed by length; a
/// recognized out-of-scope kind skips naming its token.
#[tokio::test]
async fn captured_kinds_print_only_when_the_vocabulary_lists_them() {
    let tmp = tempdir().unwrap();
    for (name, key, value) in [
        ("a", "provider_kind", "KINDSENT-provider"),
        ("b", "ingress_kind", "KINDSENT-ingress"),
        ("c", "provider_kind", "openai-responses"),
    ] {
        let dir = tmp.path().join(name);
        let mut meta = current_meta();
        meta[key] = json!(value);
        plant_fixture_with_bodies(&dir, &meta, &ingress_body(), &json!({}));
        write_response_bodies(&dir, &upstream_response(), &matching_egress_response());
    }

    let outcome = ingress_replay_at(tmp.path()).await;

    let report = outcome.report("t");
    let DiagnosticOutcome::Difference { counts, failures } = &outcome else {
        panic!("expected DIFFERENCE, got {report}");
    };
    assert_eq!((counts.failed, counts.skipped), (2, 1), "{report}");
    assert_eq!(
        failures,
        &vec![
            "fixture `<fixture #1 len=1>`: unknown provider_kind <unrecognized len=17>".to_string(),
            "fixture `<fixture #2 len=1>`: unknown ingress_kind <unrecognized len=16>".to_string(),
        ]
    );
    assert!(!report.contains("KINDSENT"), "{report}");
    let skipped = common::replay::load_fixture(&tmp.path().join("c")).expect("the fixture loads");
    let Ok(FixtureOutcome::Skipped(reason)) = run_fixture(&skipped).await else {
        panic!("a recognized out-of-scope kind is a skip");
    };
    assert_eq!(
        reason,
        "provider_kind openai-responses out of current scope"
    );
}
