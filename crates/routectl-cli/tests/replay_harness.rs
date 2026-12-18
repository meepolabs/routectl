//! Unit coverage for the replay harness's two selection decisions:
//! which fixtures the residual enrichment filter skips, and which ingress
//! adapter parses its captured inbound body.
//!
//! Both are driven off hand-built fixtures rather than the captured
//! corpus: the corpus is per-contributor and gitignored, so a test that
//! needed it would silently assert nothing on a fresh checkout.
//!
//! This binary also owns the unit tests of the shared `common::replay`
//! helpers, one `replay_harness/<concern>_tests.rs` module per helper
//! module. The helpers themselves carry no tests, so the other binaries
//! that declare `mod common` compile and run none of them.

mod common;

#[cfg(test)]
#[path = "replay_harness/conservation_tests.rs"]
mod conservation_tests;
#[cfg(test)]
#[path = "replay_harness/front_proxy_tests.rs"]
mod front_proxy_tests;
#[cfg(test)]
#[path = "replay_harness/gated_lanes_tests.rs"]
mod gated_lanes_tests;
#[cfg(test)]
#[path = "replay_harness/harness_tests.rs"]
mod harness_tests;
#[cfg(test)]
#[path = "replay_harness/json_diff_tests.rs"]
mod json_diff_tests;
#[cfg(test)]
#[path = "replay_harness/lane_tests.rs"]
mod lane_tests;
#[cfg(test)]
#[path = "replay_harness/loader_tests.rs"]
mod loader_tests;
#[cfg(test)]
#[path = "replay_harness/plant_tests.rs"]
mod plant_tests;
#[cfg(test)]
#[path = "replay_harness/sse_diff_tests.rs"]
mod sse_diff_tests;

use std::fs;
use std::path::Path;

use routectl_cli::ingress::IngressAdapter;
use routectl_core::{Provider, StaticToken};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use serde_json::{Value, json};
use tempfile::tempdir;

use common::replay::{
    ENRICHMENT_DEPENDENT_MODELS, FIXTURE_SCHEMA_VERSION, Fixture, bounded_body_diff, diff_all,
    divergence_count, diverges_only_in_messages, enrichment_skip_reason, ingress_for_kind,
    load_fixture, parse_fixture_canonical, system_turn_lift_skip_reason,
};

// ---------------------------------------------------------------------------
// Fixture construction
// ---------------------------------------------------------------------------

/// A thinking-enabled Anthropic Messages request. `max_tokens` sits well
/// above Anthropic's 1024 thinking floor so the legacy `Enabled` shape is
/// reachable.
fn thinking_ingress_body(model: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": 8192,
        "thinking": {"type": "enabled", "budget_tokens": 4096},
        "output_config": {"effort": "high"},
        "messages": [{"role": "user", "content": "hello"}],
    })
}

fn write_fixture_dir(root: &Path, name: &str, ingress_kind: &str, model: &str) -> Fixture {
    let dir = root.join(name);
    fs::create_dir(&dir).expect("create fixture dir");
    let meta = json!({
        "schema_version": FIXTURE_SCHEMA_VERSION,
        "provider_kind": "anthropic",
        "lane": "anthropic-api",
        "ingress_kind": ingress_kind,
        "case_id": "thinking-enabled",
        "config_sha": "abc123",
        "client": {"name": "claude-code", "version": "2.1.167", "connection_mode": "base-url"},
        "stream": false,
        "model": model,
        "routectl_version": "0.8.0",
    });
    let headers = json!([["content-type", "application/json"]]);
    fs::write(dir.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
    fs::write(
        dir.join("ingress_request.json"),
        serde_json::to_vec(&thinking_ingress_body(model)).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("ingress_request.headers.json"),
        serde_json::to_vec(&headers).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("outgoing_request.json"),
        serde_json::to_vec(&json!({"model": model})).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("outgoing_request.headers.json"),
        serde_json::to_vec(&headers).unwrap(),
    )
    .unwrap();
    load_fixture(&dir).expect("hand-built fixture loads")
}

fn anthropic_egress() -> AnthropicApiProvider {
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: "anthropic-replay".into(),
        auth: std::sync::Arc::new(StaticToken::new("test-key")),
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

/// The `thinking.type` the Anthropic egress puts on the wire for this
/// fixture.
fn wire_thinking_type(fixture: &Fixture) -> String {
    let canonical = parse_fixture_canonical(fixture)
        .expect("ingress dispatch resolves")
        .expect("fixture pins an ingress_kind");
    let body = anthropic_egress()
        .normalize_request(&canonical)
        .expect("normalize_request succeeds");
    body.get("thinking")
        .and_then(|t| t.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("<absent>")
        .to_string()
}

// ---------------------------------------------------------------------------
// Enrichment: the closed skip
// ---------------------------------------------------------------------------

/// A pre-4.7 Anthropic model replays on the legacy shape it was sent.
#[test]
fn pre_adaptive_anthropic_model_replays_under_the_legacy_wire_shape() {
    // Arrange
    let tmp = tempdir().unwrap();
    let fixture = write_fixture_dir(tmp.path(), "sonnet", "anthropic", "claude-sonnet-4-5");

    // Act
    let shape = wire_thinking_type(&fixture);

    // Assert
    assert!(enrichment_skip_reason(&fixture).is_none());
    assert_eq!(
        shape, "enabled",
        "a non-adaptive model must keep the legacy thinking shape"
    );
}

/// The narrowed predicate still catches what it must: the DeepSeek family
/// depends on a `history_reasoning` value no fixture field pins, and the
/// skip reason names that missing overlay and the family entry that
/// matched, never the captured model name.
#[test]
fn deepseek_model_still_skips_naming_the_overlay_and_family_but_not_the_model() {
    // Arrange: a model name carrying a sentinel around the family token.
    let tmp = tempdir().unwrap();
    let model = "MODELSENT-DeepSeek-v4-9f1";
    let fixture = write_fixture_dir(tmp.path(), "ds", "anthropic", model);

    // Act
    let skip = enrichment_skip_reason(&fixture);

    // Assert
    let reason = skip.expect("deepseek must still skip");
    assert!(
        reason.contains("history_reasoning"),
        "skip reason must name the missing overlay: {reason}"
    );
    assert!(
        reason.contains("`deepseek` family"),
        "skip reason must name the matched family entry: {reason}"
    );
    assert!(!reason.contains("MODELSENT"), "model name leaked: {reason}");
    assert!(!reason.contains("v4-9f1"), "model name leaked: {reason}");
}

/// Paired control for the narrowing: `opus-4` as a bare substring used to
/// catch every Anthropic Opus-4 capture. The residual set must no longer
/// mention it, and a 4.5-generation Opus capture must not skip.
#[test]
fn the_residual_set_no_longer_catches_the_whole_opus_4_family() {
    // Arrange
    let tmp = tempdir().unwrap();
    let fixture = write_fixture_dir(tmp.path(), "opus45", "anthropic", "claude-opus-4-5");

    // Act
    let skip = enrichment_skip_reason(&fixture);

    // Assert
    assert!(
        !ENRICHMENT_DEPENDENT_MODELS.contains(&"opus-4"),
        "the residual set must not carry the broad opus-4 substring"
    );
    assert!(
        skip.is_none(),
        "a pre-adaptive Opus capture must replay, got: {skip:?}"
    );
}

/// A fixture with no `meta.model` at all carries no enrichment signal and
/// no reason to skip -- the filter keys on the model, so absence is not a
/// match.
#[test]
fn fixture_without_a_pinned_model_does_not_skip() {
    // Arrange
    let tmp = tempdir().unwrap();
    let mut fixture = write_fixture_dir(tmp.path(), "src", "anthropic", "claude-sonnet-4-5");
    fixture.meta.model = None;

    // Act
    let skip = enrichment_skip_reason(&fixture);

    // Assert
    assert!(skip.is_none(), "absent model must not match: {skip:?}");
}

// ---------------------------------------------------------------------------
// Ingress dispatch
// ---------------------------------------------------------------------------

/// Each token the capture rig can write resolves to the adapter whose
/// `id()` produced it -- the lookup is an identity round-trip, so a
/// vocabulary drift on either side shows up here.
#[test]
fn each_known_ingress_kind_resolves_to_the_adapter_that_named_it() {
    for token in ["anthropic", "openai", "openai-responses"] {
        // Act
        let resolved = ingress_for_kind(token)
            .unwrap_or_else(|e| panic!("known token `{token}` must resolve: {e}"))
            .unwrap_or_else(|| panic!("known token `{token}` must not be treated as unpinned"));

        // Assert
        assert_eq!(
            resolved.id(),
            token,
            "ingress_kind `{token}` resolved to adapter `{}`",
            resolved.id()
        );
    }
}

/// Fail closed on a value outside the vocabulary rather than falling back
/// to a default dialect. The error describes the value by length: an
/// unrecognized token is not known to be a protocol value.
#[test]
fn unknown_ingress_kind_errors_by_length_without_echoing_the_value() {
    // Act
    let err = match ingress_for_kind("KINDSENT-gemini") {
        Err(e) => e,
        Ok(resolved) => panic!(
            "unknown token must fail closed, resolved to `{:?}`",
            resolved.map(IngressAdapter::id)
        ),
    };

    // Assert
    assert_eq!(err, "unknown ingress_kind <unrecognized len=15>");
}

/// The empty value is the meta contract's "unpinned", NOT an unknown
/// token: it yields `Ok(None)` so the caller skips the individual fixture
/// with a reason, and is never silently defaulted to `anthropic`.
#[test]
fn empty_ingress_kind_is_unpinned_rather_than_an_error_or_a_default() {
    // Act
    let resolved = ingress_for_kind("").expect("empty is unpinned, not an error");

    // Assert
    assert!(
        resolved.is_none(),
        "empty ingress_kind must not resolve to any adapter"
    );
}

/// End-to-end on the empty case: a fixture that pins no ingress dialect
/// produces no canonical request, so the driver skips it.
#[test]
fn fixture_with_empty_ingress_kind_yields_no_canonical_request() {
    // Arrange
    let tmp = tempdir().unwrap();
    let unpinned = write_fixture_dir(tmp.path(), "unpinned", "", "claude-sonnet-4-5");
    let pinned = write_fixture_dir(tmp.path(), "pinned", "anthropic", "claude-sonnet-4-5");

    // Act
    let unpinned_result = parse_fixture_canonical(&unpinned).expect("empty is not an error");
    let pinned_result = parse_fixture_canonical(&pinned).expect("anthropic resolves");

    // Assert
    assert!(unpinned_result.is_none());
    assert!(
        pinned_result.is_some(),
        "control: a pinned fixture must produce a canonical request"
    );
}

/// A fixture carrying an out-of-vocabulary `ingress_kind` fails the
/// driver rather than being replayed through a guessed dialect, and the
/// failure does not echo the value.
#[test]
fn fixture_with_unknown_ingress_kind_fails_the_parse_without_echoing_the_value() {
    // Arrange
    let tmp = tempdir().unwrap();
    let fixture = write_fixture_dir(tmp.path(), "bogus", "KINDSENT-ingress", "claude-sonnet-4-5");

    // Act
    let err = parse_fixture_canonical(&fixture).expect_err("unknown kind must fail closed");

    // Assert
    assert!(err.contains("unknown ingress_kind"), "{err}");
    assert!(!err.contains("KINDSENT"), "value leaked: {err}");
}

// ---------------------------------------------------------------------------
// Bounded failure reporting
// ---------------------------------------------------------------------------

/// A realistic captured prompt: long, and carrying the kinds of content a
/// real corpus holds (third-party source, an address). Fake values, but
/// shaped like the ones that leaked.
fn long_sensitive_body() -> String {
    let mut s = String::from("export let count = 0; contact: nobody@example.invalid; ");
    while s.len() < 4096 {
        s.push_str("function handler(evt) { return evt.detail; } ");
    }
    s
}

/// The leak this closes: a body mismatch used to render both sides in
/// full, dumping an entire captured prompt into the test log. The summary
/// must stay small and must not carry the body text.
#[test]
fn body_diff_summary_omits_the_prompt_text_and_stays_bounded() {
    // Arrange
    let secret = long_sensitive_body();
    let actual = json!({"messages": [{"role": "user", "content": secret.clone()}]});
    let expected = json!({"messages": [{"role": "user", "content": "something else"}]});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies must report");

    // Assert
    assert!(
        !summary.contains("export let count"),
        "summary leaked prompt text: {summary}"
    );
    assert!(
        !summary.contains("nobody@example.invalid"),
        "summary leaked an address from the prompt: {summary}"
    );
    assert!(
        !summary.contains(&secret),
        "summary contained the whole captured body"
    );
    assert!(
        summary.len() < 512,
        "summary must stay bounded, got {} bytes: {summary}",
        summary.len()
    );
}

/// Positive control for the assertion above: the bound must not have been
/// achieved by reporting nothing useful. The path and the kind -- the
/// actual diagnostic -- survive in full.
#[test]
fn body_diff_summary_keeps_the_full_path_and_kind() {
    // Arrange
    let actual = json!({"messages": [{"role": "user", "content": long_sensitive_body()}]});
    let expected = json!({"messages": [{"role": "user", "content": "other"}]});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    assert!(
        summary.contains("messages[0].content"),
        "summary must keep the full divergence path: {summary}"
    );
    assert!(
        summary.contains("value mismatch"),
        "summary must keep the divergence kind: {summary}"
    );
    assert!(
        summary.contains("len="),
        "summary must characterize the value by size: {summary}"
    );
}

/// Identical bodies produce no summary at all -- the reporter must not
/// manufacture a failure, or every fixture would "fail" bounded.
#[test]
fn body_diff_returns_none_for_structurally_equal_bodies() {
    // Arrange
    let body = json!({"model": "m", "messages": [{"role": "user", "content": "x"}]});

    // Act + Assert
    assert!(bounded_body_diff(&body, &body.clone(), &[]).is_none());
}

/// A model name is an arbitrary identifier, so even a short one prints by
/// length only. The location and kind still name the diagnostic.
#[test]
fn body_diff_conceals_a_short_model_name_and_keeps_its_location() {
    // Arrange
    let actual = json!({"model": "mdl-sentinel-a"});
    let expected = json!({"model": "mdl-sentinel-bb"});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    assert!(
        !summary.contains("sentinel"),
        "a model name leaked: {summary}"
    );
    assert_eq!(
        summary,
        "1 divergence(s): value mismatch at model: actual=string(len=14), \
         expected=string(len=15)"
    );
}

/// A long identifier reports its length only, with no prefix, through the
/// summary and through a raw `Divergence`'s `Debug`, while `render_verbose`
/// (control) still renders the value in full, so the concealment follows
/// the bounded renderer and not the data.
#[test]
fn body_diff_and_debug_conceal_a_long_identifier_with_no_prefix() {
    // Arrange: the distinguishing lead is in the first characters, so any
    // prefix-style cap would echo it.
    let long_value = format!("LEADING-MARKER-{}", "y".repeat(200));
    let over = json!({"model": long_value});
    let other = json!({"model": "mdl-other"});

    // Act
    let summary = bounded_body_diff(&over, &other, &[]).expect("differing bodies report");
    let divergence = diff_all(&over, &other, &[]).remove(0);
    let debugged = format!("{divergence:?}");
    let verbose = divergence.render_verbose();

    // Assert
    assert!(
        summary.contains("value mismatch at model: actual=string(len=215)"),
        "location, kind and length survive: {summary}"
    );
    assert!(
        !summary.contains("LEADING-MARKER"),
        "a prefix leaked: {summary}"
    );
    assert!(
        debugged.contains("string(len=215)") && !debugged.contains("LEADING-MARKER"),
        "Debug must summarize the value, not print it: {debugged}"
    );
    assert!(
        debugged.len() < 200,
        "Debug must stay bounded on a large value ({} bytes): {debugged}",
        debugged.len()
    );
    assert!(
        verbose.contains(&long_value),
        "control: render_verbose is the full-value path and must print it"
    );
}

/// A large divergence set reports its true count while enumerating only
/// the leading few, so a body-wide misalignment cannot produce an
/// unbounded message.
#[test]
fn body_diff_caps_the_number_of_enumerated_divergences_but_reports_the_count() {
    // Arrange: 40 differing sibling keys.
    let mut a = serde_json::Map::new();
    let mut e = serde_json::Map::new();
    for i in 0..40 {
        a.insert(format!("k{i}"), json!(format!("actual-{i}")));
        e.insert(format!("k{i}"), json!(format!("expected-{i}")));
    }

    // Act
    let summary = bounded_body_diff(&Value::Object(a), &Value::Object(e), &[])
        .expect("differing bodies report");

    // Assert
    assert!(
        summary.contains("40 divergence(s)"),
        "true count must be reported: {summary}"
    );
    assert!(
        summary.contains("first 5 shown"),
        "the cap must be disclosed: {summary}"
    );
    assert!(summary.len() < 1024, "capped summary stayed bounded");
}

// ---------------------------------------------------------------------------
// System-turn lift skip
// ---------------------------------------------------------------------------

/// A fixture whose only divergences sit inside `messages[]` is the
/// system-turn lift's positional shift, which has no normalizer yet.
#[test]
fn divergences_confined_to_messages_are_recognized_as_the_lift() {
    // Arrange: a removed middle turn shifts every later index.
    let actual = json!({"model": "m", "messages": [{"role": "user", "content": "a"}]});
    let expected = json!({
        "model": "m",
        "messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "a"}],
    });

    // Act + Assert
    assert!(diverges_only_in_messages(&actual, &expected, &[]));
}

/// Paired control, and the load-bearing one: a divergence OUTSIDE
/// `messages[]` must NOT be classified as the lift, even when the fixture
/// is also lift-affected -- otherwise the skip would swallow real
/// regressions like the `model` alias rewrite.
#[test]
fn a_divergence_outside_messages_is_not_classified_as_the_lift() {
    // Arrange: same lift shift PLUS a model mismatch.
    let actual = json!({"model": "sonnet", "messages": [{"role": "user", "content": "a"}]});
    let expected = json!({
        "model": "claude-sonnet-4-5",
        "messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "a"}],
    });

    // Act + Assert
    assert!(
        !diverges_only_in_messages(&actual, &expected, &[]),
        "a non-messages divergence must keep the fixture failing"
    );
}

/// Structurally equal bodies are not "lift-affected" -- otherwise a
/// passing fixture would be reclassified as skipped.
#[test]
fn equal_bodies_are_not_classified_as_the_lift() {
    let body = json!({"messages": [{"role": "user", "content": "a"}]});
    assert!(!diverges_only_in_messages(&body, &body.clone(), &[]));
}

/// The skip reason must name the missing prerequisite, so the skip reads
/// as a blocked assertion rather than a pass.
#[test]
fn lift_skip_reason_names_the_missing_normalizer_and_the_count() {
    // Act
    let reason = system_turn_lift_skip_reason(7);

    // Assert
    assert!(reason.contains("normalizer"), "must name it: {reason}");
    assert!(
        reason.contains("system-turn lift"),
        "must name the transform"
    );
    assert!(reason.contains('7'), "must carry the count: {reason}");
}

/// The gap the first cap attempt had: truncating to a prefix still
/// disclosed the leading bytes of a prompt, which is exactly the system
/// preamble. A long prompt value must report LENGTH ONLY -- no prefix.
#[test]
fn body_diff_never_emits_a_prefix_of_a_long_prompt_value() {
    // Arrange: the distinguishing text sits in the first 48 chars, so a
    // prefix-style cap would have leaked it.
    let secret = format!("SECRET-PREAMBLE-DO-NOT-LOG {}", long_sensitive_body());
    let actual = json!({"messages": [{"role": "user", "content": secret}]});
    let expected = json!({"messages": [{"role": "user", "content": "x"}]});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    assert!(
        !summary.contains("SECRET-PREAMBLE"),
        "a prefix of the prompt leaked: {summary}"
    );
    assert!(
        summary.contains("messages[0].content: actual=string(len="),
        "the value must be described by length: {summary}"
    );
}

/// A SHORT prompt value is still content: length is never a reason to
/// print a value, so free-form text is concealed whatever its size.
#[test]
fn body_diff_elides_a_short_value_on_a_prompt_bearing_path() {
    // Arrange
    let actual = json!({"messages": [{"role": "user", "content": "hi bob@x.invalid"}]});
    let expected = json!({"messages": [{"role": "user", "content": "other"}]});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    assert!(
        !summary.contains("bob@x.invalid"),
        "a short prompt value still leaked: {summary}"
    );
    assert!(summary.contains("messages[0].content"), "path preserved");
}

/// The vocabulary fails CLOSED: a key it does not list at its position
/// (`note` under `metadata` here) carries unknown content, so neither its
/// value nor its name prints.
#[test]
fn body_diff_never_renders_container_contents() {
    // Arrange
    let actual = json!({"metadata": {"note": "sensitive-inner-value"}});
    let expected = json!({"metadata": {"other": 1}});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    assert!(
        !summary.contains("sensitive-inner-value"),
        "container contents leaked: {summary}"
    );
    assert!(
        !summary.contains("note") && !summary.contains("other"),
        "a custom key name leaked: {summary}"
    );
    assert!(
        summary.contains("2 divergence(s)") && summary.contains("key mismatch at metadata.<key>"),
        "both membership divergences keep their count, kind and location: {summary}"
    );
}

/// Numbers never print, and a bool prints only where the vocabulary lists
/// one: off it, a captured scalar reports its type only. Paired with the
/// top-level `stream` flag, which still renders, so the concealment follows
/// the position rather than the type.
#[test]
fn body_diff_conceals_numbers_and_unlisted_bools() {
    // Arrange
    let actual =
        json!({"metadata": {"account": 7_301_552_918_u64, "opted_in": true}, "stream": true});
    let expected =
        json!({"metadata": {"account": 4_406_118_273_u64, "opted_in": false}, "stream": false});

    // Act
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    for leaked in ["7301552918", "4406118273"] {
        assert!(!summary.contains(leaked), "`{leaked}` leaked: {summary}");
    }
    assert!(
        !summary.contains("account") && !summary.contains("opted_in"),
        "a custom key name leaked: {summary}"
    );
    assert!(
        summary.contains("metadata.<key>: actual=number, expected=number"),
        "the location and the scalar type survive: {summary}"
    );
    assert!(
        summary.contains("metadata.<key>: actual=bool, expected=bool"),
        "the location and the scalar type survive: {summary}"
    );
    assert!(
        summary.contains("actual=bool(true), expected=bool(false)"),
        "control: an allowlisted bool still renders: {summary}"
    );
}

/// The skip reason reports a real count, so it must come from the same
/// walk the classifier used rather than a recomputed guess.
#[test]
fn divergence_count_matches_the_number_of_reported_divergences() {
    // Arrange: three differing sibling keys.
    let actual = json!({"a": 1, "b": 2, "c": 3});
    let expected = json!({"a": 9, "b": 8, "c": 7});

    // Act
    let count = divergence_count(&actual, &expected, &[]);
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("differing bodies report");

    // Assert
    assert_eq!(count, 3);
    assert!(
        summary.contains("3 divergence(s)"),
        "the reported count must agree with divergence_count: {summary}"
    );
}

/// An ignored path must not inflate the count the skip reason quotes.
#[test]
fn divergence_count_honors_ignore_paths() {
    // Arrange
    let actual = json!({"a": 1, "stream": true});
    let expected = json!({"a": 9, "stream": false});

    // Act + Assert
    assert_eq!(divergence_count(&actual, &expected, &["stream"]), 1);
    assert_eq!(divergence_count(&actual, &expected, &[]), 2);
}
