use std::fs;

use serde_json::{Value, json};
use tempfile::tempdir;

use crate::common::replay::{
    conservation::{
        BaselineEntry, BaselineError, ConservationRun, CorpusSlice, ExceptionHits, GatedLanes,
        LaneSummary, TRANSLATION_BASELINE_FILE, UNPINNED_INGRESS_LABEL, Verdict, adjudicate,
        parse_translation_baseline, read_translation_baseline, read_translation_baseline_at,
        resolve_gated_lanes, resolve_gated_lanes_at, unexercised_exception_failures,
    },
    gated_lanes::GatedLaneError,
    harness::{CorpusCounts, DiagnosticOutcome},
    json_diff::diff_all,
    lane::{LaneClass, MCP_TOOL_RENAME_ID, in_band_system_turns, system_turns_were_lifted},
    loader::{FIXTURE_SCHEMA_VERSION, Fixture, FixtureClient, FixtureMeta, NameForm},
};

// ---------- synthetic fixtures (never captured content) ----------

/// The outgoing-header shape of a capture that egressed on routectl's
/// own OAuth credential, as it survives the fixture scrub: the `Bearer`
/// scheme stays, the token does not. What
/// `oauth-sampling-stripped`'s fixture gate reads.
fn bearer_outgoing_headers() -> Vec<(String, String)> {
    vec![
        ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ("authorization".to_string(), "Bearer [REDACTED]".to_string()),
    ]
}

/// The outgoing-header shape of an api-key egress: no `authorization`
/// at all, so the OAuth-only sampling strip could not have run.
fn api_key_outgoing_headers() -> Vec<(String, String)> {
    vec![
        ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ("x-api-key".to_string(), "[REDACTED]".to_string()),
    ]
}

/// A fixture pair built from SYNTHESIZED bodies. Realism comes from
/// the SHAPE -- key names, turn structure, value types -- never from
/// copied capture content: a captured body carries the operator's real
/// prompts and belongs in no source file.
fn fixture(
    name: &str,
    provider_kind: &str,
    ingress_kind: &str,
    ingress: Value,
    outgoing: Value,
) -> Fixture {
    Fixture {
        name: name.to_string(),
        position: None,
        name_form: NameForm::DriverLeaf,
        ingress_request: ingress,
        ingress_request_headers: Vec::new(),
        outgoing_request: outgoing,
        outgoing_request_headers: Vec::new(),
        upstream_response_bytes: Vec::new(),
        upstream_response_headers: Vec::new(),
        egress_response_bytes: Vec::new(),
        egress_response_headers: Vec::new(),
        meta: FixtureMeta {
            schema_version: FIXTURE_SCHEMA_VERSION,
            provider_kind: provider_kind.to_string(),
            lane: String::new(),
            ingress_kind: ingress_kind.to_string(),
            case_id: name.to_string(),
            config_sha: String::new(),
            wire_pattern: String::new(),
            config_variant: String::new(),
            client_config_sha: String::new(),
            client: FixtureClient::default(),
            stream: false,
            model: None,
            routectl_version: None,
        },
    }
}

/// A body carrying every matcher-visible transform plus both
/// length-changing ones, except the dropped `disabled` thinking config:
/// the thinking clamp is gated on an ACTIVE wire thinking type, which a
/// body whose wire lost its `thinking` key cannot carry, so that shape
/// lives in [`disabled_thinking_dropped`] and [`every_transform_corpus`]
/// pairs the two.
///
/// It is a COMPOSITE of the two credential surfaces rather than a
/// portrait of either: the rewritten `temperature` is the thinking clamp
/// (non-cloak) while the dropped `top_p` is the OAuth seat strip
/// (cloak), and no single real request produces both. That is
/// deliberate -- this fixture exists to reach every entry in one walk,
/// which is what makes the zero-match rule's own tests falsifiable.
///
/// Its outgoing headers carry the `Bearer` scheme, which is what makes
/// `oauth-sampling-stripped` and `mcp-tool-name-prefixed` eligible:
/// both entries' fixture gate reads the captured outgoing credential,
/// and an api-key capture would (correctly) leave the dropped `top_p`
/// and the prefixed tool name unexplained.
fn all_transforms(name: &str) -> Fixture {
    let ingress = json!({
        "model": "claude-opus-4-8[1m]",
        "max_tokens": 1024,
        "temperature": 0.2,
        "top_p": 0.9,
        "thinking": {"type": "adaptive"},
        "tools": [{"name": "Read"}],
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: cc_version=1.2.3;"},
            {"type": "text", "text": "identity line"},
        ],
        "messages": [
            {"role": "system", "content": "lifted out of the array"},
            {"role": "user", "content": "first turn"},
            {"role": "assistant", "content": "second turn"},
        ],
    });
    let outgoing = json!({
        "model": "claude-opus-4-8",
        "max_tokens": 1024,
        "temperature": 1.0,
        "thinking": {"type": "adaptive"},
        "cache_control": {"type": "ephemeral", "ttl": "5m"},
        "tools": [{"name": "mcp__Read"}],
        "system": [
            {
                "type": "text",
                "text": "identity line",
                "cache_control": {"type": "ephemeral", "ttl": "5m"},
            },
        ],
        "messages": [
            {"role": "user", "content": "first turn"},
            {"role": "assistant", "content": "second turn"},
        ],
    });
    Fixture {
        outgoing_request_headers: bearer_outgoing_headers(),
        ..fixture(name, "anthropic", "anthropic", ingress, outgoing)
    }
}

/// A `disabled` thinking config the wire dropped, and nothing else.
fn disabled_thinking_dropped(name: &str) -> Fixture {
    fixture(
        name,
        "anthropic",
        "anthropic",
        json!({
            "model": "m",
            "thinking": {"type": "disabled"},
            "messages": [{"role": "user", "content": "one"}],
        }),
        json!({"model": "m", "messages": [{"role": "user", "content": "one"}]}),
    )
}

/// The smallest corpus that exercises every exception on the lane.
fn every_transform_corpus(name: &str) -> Vec<Fixture> {
    vec![
        all_transforms(name),
        disabled_thinking_dropped(&format!("{name}-thinking-dropped")),
    ]
}

fn slice(fixtures: &[Fixture]) -> CorpusSlice<'_> {
    CorpusSlice {
        label: "synthetic",
        fixtures,
        unloadable: 0,
        gateable: false,
    }
}

fn run(fixtures: &[Fixture]) -> ConservationRun {
    adjudicate(&[slice(fixtures)], &GatedLanes::None, &[])
}

fn hits(run: &ConservationRun, id: &str) -> usize {
    run.exception_hits
        .iter()
        .find(|h| h.id == id)
        .unwrap_or_else(|| panic!("no exception `{id}`"))
        .hits
}

// ---------- fidelity lane, both directions ----------

#[test]
fn a_fidelity_lane_passes_when_every_divergence_is_explained_and_fails_when_one_is_not() {
    // POSITIVE CONTROL FIRST: the explained pair really does pass, so
    // the failure below is caused by the added divergence and not by
    // the fixture shape being unadjudicable.
    let clean = every_transform_corpus("explained");

    let passing = run(&clean);

    assert_eq!(passing.verdict(), Verdict::Pass, "{:?}", passing.failures);
    assert_eq!(passing.lanes[0].unexplained, 0);
    assert_eq!(passing.lanes[0].asserted, 2);

    // Same fixture with ONE unexplainable change: the wire dropped
    // half the token budget, which no exception claims.
    let mut lossy = all_transforms("unexplained");
    lossy.outgoing_request["max_tokens"] = json!(512);
    let mut corpus = every_transform_corpus("explained");
    corpus.push(lossy);

    let failing = run(&corpus);

    assert_eq!(failing.verdict(), Verdict::Fail);
    assert_eq!(failing.lanes[0].unexplained, 1);
    assert_eq!(failing.lanes[0].failed, 1);
    assert!(
        failing.failures.iter().any(|f| f.contains("max_tokens")),
        "the failure must name the divergence path: {:?}",
        failing.failures,
    );
}

/// The failure text names paths and kinds and echoes no prompt-bearing
/// value. A membership divergence on `messages` renders the whole
/// subtree through `Divergence::render_verbose`, which is exactly what
/// this harness must never print.
#[test]
fn failure_text_reports_paths_and_kinds_without_echoing_content() {
    let secret = "synthetic-prose-that-must-not-be-echoed";
    let mut lossy = all_transforms("content-bearing");
    lossy.ingress_request["messages"][1]["content"] = json!(secret);
    let corpus = vec![lossy];

    let failing = run(&corpus);

    assert_eq!(failing.verdict(), Verdict::Fail, "the pair must diverge");
    let text = failing.failures.join(" ");
    assert!(
        text.contains("messages[0].content"),
        "the path is the diagnostic and must survive: {text}",
    );
    assert!(
        !text.contains(secret),
        "value leaked into failure text: {text}"
    );
}

/// Custom keys, path punctuation, control characters, tool input and
/// numbers in an unexplained divergence: the failure text, and the panic a
/// failing private run ends in, carry the count, kind and a location built
/// from recognized keys only. No captured name or value reaches either.
#[test]
fn failure_text_conceals_custom_keys_and_values_and_keeps_the_location() {
    let esc_key = "\u{1b}]0;KEYSENT-esc\u{7}\r";
    let ingress = json!({
        "model": "m",
        "metadata": {"KEYSENT-acct": 7_301_552_918_u64},
        "messages[0].role": "user",
        esc_key: "VALSENT-esc",
        "messages": [{"role": "user", "content": [
            {"type": "tool_use", "id": "VALSENT-id", "input": {"KEYSENT-arg": "VALSENT-arg"}},
        ]}],
    });
    let mut outgoing = ingress.clone();
    outgoing["metadata"]["KEYSENT-acct"] = json!(7_301_552_919_u64);
    outgoing["messages[0].role"] = json!("assistant");
    outgoing[esc_key] = json!("VALSENT-esc-2");
    outgoing["messages"][0]["content"][0]["input"]["KEYSENT-arg"] = json!("VALSENT-arg-2");
    let corpus = vec![fixture(
        "hostile",
        "anthropic",
        "anthropic",
        ingress,
        outgoing,
    )];

    let failing = run(&corpus);

    assert_eq!(failing.verdict(), Verdict::Fail, "the pair must diverge");
    assert_eq!(failing.lanes[0].unexplained, 4, "{:?}", failing.failures);
    let text = failing.failures.join(" ");
    let counts = CorpusCounts {
        loaded: 1,
        asserted: 1,
        failed: 1,
        ..CorpusCounts::default()
    };
    let outcome = DiagnosticOutcome::classify(counts, failing.failures.clone());
    let panic_text = std::panic::catch_unwind(|| outcome.conclude("conservation_private"))
        .expect_err("a DIFFERENCE outcome panics")
        .downcast_ref::<String>()
        .cloned()
        .expect("the panic payload is the formatted report");
    for rendering in [&text, &panic_text] {
        for needle in [
            "KEYSENT",
            "VALSENT",
            "7301552",
            "\u{1b}",
            "\u{7}",
            "\r",
            "\"user\"",
            "\"assistant\"",
            "messages[0].role",
        ] {
            assert!(
                !rendering.contains(needle),
                "`{}` leaked: {rendering:?}",
                needle.escape_default()
            );
        }
        assert!(
            rendering.contains(
                "4 unexplained: Changed at <key>; Changed at messages[0].content[0].input.<key>; \
                 Changed at <key>; Changed at metadata.<key>"
            ),
            "count, kind and location survive: {rendering:?}"
        );
    }
}

/// Two distinct custom keys render alike in failure text but stay two
/// unexplained divergences, and a baseline entry for ONE of them excuses
/// that one only: adjudication keys on the raw path, never on its
/// rendering.
#[test]
fn distinct_custom_keys_stay_distinct_in_counts_and_baseline_matching() {
    let corpus = vec![translation_fixture(
        "two-custom-keys",
        json!({"model": "m", "max_tokens": 16, "KEYSENT-one": 1, "KEYSENT-two": 2}),
    )];
    let entry = |path: &str| BaselineEntry {
        ingress: "anthropic".to_string(),
        egress: "gemini".to_string(),
        path: path.to_string(),
    };

    let unbaselined = adjudicate(&[slice(&corpus)], &GatedLanes::None, &[]);
    let one_baselined = adjudicate(
        &[slice(&corpus)],
        &GatedLanes::None,
        &[entry("KEYSENT-one")],
    );

    assert_eq!(unbaselined.lanes[0].unexplained, 2);
    assert_eq!(unbaselined.lanes[0].report_only, 0);
    let text = unbaselined.failures.join(" ");
    assert!(
        text.contains("2 unexplained: Added at <key>; Added at <key>"),
        "{text}"
    );
    assert!(!text.contains("KEYSENT"), "{text}");
    assert_eq!(one_baselined.lanes[0].unexplained, 2);
    assert_eq!(one_baselined.lanes[0].report_only, 1);
    let text = one_baselined.failures.join(" ");
    assert!(text.contains("1 unexplained: Added at <key>"), "{text}");
    assert!(!text.contains("KEYSENT"), "{text}");
}

// ---------- the per-fixture eligibility gate ----------

/// The credential gate on `oauth-sampling-stripped`, both directions
/// over the SAME body.
///
/// The production strip runs only for routectl's own OAuth-bearer
/// credential, so an api-key capture that lost `temperature` lost it to
/// something else and the divergence must survive adjudication. The
/// Bearer control is what proves the rejection is the gate firing and
/// not the body being unexplainable.
#[test]
fn the_sampling_strip_is_eligible_only_for_a_bearer_credential_capture() {
    let ingress = json!({
        "model": "m",
        "temperature": 0.2,
        "messages": [{"role": "user", "content": "one"}],
    });
    let outgoing = json!({"model": "m", "messages": [{"role": "user", "content": "one"}]});
    let on_api_key = Fixture {
        outgoing_request_headers: api_key_outgoing_headers(),
        ..fixture(
            "api-key-egress",
            "anthropic",
            "anthropic",
            ingress,
            outgoing,
        )
    };

    let api_key_run = run(std::slice::from_ref(&on_api_key));

    assert_eq!(
        api_key_run.lanes[0].unexplained, 1,
        "an api-key capture cannot have run the OAuth-only strip: {:?}",
        api_key_run.failures,
    );
    assert!(
        api_key_run
            .failures
            .iter()
            .any(|f| f.contains("temperature")),
        "got: {:?}",
        api_key_run.failures,
    );
    assert_eq!(hits(&api_key_run, "oauth-sampling-stripped"), 0);

    // POSITIVE CONTROL: the same bodies behind a Bearer credential ARE
    // explained, so the assertion above is the gate and not the shape.
    let on_bearer = Fixture {
        name: "bearer-egress".to_string(),
        outgoing_request_headers: bearer_outgoing_headers(),
        ..on_api_key
    };

    let bearer_run = run(&[on_bearer]);

    assert_eq!(
        bearer_run.lanes[0].unexplained, 0,
        "{:?}",
        bearer_run.failures
    );
    assert_eq!(hits(&bearer_run, "oauth-sampling-stripped"), 1);
}

/// The `Bearer` scheme is matched case-insensitively (RFC 7235) and a
/// value that merely CONTAINS the word is not a bearer credential.
#[test]
fn the_credential_gate_reads_the_scheme_rather_than_the_whole_value() {
    let ingress = json!({"model": "m", "top_p": 0.9});
    let outgoing = json!({"model": "m"});
    let with_authorization = |value: &str| Fixture {
        outgoing_request_headers: vec![("Authorization".to_string(), value.to_string())],
        ..fixture(
            "cased",
            "anthropic",
            "anthropic",
            ingress.clone(),
            outgoing.clone(),
        )
    };

    // Header name and scheme both off-case: still a bearer credential.
    let cased = run(&[with_authorization("bEaReR [REDACTED]")]);
    assert_eq!(cased.lanes[0].unexplained, 0, "{:?}", cased.failures);

    // A different scheme whose value happens to mention the word.
    let basic = run(&[with_authorization("Basic bearer-looking-value")]);
    assert_eq!(basic.lanes[0].unexplained, 1, "{:?}", basic.failures);
}

/// The cardinality bound on `auto-cache-breakpoint-injected`: placement
/// writes at most a front marker plus the top-level one, so a third
/// same-shaped addition on ONE fixture stays unexplained.
#[test]
fn the_cache_entry_explains_at_most_two_markers_per_fixture() {
    let ingress = json!({"model": "m", "system": [{"type": "text", "text": "s"}]});
    let marker = json!({"type": "ephemeral", "ttl": "5m"});
    let two = fixture(
        "two-markers",
        "anthropic",
        "anthropic",
        ingress,
        json!({
            "model": "m",
            "cache_control": marker,
            "system": [{"type": "text", "text": "s", "cache_control": marker}],
        }),
    );

    // POSITIVE CONTROL: the two production slots are both explained.
    let within_bound = run(&[two]);

    assert_eq!(
        within_bound.lanes[0].unexplained, 0,
        "{:?}",
        within_bound.failures
    );
    assert_eq!(hits(&within_bound, "auto-cache-breakpoint-injected"), 2);

    let three = fixture(
        "three-markers",
        "anthropic",
        "anthropic",
        json!({
            "model": "m",
            "system": [
                {"type": "text", "text": "s"},
                {"type": "text", "text": "t"},
            ],
        }),
        json!({
            "model": "m",
            "cache_control": marker,
            "system": [
                {"type": "text", "text": "s", "cache_control": marker},
                {"type": "text", "text": "t", "cache_control": marker},
            ],
        }),
    );

    let over_bound = run(&[three]);

    assert!(
        over_bound.lanes[0].unexplained > 0,
        "a third marker exceeds what placement can emit: {:?}",
        over_bound.failures,
    );
    assert_eq!(
        hits(&over_bound, "auto-cache-breakpoint-injected"),
        2,
        "a match past the bound must not inflate the entry's hit count",
    );
}

// ---------- the mcp tool-name rename ----------

/// A tool-using pair: `tools[]` declarations plus the resent `tool_use`
/// that references one of them, with the wire names supplied by the
/// caller so a control can tamper with exactly one of them.
fn tool_pair(
    name: &str,
    ingress_names: &[&str],
    wire_names: &[&str],
    resent: (&str, &str),
) -> Fixture {
    let tools = |names: &[&str]| {
        names
            .iter()
            .map(|n| json!({"name": n, "input_schema": {"type": "object"}}))
            .collect::<Vec<_>>()
    };
    let body = |names: &[&str], used: &str| {
        json!({
            "model": "m",
            "max_tokens": 1024,
            "tools": tools(names),
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "go"}]},
                {
                    "role": "assistant",
                    "content": [{"type": "tool_use", "id": "tu_1", "name": used, "input": {}}],
                },
            ],
        })
    };
    Fixture {
        outgoing_request_headers: bearer_outgoing_headers(),
        ..fixture(
            name,
            "anthropic",
            "anthropic",
            body(ingress_names, resent.0),
            body(wire_names, resent.1),
        )
    }
}

/// CONTROL 7: the credential gate on the tool-rename entry. The
/// production rewrite is the OAuth cloak's, so an api-key capture
/// carrying the SAME divergences must leave every one of them
/// unexplained.
#[test]
fn the_tool_rename_is_eligible_only_for_a_bearer_credential_capture() {
    let on_bearer = tool_pair(
        "bearer-tools",
        &["Read", "Write"],
        &["mcp__Read", "mcp__Write"],
        ("Read", "mcp__Read"),
    );

    // POSITIVE CONTROL: behind a Bearer credential the three name
    // divergences (two declarations plus the resent tool_use) are
    // explained, so the api-key rejection below is the gate and not
    // the body being unexplainable.
    let bearer_run = run(std::slice::from_ref(&on_bearer));

    assert_eq!(
        bearer_run.lanes[0].unexplained, 0,
        "{:?}",
        bearer_run.failures
    );
    assert_eq!(hits(&bearer_run, MCP_TOOL_RENAME_ID), 3);

    let on_api_key = Fixture {
        name: "api-key-tools".to_string(),
        outgoing_request_headers: api_key_outgoing_headers(),
        ..on_bearer
    };

    let api_key_run = run(&[on_api_key]);

    assert_eq!(
        api_key_run.lanes[0].unexplained, 3,
        "an api-key capture cannot have run the cloak-lane rewrite: {:?}",
        api_key_run.failures,
    );
    assert_eq!(hits(&api_key_run, MCP_TOOL_RENAME_ID), 0);
}

/// CONTROLS 2-5: a tampered wire name still FAILS, one shape per
/// assertion. Each forgery satisfies `starts_with("mcp__")` -- which is
/// exactly why the value constraint is the canonical relation instead.
#[test]
fn a_tampered_tool_name_still_fails_however_it_starts_with_the_prefix() {
    // POSITIVE CONTROL: the untampered pair adjudicates clean, so each
    // failure below is attributable to the one name that was changed.
    let clean = tool_pair(
        "untampered",
        &["Read", "mcp_x", "mcp__Write"],
        &["mcp__Read", "mcp__x", "mcp__Write"],
        ("Read", "mcp__Read"),
    );
    let clean_run = run(&[clean]);
    assert_eq!(
        clean_run.lanes[0].unexplained, 0,
        "{:?}",
        clean_run.failures
    );

    for (label, ingress, wire) in [
        // CONTROL 2: `mcp__` plus a DIFFERENT tool's name. The
        // substituted name is one the fixture does not DECLARE, so the
        // verdict is attributable to the value constraint alone -- a
        // substitution onto a declared sibling's name would ALSO
        // collapse identity and the injectivity check would answer
        // first.
        (
            "cross-tool substitution",
            ["Read", "mcp_x", "mcp__Write"],
            ["mcp__Bash", "mcp__x", "mcp__Write"],
        ),
        // CONTROL 3: a truncated name.
        (
            "truncation",
            ["Read", "mcp_x", "mcp__Write"],
            ["mcp__Rea", "mcp__x", "mcp__Write"],
        ),
        // CONTROL 4: the doubling done wrong.
        (
            "single-underscore result",
            ["Read", "mcp_x", "mcp__Write"],
            ["mcp__Read", "mcp__mcp_x", "mcp__Write"],
        ),
        // CONTROL 5: a name the producer would leave ALONE appearing
        // CHANGED.
        (
            "already-prefixed name rewritten",
            ["Read", "mcp_x", "mcp__Write"],
            ["mcp__Read", "mcp__x", "mcp__Written"],
        ),
    ] {
        let tampered = tool_pair(label, &ingress, &wire, ("Read", "mcp__Read"));

        let tampered_run = run(&[tampered]);

        assert_eq!(
            tampered_run.lanes[0].unexplained, 1,
            "{label} must stay a finding: {:?}",
            tampered_run.failures,
        );
        assert!(
            tampered_run.failures.iter().any(|f| f
                .starts_with(&format!("fixture `<fixture len={}>`", label.len()))
                && f.contains("no exception explains these")),
            "{label} must fail as an unexplained DIVERGENCE, so the verdict is the value \
             constraint rather than the fixture-level identity check: {:?}",
            tampered_run.failures,
        );
        assert_eq!(tampered_run.verdict(), Verdict::Fail, "{label}");
    }
}

/// CONTROL 6: a divergence on a path OUTSIDE the five producer shapes
/// still fails -- including a `.name` nested deeper than the producer
/// walks, and one inside the caller-authored `input_schema` subtree.
///
/// Each case carries the EXACT canonical relation and the exact
/// `Changed` kind, so the only thing standing between it and being
/// excused is the path predicate.
#[test]
fn a_canonically_renamed_name_outside_the_producer_paths_still_fails() {
    // The one caller-controlled subtree a forged path could come from;
    // a namespace container's NESTED tools[], which is the ingress-side
    // unwrap defect that must stay findable; and a top-level `name`.
    let off_path_sites: [fn(&mut Value, &str); 3] = [
        |body, name| body["tools"][0]["input_schema"]["properties"]["name"] = json!(name),
        |body, name| body["tools"][0]["tools"] = json!([{"name": name}]),
        |body, name| body["name"] = json!(name),
    ];

    for site in off_path_sites {
        let mut off_path = tool_pair("off-path", &["Read"], &["mcp__Read"], ("Read", "mcp__Read"));
        site(&mut off_path.ingress_request, "Read");
        site(&mut off_path.outgoing_request, "mcp__Read");

        let off_path_run = run(&[off_path]);

        assert_eq!(
            off_path_run.lanes[0].unexplained, 1,
            "a canonical rename off the producer's walk must stay a finding: {:?}",
            off_path_run.failures,
        );
        assert_eq!(off_path_run.verdict(), Verdict::Fail);
    }
}

/// CONTROL 8: a COLLISION fails on the fixture-level injectivity check
/// even though every individual divergence is prefix-valid.
#[test]
fn a_collision_fails_on_injectivity_though_every_divergence_is_prefix_valid() {
    let collided = tool_pair(
        "collision__drv__cfg",
        &["x", "mcp_x"],
        &["mcp__x", "mcp__x"],
        ("x", "mcp__x"),
    );

    let collision_run = run(&[collided]);

    // The divergence set alone is CLEAN -- both renames are exactly
    // what the producer would write for their own ingress name -- which
    // is the whole reason the check cannot live in the matcher.
    assert_eq!(
        collision_run.lanes[0].unexplained, 0,
        "each individual rename is prefix-valid: {:?}",
        collision_run.failures,
    );
    assert_eq!(collision_run.verdict(), Verdict::Fail);
    assert_eq!(collision_run.lanes[0].failed, 1);
    assert!(
        collision_run
            .failures
            .iter()
            .any(|f| f.contains("collision__drv__cfg") && f.contains("tool identity collapsed")),
        "the failure must name the fixture and the collision class: {:?}",
        collision_run.failures,
    );
    assert!(
        !collision_run
            .failures
            .iter()
            .any(|f| f.contains("mcp__x") || f.contains("mcp_x") || f.contains("[\"x\"")),
        "a captured tool name must not reach the failure text: {:?}",
        collision_run.failures,
    );
}

/// CONTROL 9: a `tools[]` array shorter on the wire than on ingress
/// fails on cardinality. The rename is prefix-only and changes no
/// length, so a lost declaration is wire loss.
#[test]
fn a_tools_array_shorter_on_the_wire_fails_on_cardinality() {
    let mut truncated = tool_pair(
        "dropped-declaration__drv__cfg",
        &["Read", "Write"],
        &["mcp__Read", "mcp__Write"],
        ("Read", "mcp__Read"),
    );
    truncated.outgoing_request["tools"] =
        json!([{"name": "mcp__Read", "input_schema": {"type": "object"}}]);

    let truncated_run = run(&[truncated]);

    assert_eq!(truncated_run.verdict(), Verdict::Fail);
    assert!(
        truncated_run
            .failures
            .iter()
            .any(|f| f.contains("dropped-declaration__drv__cfg")),
        "got: {:?}",
        truncated_run.failures,
    );
    assert!(
        truncated_run
            .failures
            .iter()
            .any(|f| f.contains("2 name(s) on ingress and 1 on the wire")),
        "the cardinality verdict must be reported alongside the lost element: {:?}",
        truncated_run.failures,
    );
}

/// The injectivity check is owed only where this entry EXPLAINED
/// something. A fixture whose tool names never diverge carries no claim
/// about them, so a duplicate declaration it happens to hold on both
/// sides is not this check's business.
#[test]
fn the_identity_check_is_not_owed_on_a_fixture_the_entry_did_not_explain() {
    let unrenamed = tool_pair(
        "no-rename",
        &["mcp__x", "mcp__x"],
        &["mcp__x", "mcp__x"],
        ("mcp__x", "mcp__x"),
    );

    let unrenamed_run = run(&[unrenamed]);

    assert_eq!(hits(&unrenamed_run, MCP_TOOL_RENAME_ID), 0);
    assert_eq!(
        unrenamed_run.lanes[0].failed, 0,
        "no rename was explained, so no identity claim is owed: {:?}",
        unrenamed_run.failures,
    );
}

// ---------- normalize before diff ----------

#[test]
fn the_normalizer_runs_before_the_diff_so_a_middle_removal_reconciles() {
    let f = all_transforms("normalized");

    // POSITIVE CONTROL: diffed RAW, the leading removal shifts every
    // later element and the pair does not reconcile.
    let raw = diff_all(&f.outgoing_request, &f.ingress_request, &[]);
    let raw_messages = raw
        .iter()
        .filter(|d| d.path().starts_with("messages"))
        .count();
    assert!(
        raw_messages > 0,
        "raw diff must show the positional misalignment the normalizer removes",
    );

    let normalized = run(&[f]);

    assert_eq!(normalized.lanes[0].normalized, 1);
    assert_eq!(
        normalized.lanes[0].unexplained, 0,
        "normalizing the ingress side first must realign messages[]: {:?}",
        normalized.failures,
    );
    assert!(hits(&normalized, "system-turn-lift") > 0);
}

// ---------- the system-turn rewrite fires only on an actual lift ----------

/// A pair whose only interesting property is its `messages[]` shape.
/// Everything else is conserved, so any divergence the walk reports is
/// attributable to the system turns.
fn system_turn_pair(name: &str, ingress: Value, outgoing: Value) -> Fixture {
    fixture(
        name,
        "anthropic",
        "anthropic",
        json!({"model": "m", "max_tokens": 1024, "messages": ingress}),
        json!({"model": "m", "max_tokens": 1024, "messages": outgoing}),
    )
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

fn system(text: &str) -> Value {
    json!({"role": "system", "content": text})
}

fn assistant(text: &str) -> Value {
    json!({"role": "assistant", "content": text})
}

/// CONTROL 1: the pair that DID experience the lift -- ingress leads
/// with system turns, the wire carries only the later one -- still
/// normalizes, realigns, and counts its hit.
#[test]
fn a_lifted_pair_is_normalized_and_realigns() {
    let lifted = system_turn_pair(
        "lifted",
        json!([
            system("lifted out of the array"),
            system("also lifted"),
            user("one"),
            system("stays in place"),
            assistant("two"),
            user("three"),
        ]),
        json!([
            user("one"),
            system("stays in place"),
            assistant("two"),
            user("three"),
        ]),
    );

    // POSITIVE CONTROL: diffed RAW the removal shifts every later
    // element, so the clean verdict below is the rewrite working and
    // not a pair that was already aligned.
    let raw = diff_all(&lifted.outgoing_request, &lifted.ingress_request, &[]);
    assert!(
        raw.iter().any(|d| d.path().starts_with("messages")),
        "got: {raw:?}",
    );

    let lifted_run = run(&[lifted]);

    assert_eq!(lifted_run.lanes[0].normalized, 1);
    assert_eq!(
        lifted_run.lanes[0].unexplained, 0,
        "a real lift must realign: {:?}",
        lifted_run.failures,
    );
    assert_eq!(lifted_run.lanes[0].failed, 0, "{:?}", lifted_run.failures);
    assert_eq!(
        hits(&lifted_run, "system-turn-lift"),
        1,
        "where the lift fires the hit counting is unchanged: one rewritten body",
    );
}

/// CONTROL 2: the in-place pair -- equal NONZERO counts, the turns rode
/// the wire in place. The rewrite must not fire, because removing
/// them from the ingress side would manufacture a misalignment the wire
/// never carried.
#[test]
fn a_preserved_pair_is_not_normalized_and_adjudicates_clean() {
    let messages = json!([user("one"), system("rode the wire"), assistant("two")]);
    let preserved = system_turn_pair("preserved", messages.clone(), messages);

    let preserved_run = run(&[preserved]);

    assert_eq!(
        preserved_run.lanes[0].normalized, 0,
        "no lift occurred, so no body may be rewritten",
    );
    assert_eq!(
        hits(&preserved_run, "system-turn-lift"),
        0,
        "an entry that did not fire must not be credited with a hit",
    );
    assert_eq!(
        preserved_run.lanes[0].unexplained, 0,
        "the turns are conserved, so the pair adjudicates clean: {:?}",
        preserved_run.failures,
    );
    assert_eq!(
        preserved_run.lanes[0].failed, 0,
        "{:?}",
        preserved_run.failures,
    );
}

/// CONTROL 3: losing a LATER turn is not a lift. The production lift
/// takes exactly the leading run, so a later turn that is gone went
/// somewhere else and must stay a finding -- this is what keeps the
/// thinking-drop class visible instead of absorbed.
#[test]
fn a_partial_loss_pair_is_not_normalized_and_fails() {
    let partial = system_turn_pair(
        "partial-loss__drv__cfg",
        json!([
            user("one"),
            system("survives"),
            assistant("two"),
            system("vanishes"),
            user("three"),
        ]),
        json!([
            user("one"),
            system("survives"),
            assistant("two"),
            user("three"),
        ]),
    );

    let partial_run = run(&[partial]);

    assert_eq!(
        partial_run.lanes[0].normalized, 0,
        "a partial loss must not be absorbed by the lift rewrite",
    );
    assert_eq!(hits(&partial_run, "system-turn-lift"), 0);
    assert!(
        partial_run.lanes[0].unexplained > 0,
        "the lost turn must stay a finding: {:?}",
        partial_run.failures,
    );
    assert_eq!(partial_run.lanes[0].failed, 1);
    assert!(
        partial_run
            .failures
            .iter()
            .any(|f| f.contains("partial-loss__drv__cfg") && f.contains("messages")),
        "the failure must name the fixture and the subtree: {:?}",
        partial_run.failures,
    );
}

/// CONTROL 4: the guard that makes the three above mean something. On a
/// pair that DOES evidence a lift, a divergence OUTSIDE the system turns
/// still fails -- so the conditional rewrite cannot be satisfied by one
/// that excuses whatever it is handed.
#[test]
fn a_divergence_outside_the_system_turns_still_fails_on_a_lifted_pair() {
    let mut lossy = system_turn_pair(
        "lifted-and-lossy",
        json!([system("lifted"), user("one"), assistant("two")]),
        json!([user("one"), assistant("two")]),
    );
    lossy.outgoing_request["max_tokens"] = json!(512);

    let lossy_run = run(&[lossy]);

    assert_eq!(
        lossy_run.lanes[0].normalized, 1,
        "the lift did occur here, so the rewrite fires",
    );
    assert_eq!(
        lossy_run.lanes[0].unexplained, 1,
        "the halved token budget is nobody's transform: {:?}",
        lossy_run.failures,
    );
    assert_eq!(lossy_run.lanes[0].failed, 1);
    assert!(
        lossy_run.failures.iter().any(|f| f.contains("max_tokens")),
        "got: {:?}",
        lossy_run.failures,
    );
}

/// The counts the gate reads, over the shapes it distinguishes,
/// asserted directly on the predicate rather than through a walk.
#[test]
fn the_lift_gate_reads_both_sides_and_treats_other_loss_as_no_lift() {
    let leading = json!({"messages": [system("s"), user("one"), assistant("two")]});
    let two_turns = json!({"messages": [system("a"), user("one"), system("b")]});
    let no_turns = json!({"messages": [user("one"), assistant("two")]});
    let later_kept = json!({"messages": [user("one"), system("b")]});
    let one_turn = json!({"messages": [system("a"), user("one")]});
    let no_array = json!({"model": "m"});

    assert_eq!(in_band_system_turns(&leading), 1);
    assert_eq!(in_band_system_turns(&two_turns), 2);
    assert_eq!(in_band_system_turns(&no_turns), 0);
    assert_eq!(in_band_system_turns(&no_array), 0);

    assert!(
        system_turns_were_lifted(&leading, &no_turns),
        "a leading turn gone from a wire with none is the lift",
    );
    assert!(
        system_turns_were_lifted(&two_turns, &later_kept),
        "the leading turn gone and the later one kept is the lift",
    );
    assert!(
        !system_turns_were_lifted(&leading, &leading),
        "equal nonzero counts ride in place, not a lift",
    );
    assert!(
        !system_turns_were_lifted(&two_turns, &one_turn),
        "losing the later turn and keeping the leading one is not a lift",
    );
    assert!(
        !system_turns_were_lifted(&two_turns, &no_turns),
        "losing the later turn too is not a lift",
    );
    assert!(
        !system_turns_were_lifted(&no_turns, &no_turns),
        "no turns on either side is nothing to lift",
    );
    assert!(
        !system_turns_were_lifted(&no_array, &no_array),
        "a body with no messages array carries no turns to lift",
    );
}

// ---------- the unexercised-exception control ----------

#[test]
fn an_exception_matching_nothing_on_a_populated_lane_fails_and_an_exercised_one_does_not() {
    let lane = LaneSummary {
        ingress: "anthropic".to_string(),
        egress: "anthropic-api".to_string(),
        asserted: 7,
        ..LaneSummary::default()
    };
    let exercised = vec![ExceptionHits {
        id: "exercised-entry",
        egress: "anthropic-api",
        hits: 3,
    }];

    // POSITIVE CONTROL: an entry with hits is not flagged, so the
    // failure below is about the zero and not about the lane.
    assert!(unexercised_exception_failures(std::slice::from_ref(&lane), &exercised).is_empty());

    let unmatchable = vec![ExceptionHits {
        id: "deliberately-unmatchable",
        egress: "anthropic-api",
        hits: 0,
    }];

    let failures = unexercised_exception_failures(&[lane], &unmatchable);

    assert_eq!(failures.len(), 1, "got: {failures:?}");
    assert!(failures[0].contains("deliberately-unmatchable"));
}

#[test]
fn an_exception_matching_nothing_is_not_flagged_on_an_unpopulated_lane() {
    // Zero coverage is the DEGRADED signal, not the unexercised one:
    // an entry cannot be called untested by a walk that tested nothing.
    let empty_lane = LaneSummary {
        ingress: "anthropic".to_string(),
        egress: "anthropic-api".to_string(),
        asserted: 0,
        fixtures: 2,
        ..LaneSummary::default()
    };
    let unmatchable = vec![ExceptionHits {
        id: "deliberately-unmatchable",
        egress: "anthropic-api",
        hits: 0,
    }];

    assert!(unexercised_exception_failures(&[empty_lane], &unmatchable).is_empty());
}

/// The rule's SCOPE, both directions in one test.
///
/// A gateable lane is the synthetic driver corpus: one deliberately
/// chosen case, which cannot reach every entry in the table. A
/// non-gateable lane is the corpus the table's hit counts were
/// measured against, where a zero is a real regression. A rule that
/// simply never fired would satisfy the first assertion alone, so the
/// second one is what makes the first mean anything.
#[test]
fn a_gateable_lane_cannot_indict_an_exception_but_a_live_box_lane_still_does() {
    let unmatchable = vec![ExceptionHits {
        id: "deliberately-unmatchable",
        egress: "anthropic-api",
        hits: 0,
    }];
    let one_asserted = LaneSummary {
        ingress: "anthropic".to_string(),
        egress: "anthropic-api".to_string(),
        fixtures: 1,
        asserted: 1,
        ..LaneSummary::default()
    };

    let driver_lane = LaneSummary {
        gateable: true,
        ..one_asserted.clone()
    };

    assert!(
        unexercised_exception_failures(&[driver_lane], &unmatchable).is_empty(),
        "a one-case synthetic slice is no evidence about the exception table",
    );

    // PAIRED CONTROL: the same lane, the same single asserted
    // fixture, the same zero-hit entry -- non-gateable this time, and
    // it MUST still fail.
    let live_box_lane = LaneSummary {
        gateable: false,
        ..one_asserted
    };

    let failures = unexercised_exception_failures(&[live_box_lane], &unmatchable);

    assert_eq!(failures.len(), 1, "got: {failures:?}");
    assert!(failures[0].contains("deliberately-unmatchable"));
}

/// End to end: a populated anthropic lane whose fixture exercises only
/// the temperature clamp leaves every other entry at zero, and the run
/// FAILS naming them.
#[test]
fn a_corpus_that_exercises_only_one_exception_fails_on_the_rest() {
    let partial = fixture(
        "temperature-only",
        "anthropic",
        "anthropic",
        json!({
            "model": "m",
            "temperature": 0.2,
            "thinking": {"type": "enabled", "budget_tokens": 2048},
            "messages": [{"role": "user", "content": "one"}],
        }),
        json!({
            "model": "m",
            "temperature": 1.0,
            "thinking": {"type": "enabled", "budget_tokens": 2048},
            "messages": [{"role": "user", "content": "one"}],
        }),
    );

    let partial_run = run(&[partial]);

    assert_eq!(partial_run.verdict(), Verdict::Fail);
    assert_eq!(hits(&partial_run, "thinking-temperature-clamp"), 1);
    for unexercised in [
        "system-turn-lift",
        "model-alias-suffix-resolved",
        "disabled-thinking-dropped",
        "billing-system-block-stripped",
        "auto-cache-breakpoint-injected",
        "oauth-sampling-stripped",
        MCP_TOOL_RENAME_ID,
    ] {
        assert!(
            partial_run
                .failures
                .iter()
                .any(|f| f.contains(unexercised) && f.contains("zero divergences")),
            "`{unexercised}` matched nothing and must be flagged: {:?}",
            partial_run.failures,
        );
    }

    // POSITIVE CONTROL: the pair that exercises every entry passes, so
    // the failure above is the zero-match rule firing and not this
    // corpus being unadjudicable.
    let full = run(&every_transform_corpus("every-transform"));
    assert_eq!(full.verdict(), Verdict::Pass, "{:?}", full.failures);
}

/// A same-lane pair whose wire `temperature` differs from the client's,
/// with `thinking` (when given) sent identically on both sides so it
/// adds no divergence of its own.
fn temperature_pair(
    name: &str,
    client_temperature: Option<Value>,
    wire_temperature: Value,
    thinking: Option<Value>,
) -> Fixture {
    let mut ingress = json!({"model": "m", "messages": [{"role": "user", "content": "one"}]});
    let mut outgoing = ingress.clone();
    if let Some(value) = client_temperature {
        ingress["temperature"] = value;
    }
    outgoing["temperature"] = wire_temperature;
    if let Some(thinking) = thinking {
        ingress["thinking"] = thinking.clone();
        outgoing["thinking"] = thinking;
    }
    fixture(name, "anthropic", "anthropic", ingress, outgoing)
}

fn active_thinking() -> Value {
    json!({"type": "enabled", "budget_tokens": 2048})
}

/// Asserts `run` left exactly the one `temperature` divergence
/// unexplained and credited nothing to the thinking clamp.
fn assert_temperature_unexplained(run: &ConservationRun, row: &str) {
    assert_eq!(
        run.lanes[0].unexplained, 1,
        "row `{row}`: {:?}",
        run.failures
    );
    assert!(
        run.failures.iter().any(|f| f.contains("temperature")),
        "row `{row}`: {:?}",
        run.failures,
    );
    assert_eq!(
        hits(run, "thinking-temperature-clamp"),
        0,
        "row `{row}` must not be credited to the clamp",
    );
}

/// The thinking clamp rewrites a client temperature to the float `1.0`
/// only while the WIRE thinking type is active. The rewritten pair is
/// the positive control: same lane, same wire value, active thinking.
#[test]
fn a_temperature_rewritten_under_active_wire_thinking_is_explained() {
    let rewritten = temperature_pair(
        "temperature-rewritten",
        Some(json!(0.2)),
        json!(1.0),
        Some(active_thinking()),
    );

    let rewritten_run = run(&[rewritten]);

    assert_eq!(
        rewritten_run.lanes[0].unexplained, 0,
        "{:?}",
        rewritten_run.failures
    );
    assert_eq!(hits(&rewritten_run, "thinking-temperature-clamp"), 1);
}

/// Every shape the clamp cannot have produced stays a finding, each
/// differing from the positive control above in one respect.
#[test]
fn a_wire_temperature_the_clamp_did_not_write_is_a_finding() {
    for (row, client, wire, thinking) in [
        // The clamp never adds a temperature the client did not send.
        ("invented", None, json!(1.0), Some(active_thinking())),
        // A client `null` deserializes to no temperature, so the wire
        // `1.0` was invented even though the diff reports a CHANGED value.
        (
            "client-null",
            Some(Value::Null),
            json!(1.0),
            Some(active_thinking()),
        ),
        // No thinking on the wire: the clamp does not run.
        ("no-thinking", Some(json!(0.2)), json!(1.0), None),
        // Disabled thinking is not an active type.
        (
            "thinking-disabled",
            Some(json!(0.2)),
            json!(1.0),
            Some(json!({"type": "disabled"})),
        ),
        // The clamp writes the float `1.0`, never the integer `1`.
        (
            "integer-one",
            Some(json!(0.2)),
            json!(1),
            Some(active_thinking()),
        ),
    ] {
        let pair = temperature_pair(&format!("temperature-{row}"), client, wire, thinking);

        let row_run = run(&[pair]);

        assert_temperature_unexplained(&row_run, row);
    }
}

// ---------- counter scoping ----------

#[test]
fn two_sequential_walks_report_their_own_hits_rather_than_a_running_total() {
    let corpus = vec![all_transforms("first")];

    let first = run(&corpus);
    let second = run(&corpus);

    assert!(hits(&first, "thinking-temperature-clamp") > 0);
    assert_eq!(
        hits(&second, "thinking-temperature-clamp"),
        hits(&first, "thinking-temperature-clamp"),
        "a second identical walk must report the same DELTA, not a doubled global",
    );
    assert_eq!(
        hits(&second, "model-alias-suffix-resolved"),
        hits(&first, "model-alias-suffix-resolved"),
    );
}

// ---------- fail-closed lane resolution ----------

#[test]
fn an_unresolvable_lane_value_fails_without_echoing_it() {
    // POSITIVE CONTROL: the real vocabularies resolve, so the two
    // rejections below are boundaries and not a broken resolver.
    assert_eq!(
        run(&every_transform_corpus("resolvable")).verdict(),
        Verdict::Pass,
    );

    let bad_egress = fixture(
        "bad-egress__drv__cfg",
        "KINDSENT-egress",
        "anthropic",
        json!({"model": "m"}),
        json!({"model": "m"}),
    );
    let egress_run = run(&[bad_egress]);

    assert_eq!(egress_run.verdict(), Verdict::Fail);
    assert_eq!(
        egress_run.failures,
        vec![
            "fixture `bad-egress__drv__cfg` (synthetic): meta.provider_kind <unrecognized len=15> resolves \
             to no egress lane"
                .to_string()
        ],
    );

    let bad_ingress = fixture(
        "bad-ingress",
        "anthropic",
        "KINDSENT-ingress",
        json!({"model": "m"}),
        json!({"model": "m"}),
    );
    let ingress_run = run(&[bad_ingress]);

    assert_eq!(ingress_run.verdict(), Verdict::Fail);
    assert!(
        ingress_run.failures.iter().any(|f| f
            .contains("meta.ingress_kind <unrecognized len=16> resolves to no ingress dialect")),
        "got: {:?}",
        ingress_run.failures,
    );
    let printed = ingress_run.summary_lines().join("\n");
    assert!(!printed.contains("KINDSENT"), "{printed}");
    assert!(
        printed.contains("lane <unrecognized len=16>->anthropic-api"),
        "{printed}"
    );
}

/// Two unrecognized ingress kinds that print alike are still two lanes:
/// the lane key is the raw value, only its rendering is concealed.
#[test]
fn unrecognized_ingress_kinds_that_print_alike_stay_distinct_lanes() {
    let a = fixture(
        "a",
        "anthropic",
        "KINDSENT-a",
        json!({"model": "m"}),
        json!({"model": "m"}),
    );
    let b = fixture(
        "b",
        "anthropic",
        "KINDSENT-b",
        json!({"model": "m"}),
        json!({"model": "m"}),
    );

    let ran = run(&[a, b]);

    assert_eq!(ran.lanes.len(), 2, "{:?}", ran.lanes);
    let fixture_failures = ran
        .failures
        .iter()
        .filter(|f| f.starts_with("fixture `"))
        .count();
    assert_eq!(fixture_failures, 2, "{:?}", ran.failures);
    let printed = ran.summary_lines().join("\n");
    assert_eq!(
        printed
            .matches("conservation: lane <unrecognized len=10>->anthropic-api class=")
            .count(),
        2,
        "{printed}"
    );
    assert!(!printed.contains("KINDSENT"), "{printed}");
}

#[test]
fn an_unpinned_ingress_kind_is_skipped_rather_than_failed() {
    // The meta contract's empty value means the capture could not
    // observe the dialect -- distinct from a value outside the
    // vocabulary, which the test above proves still fails.
    let unpinned = fixture(
        "unpinned",
        "anthropic",
        "",
        json!({"model": "m"}),
        json!({"model": "m"}),
    );

    let unpinned_run = run(&[unpinned]);

    assert_eq!(unpinned_run.lanes.len(), 1);
    assert_eq!(unpinned_run.lanes[0].skipped, 1);
    assert_eq!(unpinned_run.lanes[0].asserted, 0);
    assert_eq!(unpinned_run.lanes[0].ingress, UNPINNED_INGRESS_LABEL);
    assert!(
        unpinned_run.failures.is_empty(),
        "{:?}",
        unpinned_run.failures
    );
    assert_eq!(
        unpinned_run.verdict(),
        Verdict::Degraded,
        "a lane that asserted nothing is degraded, never a pass",
    );
}

// ---------- gated lanes ----------

fn gated_slice(fixtures: &[Fixture]) -> CorpusSlice<'_> {
    CorpusSlice {
        label: "driver",
        fixtures,
        unloadable: 0,
        gateable: true,
    }
}

#[test]
fn a_gated_lane_with_zero_asserted_fixtures_fails_while_a_covered_one_passes() {
    let gated = GatedLanes::Listed(vec!["anthropic-api".to_string()]);
    let covered = vec![all_transforms("covered")];

    // POSITIVE CONTROL: with real coverage the same gated lane passes.
    let ok = adjudicate(&[gated_slice(&covered)], &gated, &[]);

    assert_eq!(ok.verdict(), Verdict::Pass, "{:?}", ok.failures);
    assert!(ok.lanes[0].gated, "the lane must be reported as gated");

    let empty: Vec<Fixture> = Vec::new();
    let uncovered = adjudicate(&[gated_slice(&empty)], &gated, &[]);

    assert_eq!(uncovered.verdict(), Verdict::Fail);
    assert!(
        uncovered
            .failures
            .iter()
            .any(|f| f.contains("anthropic-api") && f.contains("zero asserted")),
        "got: {:?}",
        uncovered.failures,
    );
}

#[test]
fn any_skip_on_a_gated_lane_fails() {
    let gated = GatedLanes::Listed(vec!["anthropic-api".to_string()]);
    let corpus = vec![
        all_transforms("asserted"),
        fixture(
            "unpinned",
            "anthropic",
            "",
            json!({"model": "m"}),
            json!({"model": "m"}),
        ),
    ];

    let gated_run = adjudicate(&[gated_slice(&corpus)], &gated, &[]);

    assert_eq!(gated_run.verdict(), Verdict::Fail);
    assert!(
        gated_run
            .failures
            .iter()
            .any(|f| f.contains("anthropic-api") && f.contains("admits no skip")),
        "got: {:?}",
        gated_run.failures,
    );
}

/// The live-box root is report-only: naming its lane in the gated list
/// must not turn real prompt captures into a commit gate.
#[test]
fn a_non_gateable_slice_is_never_gated_even_when_its_lane_is_listed() {
    let gated = GatedLanes::Listed(vec!["anthropic-api".to_string()]);
    let corpus = every_transform_corpus("live-box");

    let report_only = adjudicate(&[slice(&corpus)], &gated, &[]);

    assert!(!report_only.lanes[0].gated);
    assert_eq!(
        report_only.verdict(),
        Verdict::Pass,
        "{:?}",
        report_only.failures
    );
}

// ---------- the gated-list reader ----------

#[test]
fn a_list_that_names_no_lane_reads_as_no_gated_lane_while_an_unreadable_one_fails() {
    let tmp = tempdir().unwrap();

    // POSITIVE CONTROL: a populated list resolves to its tokens, so
    // the None below is the deliberate-emptiness state and not a
    // reader that always answers None.
    let populated = tmp.path().join("populated.txt");
    fs::write(&populated, "anthropic-api\n").unwrap();
    assert_eq!(
        resolve_gated_lanes_at(&populated).unwrap(),
        GatedLanes::Listed(vec!["anthropic-api".to_string()]),
    );

    // Deliberately-empty: read, parsed, names nothing.
    let comment_only = tmp.path().join("comment_only.txt");
    fs::write(&comment_only, "# populated once the drivers exist\n").unwrap();
    assert_eq!(
        resolve_gated_lanes_at(&comment_only).unwrap(),
        GatedLanes::None,
    );

    // Absent: the list could not be read, so what it names is UNKNOWN
    // and an empty gated set must stay unrepresentable.
    let missing = tmp.path().join("absent.txt");
    assert!(
        matches!(
            resolve_gated_lanes_at(&missing),
            Err(GatedLaneError::Io { .. })
        ),
        "an unreadable list must not read as no-gated-lane",
    );

    // Malformed: same reasoning, different cause.
    let malformed = tmp.path().join("malformed.txt");
    fs::write(&malformed, "[lanes]\n").unwrap();
    assert!(matches!(
        resolve_gated_lanes_at(&malformed),
        Err(GatedLaneError::MalformedLaneId { .. })
    ));
}

/// The committed list resolves to a LISTED set, not to
/// [`GatedLanes::None`] -- the harness actually gates today. Exact,
/// like the reader-side assertion it mirrors, so a lane addition is a
/// review moment on both sides.
#[test]
fn the_committed_gated_list_resolves_to_exactly_the_gated_lanes() {
    assert_eq!(
        resolve_gated_lanes().unwrap(),
        GatedLanes::Listed(vec!["anthropic-api".to_string()]),
    );
}

// ---------- the translation baseline ----------

/// A translation lane: anthropic ingress, gemini egress. No exception
/// is registered for it, so every divergence is residual and the
/// baseline alone decides.
fn translation_fixture(name: &str, outgoing: Value) -> Fixture {
    fixture(
        name,
        "gemini",
        "anthropic",
        json!({"model": "m", "max_tokens": 16}),
        outgoing,
    )
}

#[test]
fn a_baselined_translation_path_is_report_only_and_an_unbaselined_one_fails() {
    let corpus = vec![translation_fixture(
        "translated",
        json!({"model": "m", "generationConfig": {"maxOutputTokens": 16}}),
    )];
    let baseline = vec![
        BaselineEntry {
            ingress: "anthropic".to_string(),
            egress: "gemini".to_string(),
            path: "max_tokens".to_string(),
        },
        BaselineEntry {
            ingress: "anthropic".to_string(),
            egress: "gemini".to_string(),
            path: "generationConfig".to_string(),
        },
    ];

    // POSITIVE CONTROL: fully baselined, the lane is report-only.
    let baselined = adjudicate(&[slice(&corpus)], &GatedLanes::None, &baseline);

    assert_eq!(baselined.lanes[0].class, Some(LaneClass::Translation));
    assert_eq!(baselined.lanes[0].unexplained, 2);
    assert_eq!(baselined.lanes[0].report_only, 2);
    assert_eq!(
        baselined.verdict(),
        Verdict::Pass,
        "a baselined translation divergence is report-only: {:?}",
        baselined.failures,
    );

    // A path ABSENT from the baseline is the CHANGE signal.
    let drifted = adjudicate(&[slice(&corpus)], &GatedLanes::None, &baseline[..1]);

    assert_eq!(drifted.verdict(), Verdict::Fail);
    assert!(
        drifted
            .failures
            .iter()
            .any(|f| f.contains("generationConfig") && f.contains("baseline")),
        "got: {:?}",
        drifted.failures,
    );
}

#[test]
fn a_baseline_entry_does_not_excuse_the_same_path_on_another_lane() {
    let corpus = vec![translation_fixture(
        "translated",
        json!({"model": "m", "generationConfig": {"maxOutputTokens": 16}}),
    )];
    let other_lane = vec![
        BaselineEntry {
            ingress: "openai".to_string(),
            egress: "gemini".to_string(),
            path: "max_tokens".to_string(),
        },
        BaselineEntry {
            ingress: "openai".to_string(),
            egress: "gemini".to_string(),
            path: "generationConfig".to_string(),
        },
    ];

    let failing = adjudicate(&[slice(&corpus)], &GatedLanes::None, &other_lane);

    assert_eq!(
        failing.verdict(),
        Verdict::Fail,
        "a transform measured on one lane proves nothing on another",
    );
}

#[test]
fn the_baseline_parser_reads_lane_keyed_triples_and_rejects_anything_else() {
    let text = "# header\n\nanthropic gemini max_tokens\n  openai gemini generationConfig  \n";

    let entries = parse_translation_baseline(text, TRANSLATION_BASELINE_FILE).unwrap();

    assert_eq!(
        entries,
        vec![
            BaselineEntry {
                ingress: "anthropic".to_string(),
                egress: "gemini".to_string(),
                path: "max_tokens".to_string(),
            },
            BaselineEntry {
                ingress: "openai".to_string(),
                egress: "gemini".to_string(),
                path: "generationConfig".to_string(),
            },
        ],
    );

    for bad in ["max_tokens", "anthropic gemini", "a b c d"] {
        let err = parse_translation_baseline(bad, TRANSLATION_BASELINE_FILE)
            .expect_err("a non-triple line must be refused");
        assert!(matches!(err, BaselineError::Malformed { line_no: 1, .. }));
    }
}

/// An EMPTY baseline is legal and is this file's STRICT end -- every
/// translation divergence then fails. The contrast with the
/// gated-lane list, whose emptiness is fail-OPEN and therefore
/// refused, is the whole reason the two readers differ.
#[test]
fn an_empty_baseline_is_legal_and_excuses_nothing() {
    let entries = parse_translation_baseline("# nothing yet\n", TRANSLATION_BASELINE_FILE).unwrap();
    assert!(entries.is_empty());

    let corpus = vec![translation_fixture(
        "translated",
        json!({"model": "m", "generationConfig": {"maxOutputTokens": 16}}),
    )];

    let failing = adjudicate(&[slice(&corpus)], &GatedLanes::None, &entries);

    assert_eq!(failing.verdict(), Verdict::Fail);
}

#[test]
fn the_committed_baseline_reads_and_is_not_yet_populated() {
    let entries = read_translation_baseline().expect("the committed baseline must be readable");

    assert!(
        entries.is_empty(),
        "no translation-lane fixture exists yet; got {entries:?}",
    );
}

#[test]
fn an_absent_baseline_file_is_an_error_rather_than_an_empty_baseline() {
    let tmp = tempdir().unwrap();

    let err = read_translation_baseline_at(&tmp.path().join(TRANSLATION_BASELINE_FILE))
        .expect_err("a missing baseline is unknown, not empty");

    assert!(matches!(err, BaselineError::Io { .. }));
}

// ---------- degraded ----------

#[test]
fn an_empty_non_gated_corpus_is_degraded_rather_than_passing() {
    let empty: Vec<Fixture> = Vec::new();

    let degraded = run(&empty);

    assert_eq!(degraded.verdict(), Verdict::Degraded);
    assert!(degraded.failures.is_empty());
    assert!(
        degraded
            .degradations
            .iter()
            .any(|d| d.contains("proves nothing")),
        "got: {:?}",
        degraded.degradations,
    );

    // POSITIVE CONTROL: one asserted fixture is enough to clear it.
    assert_eq!(run(&every_transform_corpus("one")).verdict(), Verdict::Pass);
}

#[test]
fn unloadable_corpus_entries_degrade_the_run() {
    let fixtures = every_transform_corpus("loaded");

    let degraded = adjudicate(
        &[CorpusSlice {
            label: "synthetic",
            fixtures: &fixtures,
            unloadable: 3,
            gateable: false,
        }],
        &GatedLanes::None,
        &[],
    );

    assert_eq!(degraded.verdict(), Verdict::Degraded);
    assert_eq!(degraded.unloadable, 3);
    assert!(degraded.failures.is_empty(), "{:?}", degraded.failures);
}

// ---------- reporting ----------

#[test]
fn the_report_ends_with_a_three_valued_verdict_line_and_one_line_per_lane() {
    let lines = run(&[all_transforms("reported")]).report_lines();

    assert_eq!(
        lines
            .iter()
            .filter(|l| l.starts_with("conservation: lane "))
            .count(),
        1,
    );
    let verdict_line = lines.last().expect("report is never empty");
    assert!(
        [
            "conservation: PASS",
            "conservation: FAIL",
            "conservation: DEGRADED"
        ]
        .contains(&verdict_line.as_str()),
        "got: {verdict_line}",
    );
}

// ---------- private-corpus diagnostic outcome ----------

#[test]
fn an_every_transform_run_maps_to_a_pass_carrying_its_counts() {
    let corpus = every_transform_corpus("outcome-pass");

    let outcome = run(&corpus).into_outcome(corpus.len());

    assert_eq!(
        outcome,
        DiagnosticOutcome::Pass(CorpusCounts {
            loaded: 2,
            unloadable: 0,
            asserted: 2,
            skipped: 0,
            failed: 0,
        }),
    );
}

#[test]
fn a_run_with_an_unexplained_divergence_maps_to_a_difference() {
    let mut lossy = all_transforms("outcome-lossy__drv__cfg");
    lossy.outgoing_request["max_tokens"] = json!(512);
    let mut corpus = every_transform_corpus("outcome-explained");
    corpus.push(lossy);

    let outcome = run(&corpus).into_outcome(corpus.len());

    let DiagnosticOutcome::Difference { counts, failures } = &outcome else {
        panic!("expected DIFFERENCE, got {}", outcome.prefix());
    };
    assert_eq!(counts.asserted, 3);
    assert_eq!(counts.failed, failures.len());
    assert!(
        failures
            .iter()
            .any(|f| f.contains("fixture `outcome-lossy__drv__cfg`") && f.contains("max_tokens")),
        "the difference must name the fixture and the path: {failures:?}",
    );
    assert!(
        outcome
            .report("diagnostic")
            .starts_with("DIFFERENCE: diagnostic: "),
        "{}",
        outcome.report("diagnostic"),
    );
}

#[test]
fn a_run_that_asserted_nothing_maps_to_unusable_not_pass() {
    let unpinned = fixture(
        "outcome-unpinned",
        "anthropic",
        "",
        json!({"model": "m"}),
        json!({"model": "m"}),
    );
    let corpus = vec![unpinned];

    let unpinned_run = run(&corpus);
    let outcome = unpinned_run.clone().into_outcome(corpus.len());

    assert!(
        unpinned_run.failures.is_empty(),
        "the precondition is a run that failed nothing: {:?}",
        unpinned_run.failures,
    );
    assert_eq!(
        outcome,
        DiagnosticOutcome::Unusable(CorpusCounts {
            loaded: 1,
            unloadable: 0,
            asserted: 0,
            skipped: 1,
            failed: 0,
        }),
    );
}

/// A private fixture prints as its walk position and length in both a
/// divergence failure and a lane-resolution failure, whatever its name:
/// a well-formed request id is concealed like any other name, and two
/// names of the same length stay two distinct failures.
#[test]
fn conservation_failures_print_private_fixtures_by_position_only() {
    let at = |position: usize, base: Fixture| Fixture {
        position: Some(position),
        name_form: NameForm::RequestId,
        ..base
    };
    let divergent = |name: &str| {
        fixture(
            name,
            "anthropic",
            "anthropic",
            json!({"model": "m", "max_tokens": 1}),
            json!({"model": "m", "max_tokens": 2}),
        )
    };
    let unresolvable = fixture(
        "NAMESENT\u{1b}]0;t\u{7}",
        "KINDSENT",
        "anthropic",
        json!({}),
        json!({}),
    );

    let ran = run(&[
        at(1, divergent("0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11")),
        at(2, divergent("0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e12")),
        at(3, divergent("4f2a9c")),
        at(4, unresolvable),
    ]);

    let fixture_failures: Vec<&String> = ran
        .failures
        .iter()
        .filter(|f| f.starts_with("fixture `"))
        .collect();
    assert_eq!(fixture_failures.len(), 4, "{:?}", ran.failures);
    for (failure, want) in fixture_failures.iter().zip([
        "fixture `<fixture #1 len=36>` ",
        "fixture `<fixture #2 len=36>` ",
        "fixture `<fixture #3 len=6>` ",
        "fixture `<fixture #4 len=14>` ",
    ]) {
        assert!(failure.starts_with(want), "{failure:?}");
        for hidden in ["0190c3a2", "4f2a9c", "NAMESENT"] {
            assert!(!failure.contains(hidden), "{failure:?}");
        }
        assert!(!failure.chars().any(char::is_control), "{failure:?}");
    }
    for line in ran.summary_lines() {
        for hidden in ["0190c3a2", "4f2a9c", "NAMESENT"] {
            assert!(!line.contains(hidden), "{line:?}");
        }
    }
}

/// A committed driver leaf prints as is in a conservation failure line.
#[test]
fn conservation_failures_print_a_committed_driver_leaf() {
    let leaf = "plain-turn-01__claude-code__anthropic-api";
    let divergent = Fixture {
        position: Some(1),
        ..fixture(
            leaf,
            "anthropic",
            "anthropic",
            json!({"model": "m", "max_tokens": 1}),
            json!({"model": "m", "max_tokens": 2}),
        )
    };

    let ran = run(&[divergent]);

    assert!(
        ran.failures
            .iter()
            .any(|f| f.starts_with(&format!("fixture `{leaf}` "))),
        "{:?}",
        ran.failures
    );
}
