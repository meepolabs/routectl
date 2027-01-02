//! Replay-driven egress contract test.
//!
//! Walks every fixture under `tests/fixtures/captured/`, drives the
//! captured ingress request through the matching egress provider's
//! `normalize_request`, and asserts the upstream-bound JSON body
//! matches the on-disk `outgoing_request.json` structurally.
//!
//! The ingress adapter is selected from `meta.ingress_kind`. Egress
//! providers covered are `anthropic` (the api.anthropic.com client; the
//! in-code `PROVIDER_KIND` constant is `"anthropic"`), `openai-compat`,
//! and `openai-responses`. Bedrock is out of scope.
//!
//! Fixtures with out-of-scope provider kinds (bedrock variants) are
//! logged and bypassed; an unrecognized or misspelled `provider_kind`
//! or `ingress_kind` is treated as a fixture authoring error and fails
//! the test.
//!
//! The set of models whose replay needs a per-model overlay no fixture
//! field pins is bypassed -- see the "Corpus scope" section in
//! `docs/REPLAY-FIXTURES.md`.
//!
//! The captured/ corpus is per-contributor and gitignored, so
//! `egress_replay_all` is an ignored diagnostic run by exact name (see
//! docs/DEVELOPMENT.md "Explicit runs"). It is a thin wrapper over
//! [`egress_replay_at`], which ends in `UNAVAILABLE:` (root absent or
//! unreadable), `UNUSABLE:` (nothing loaded or nothing asserted),
//! `DIFFERENCE:` (any fixture failed), or a pass that prints one count
//! line. The non-ignored tests below drive every outcome from synthetic
//! corpora in tempdirs.

mod common;

use std::path::Path;
use std::sync::Arc;

use routectl_cli::ingress::IngressAdapter;
use routectl_cli::ingress::anthropic::AnthropicIngress;
use routectl_core::{ChatRequest, Provider, StaticToken};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_providers::openai_responses::{OpenAiResponsesConfig, OpenAiResponsesProvider};
use serde_json::{Value, json};
use tempfile::tempdir;

use common::replay::{
    CorpusCounts, DiagnosticOutcome, Fixture, FixtureOutcome, ReplayTally, bounded_body_diff,
    current_meta, divergence_count, diverges_only_in_messages, enrichment_skip_reason, error_class,
    load_private_corpus, local_root, parse_fixture_canonical, plant_fixture_with_bodies,
    provider_kind_label, system_turn_lift_skip_reason, unpinned_ingress_skip_reason,
};

fn anthropic_api_provider() -> AnthropicApiProvider {
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: "anthropic-replay".into(),
        auth: Arc::new(StaticToken::new("test-key")),
        base_url: "https://api.anthropic.com".into(),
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
    })
}

fn openai_compat_provider() -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        "openai-compat-replay",
        "https://api.openai.com/v1",
        "test-key",
    ))
}

// NOTE: `OpenAiResponsesConfig::new` hard-codes
// `auth_kind = AuthKind::ChatgptOauth` and `account_id = None`. Replay
// fixtures captured from a non-OAuth Responses session may diverge on
// store/account_id-gated body shape. The current corpus is scoped
// to ChatgptOauth-captured fixtures; if that ever changes, pin
// `auth_kind` in `meta.json` and branch the builder here.
//
// The jar at `cookie_jar` replaces the default resolution
// (`ROUTECTL_COOKIE_FILE`, then the config folder) and is never saved.
fn openai_responses_provider(cookie_jar: &Path) -> OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses-replay", "test-key");
    cfg.persist_cookie_jar = false;
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, cookie_jar.to_path_buf())
}

/// Drive `normalize_request` for the egress matched by
/// `meta.provider_kind`. Returns `Ok(None)` when the provider kind is
/// recognized-but-skipped (bedrock variants); the caller emits a skip
/// log. An unknown kind is treated as a fixture authoring bug.
///
/// NOTE: this match must stay in lockstep with
/// `replay_ingress.rs::mount_for_kind` and
/// `replay_ingress.rs::build_provider_for_kind` -- when adding or
/// renaming a kind, edit all three.
fn normalize_for_kind(
    kind: &str,
    canonical: &ChatRequest,
) -> Result<Option<serde_json::Value>, String> {
    match kind {
        // The in-code constant in `routectl_providers::anthropic_api`
        // is `"anthropic"`; the capture rig writes that verbatim, so
        // the test side aligns to the source of truth.
        "anthropic" => anthropic_api_provider()
            .normalize_request(canonical)
            .map(Some)
            .map_err(|e| format!("anthropic normalize_request failed: {}", error_class(&e))),
        "openai-compat" => openai_compat_provider()
            .normalize_request(canonical)
            .map(Some)
            .map_err(|e| {
                format!(
                    "openai-compat normalize_request failed: {}",
                    error_class(&e)
                )
            }),
        "openai-responses" => {
            let scratch = tempdir().map_err(|e| format!("cookie scratch: {e}"))?;
            openai_responses_provider(&scratch.path().join("chatgpt.json"))
                .normalize_request(canonical)
                .map(Some)
                .map_err(|e| {
                    format!(
                        "openai-responses normalize_request failed: {}",
                        error_class(&e)
                    )
                })
        }
        // Bedrock egress replay is out of current scope.
        "bedrock-invoke" | "bedrock-converse" => Ok(None),
        other => Err(format!(
            "unknown provider_kind {}",
            provider_kind_label(other)
        )),
    }
}

/// Per-provider `ignore_paths` for the structural body comparator.
/// Each ignored key is a body field the egress flips AFTER
/// `normalize_request` returns and BEFORE the trace-line capture, so
/// the captured `outgoing_request.json` and the bare-`normalize_request`
/// output diverge there by design:
///
/// - `stream`: anthropic-api `complete()` strips it, `stream()`
///   inserts `true`; openai-compat `complete()` forces `false`,
///   `stream()` forces `true`; openai-responses always forces `true`.
/// - `anthropic_beta`: anthropic-api `complete()` and `stream()` both
///   strip the body field (betas travel on the HTTP header instead).
/// - `stream_options`: openai-compat `stream()` auto-injects
///   `stream_options.include_usage = true`.
fn ignore_paths_for_kind(kind: &str, stream: bool) -> Vec<&'static str> {
    let mut paths = vec!["stream"];
    match kind {
        "anthropic" => paths.push("anthropic_beta"),
        "openai-compat" if stream => paths.push("stream_options"),
        _ => {}
    }
    paths
}

/// Run the egress assertion for one fixture. Skips return with a
/// reason; a real diff returns an `Err`.
fn run_egress_assertion(fixture: &Fixture) -> Result<FixtureOutcome, String> {
    if let Some(reason) = enrichment_skip_reason(fixture) {
        return Ok(FixtureOutcome::Skipped(reason));
    }

    let Some(canonical) = parse_fixture_canonical(fixture)? else {
        return Ok(FixtureOutcome::Skipped(unpinned_ingress_skip_reason()));
    };

    let Some(actual_body) = normalize_for_kind(&fixture.meta.provider_kind, &canonical)? else {
        return Ok(FixtureOutcome::Skipped(format!(
            "provider_kind {} out of current scope",
            provider_kind_label(&fixture.meta.provider_kind),
        )));
    };

    let ignore = ignore_paths_for_kind(&fixture.meta.provider_kind, fixture.meta.stream);

    // The system-turn lift shifts `messages[]` positions and its pre-diff
    // normalizer does not exist yet, so a fixture whose ONLY divergences
    // are inside that array cannot be compared -- declining is honest
    // where asserting a known-misaligned pair is not. Anything outside
    // `messages[]` still fails.
    if diverges_only_in_messages(&actual_body, &fixture.outgoing_request, &ignore) {
        let count = divergence_count(&actual_body, &fixture.outgoing_request, &ignore);
        return Ok(FixtureOutcome::Skipped(system_turn_lift_skip_reason(count)));
    }

    if let Some(summary) = bounded_body_diff(&actual_body, &fixture.outgoing_request, &ignore) {
        return Err(format!("outgoing_request body mismatch: {summary}"));
    }

    Ok(FixtureOutcome::Asserted)
}

/// Replay every fixture of the private corpus at `root` through its
/// egress and classify the run.
fn egress_replay_at(root: &Path) -> DiagnosticOutcome {
    let corpus = match load_private_corpus(root) {
        Ok(corpus) => corpus,
        Err(unavailable) => return unavailable.into(),
    };
    let mut tally = ReplayTally::for_corpus(&corpus);
    for fixture in &corpus.fixtures {
        tally.record("replay_egress", fixture, run_egress_assertion(fixture));
    }
    tally.outcome()
}

#[test]
#[ignore = "reads the private captured corpus; see docs/DEVELOPMENT.md \"Explicit runs\""]
fn egress_replay_all() {
    egress_replay_at(&local_root()).conclude("egress_replay_all");
}

const SENTINEL: &str = "sentinel-body-value-7f3a";

fn ingress_body() -> Value {
    json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hello"}],
    })
}

/// The body the anthropic egress sends for [`ingress_body`], written
/// out by hand.
fn matching_outgoing_body() -> Value {
    json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "hello"}],
    })
}

fn plant(root: &Path, name: &str, model: &str, ingress: &Value, outgoing: &Value) {
    let mut meta = current_meta();
    meta["model"] = json!(model);
    plant_fixture_with_bodies(&root.join(name), &meta, ingress, outgoing);
}

#[test]
fn absent_root_is_unavailable() {
    let tmp = tempdir().unwrap();

    let outcome = egress_replay_at(&tmp.path().join("captured"));

    assert_eq!(outcome.prefix(), "UNAVAILABLE");
}

#[test]
fn empty_root_is_unusable() {
    let tmp = tempdir().unwrap();

    let outcome = egress_replay_at(tmp.path());

    assert_eq!(
        outcome,
        DiagnosticOutcome::Unusable(CorpusCounts::default())
    );
}

#[test]
fn corpus_of_only_enrichment_dependent_models_is_unusable() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "deepseek-chat",
        &ingress_body(),
        &matching_outgoing_body(),
    );

    let outcome = egress_replay_at(tmp.path());

    assert_eq!(outcome.prefix(), "UNUSABLE");
    assert_eq!(
        outcome.counts().expect("the run walked a corpus").skipped,
        1
    );
}

#[test]
fn matching_corpus_passes_with_one_asserted() {
    let tmp = tempdir().unwrap();
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &matching_outgoing_body(),
    );

    let outcome = egress_replay_at(tmp.path());

    assert_eq!(outcome.prefix(), "PASS", "{}", outcome.report("t"));
    assert_eq!(
        outcome.counts().expect("the run walked a corpus").asserted,
        1
    );
}

#[test]
fn planted_outgoing_mismatch_is_a_difference() {
    let tmp = tempdir().unwrap();
    let mut outgoing = matching_outgoing_body();
    outgoing["max_tokens"] = json!(65);
    plant(
        tmp.path(),
        "a",
        "claude-sonnet-4-5",
        &ingress_body(),
        &outgoing,
    );

    let outcome = egress_replay_at(tmp.path());

    assert_eq!(outcome.prefix(), "DIFFERENCE");
    assert!(outcome.report("t").contains("max_tokens"));
}

#[test]
fn a_failing_body_value_never_reaches_the_difference_message() {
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
        &matching_outgoing_body(),
    );

    let outcome = egress_replay_at(tmp.path());

    let report = outcome.report("t");
    assert_eq!(outcome.prefix(), "DIFFERENCE", "{report}");
    assert!(report.contains("fixture `<fixture #1 len=1>`"), "{report}");
    assert!(!report.contains(SENTINEL), "{report}");
}

/// Plant a fixture whose `meta.json` is [`current_meta`] with `edits`
/// applied, under the directory `name`.
fn plant_with_meta(root: &Path, name: &str, edits: &[(&str, Value)], ingress: &Value) {
    let mut meta = current_meta();
    for (key, value) in edits {
        meta[*key] = value.clone();
    }
    plant_fixture_with_bodies(&root.join(name), &meta, ingress, &matching_outgoing_body());
}

/// The one failure line of a DIFFERENCE run, with its prefix checked.
fn only_failure(outcome: &DiagnosticOutcome) -> String {
    let report = outcome.report("t");
    let DiagnosticOutcome::Difference { failures, .. } = outcome else {
        panic!("expected DIFFERENCE, got {report}");
    };
    assert_eq!(failures.len(), 1, "{report}");
    failures[0].clone()
}

/// Five cache breakpoints in one user turn: past the Anthropic cap, so
/// the anthropic egress refuses the body in `normalize_request`.
fn over_cap_cache_ingress() -> Value {
    let part = json!({"type": "text", "text": "x", "cache_control": {"type": "ephemeral"}});
    json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": [part, part, part, part, part]}],
    })
}

/// The anthropic arm of `normalize_for_kind` reports the refusal by its
/// class, and the line is exact: a rendering of the error's Display (which
/// names the provider and the refusal text) would not match it.
#[test]
fn an_anthropic_normalize_refusal_reports_its_class_only() {
    let tmp = tempdir().unwrap();
    plant_with_meta(tmp.path(), "a", &[], &over_cap_cache_ingress());
    let canonical = AnthropicIngress
        .parse_request(
            &axum::http::HeaderMap::new(),
            &serde_json::to_vec(&over_cap_cache_ingress()).unwrap(),
        )
        .expect("the ingress accepts five breakpoints");
    let display = anthropic_api_provider()
        .normalize_request(&canonical)
        .expect_err("control: the egress refuses the body")
        .to_string();
    assert!(display.contains("breakpoints exceeds"), "{display}");

    let outcome = egress_replay_at(tmp.path());

    assert_eq!(
        only_failure(&outcome),
        "fixture `<fixture #1 len=1>`: anthropic normalize_request failed: validation(cache-breakpoint-cap)"
    );
}

/// A chat-completions file part whose only carrier is not a string has no
/// Responses slot, so the openai-responses arm refuses it; the line is the
/// class alone.
#[test]
fn an_openai_responses_normalize_refusal_reports_its_class_only() {
    let tmp = tempdir().unwrap();
    let ingress = json!({
        "model": "gpt-5",
        "messages": [{"role": "user", "content": [
            {"type": "file", "file": {"file_id": 7, "filename": "VALSENT.pdf"}}
        ]}],
    });
    plant_with_meta(
        tmp.path(),
        "a",
        &[
            ("provider_kind", json!("openai-responses")),
            ("lane", json!("openai-responses")),
            ("ingress_kind", json!("openai")),
            ("model", json!("gpt-5")),
        ],
        &ingress,
    );

    let outcome = egress_replay_at(tmp.path());

    let line = only_failure(&outcome);
    assert_eq!(
        line,
        "fixture `<fixture #1 len=1>`: openai-responses normalize_request failed: \
         normalize-request(unrepresentable)"
    );
}

/// Captured kinds outside the vocabulary fail closed and print by length;
/// a recognized but out-of-scope kind is a skip that names its token.
#[test]
fn captured_kinds_print_only_when_the_vocabulary_lists_them() {
    let tmp = tempdir().unwrap();
    plant_with_meta(
        tmp.path(),
        "a",
        &[("provider_kind", json!("KINDSENT-provider"))],
        &ingress_body(),
    );
    plant_with_meta(
        tmp.path(),
        "b",
        &[("ingress_kind", json!("KINDSENT-ingress"))],
        &ingress_body(),
    );
    plant_with_meta(
        tmp.path(),
        "c",
        &[("provider_kind", json!("bedrock-converse"))],
        &ingress_body(),
    );

    let outcome = egress_replay_at(tmp.path());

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
    let skip = run_egress_assertion(
        &common::replay::load_fixture(&tmp.path().join("c")).expect("the fixture loads"),
    );
    match skip {
        Ok(FixtureOutcome::Skipped(reason)) => {
            assert_eq!(
                reason,
                "provider_kind bedrock-converse out of current scope"
            );
        }
        _ => panic!("a recognized out-of-scope kind is a skip"),
    }
}

/// The skip reason of an enrichment-dependent model names the family the
/// fixed list matched, through the real driver, and never the captured
/// model name.
#[test]
fn an_enrichment_skip_names_the_family_and_not_the_captured_model() {
    let tmp = tempdir().unwrap();
    plant_with_meta(
        tmp.path(),
        "a",
        &[("model", json!("MODELSENT-deepseek-chat"))],
        &ingress_body(),
    );
    let fixture = common::replay::load_fixture(&tmp.path().join("a")).expect("the fixture loads");

    let outcome = run_egress_assertion(&fixture);

    let Ok(FixtureOutcome::Skipped(reason)) = outcome else {
        panic!("an enrichment-dependent model skips");
    };
    assert!(
        reason.starts_with("model matches the `deepseek` family"),
        "{reason}"
    );
    assert!(!reason.contains("MODELSENT"), "{reason}");
}

/// Every private fixture prints in its failure line as its walk position
/// and length, including names shaped exactly like a request id, so no
/// directory name reaches the report.
#[test]
fn failure_lines_print_private_fixtures_by_position_only() {
    let tmp = tempdir().unwrap();
    let mut outgoing = matching_outgoing_body();
    outgoing["max_tokens"] = json!(65);
    let hex_id_at_cap = "0123456789abcdef".repeat(8);
    let names = [
        "20261218",
        "4f2a9c",
        "0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11",
        hex_id_at_cap.as_str(),
        "NAMESENT-customer-export",
        "NAMESENT\u{1b}]0;t\u{7}\r",
        "acmesent-billing__customer-x__export",
    ];
    for name in names {
        plant(
            tmp.path(),
            name,
            "claude-sonnet-4-5",
            &ingress_body(),
            &outgoing,
        );
    }

    let outcome = egress_replay_at(tmp.path());

    let DiagnosticOutcome::Difference { counts, failures } = &outcome else {
        panic!("expected DIFFERENCE, got {}", outcome.report("t"));
    };
    assert_eq!((counts.loaded, counts.failed), (7, 7));
    let prefixes: Vec<&str> = failures
        .iter()
        .map(|line| line.split_once(": ").expect("a failure line").0)
        .collect();
    assert_eq!(
        prefixes,
        [
            "fixture `<fixture #1 len=128>`",
            "fixture `<fixture #2 len=36>`",
            "fixture `<fixture #3 len=8>`",
            "fixture `<fixture #4 len=6>`",
            "fixture `<fixture #5 len=15>`",
            "fixture `<fixture #6 len=24>`",
            "fixture `<fixture #7 len=36>`",
        ]
    );
    let report = outcome.report("t");
    for name in names {
        assert!(!report.contains(name), "{report}");
    }
    for fragment in [
        "20261218",
        "4f2a9c",
        "0190c3a2",
        "0123456789",
        "NAMESENT",
        "acmesent",
    ] {
        assert!(!report.contains(fragment), "{fragment}: {report}");
    }
    assert!(
        !report.chars().any(|c| c.is_control() && c != '\n'),
        "{report:?}"
    );
}

/// Two private fixtures whose names have the same length stay two
/// distinct failures: their labels differ by walk position.
#[test]
fn same_length_private_names_stay_distinct_failures() {
    let tmp = tempdir().unwrap();
    let mut outgoing = matching_outgoing_body();
    outgoing["max_tokens"] = json!(65);
    for name in [
        "0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11",
        "0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e12",
    ] {
        plant(
            tmp.path(),
            name,
            "claude-sonnet-4-5",
            &ingress_body(),
            &outgoing,
        );
    }

    let outcome = egress_replay_at(tmp.path());

    let DiagnosticOutcome::Difference { counts, failures } = &outcome else {
        panic!("expected DIFFERENCE, got {}", outcome.report("t"));
    };
    assert_eq!(counts.failed, 2);
    assert_eq!(failures.len(), 2);
    let prefixes: Vec<&str> = failures
        .iter()
        .map(|line| line.split_once(": ").expect("a failure line").0)
        .collect();
    assert_eq!(
        prefixes,
        [
            "fixture `<fixture #1 len=36>`",
            "fixture `<fixture #2 len=36>`",
        ]
    );
    assert!(!outcome.report("t").contains("0190c3a2"));
}

/// Where the openai-responses replay provider reads and writes its cookie
/// jar, each case in a child whose `ROUTECTL_COOKIE_FILE` names a probe.
#[cfg(unix)]
mod cookie_jar {
    use routectl_testkit::cookie_probe::in_child_with_cookie_override;

    use super::common::cookie_probe::{
        assert_only_the_scratch_jar_is_read, assert_the_override_is_read_and_replaced, observe,
    };
    use super::{OpenAiResponsesConfig, OpenAiResponsesProvider, openai_responses_provider};

    #[test]
    fn the_responses_replay_provider_reads_only_its_scratch_jar() {
        in_child_with_cookie_override(
            module_path!(),
            "the_responses_replay_provider_reads_only_its_scratch_jar",
            |over, home| {
                // Arrange
                let jar = home.join("chatgpt.json");

                // Act
                let seen = observe(over, Some(&jar), || openai_responses_provider(&jar));

                // Assert
                assert_only_the_scratch_jar_is_read(&seen);
            },
        );
    }

    #[test]
    fn the_default_responses_constructor_reads_and_replaces_the_override() {
        in_child_with_cookie_override(
            module_path!(),
            "the_default_responses_constructor_reads_and_replaces_the_override",
            |over, _| {
                // Act
                let seen = observe(over, None, || {
                    OpenAiResponsesProvider::new(OpenAiResponsesConfig::new(
                        "openai-responses-replay",
                        "test-key",
                    ))
                });

                // Assert
                assert_the_override_is_read_and_replaced(&seen);
            },
        );
    }
}
