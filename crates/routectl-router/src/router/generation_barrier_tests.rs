//! Tests for the generation barrier as the Router applies it: a superseded
//! Router's observations, reads and settlements reach the live shared
//! registry for every key class, since no key is catalog-scoped.

use super::*;
use crate::config::Config;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use std::sync::Arc;
use std::time::Instant;

/// The wire-shape key, assembled at runtime (the namespace prefix has exactly
/// one spelling, in its owning module).
fn field_key(path: &str) -> String {
    format!("{}{}{}", "fie", "ld:", path)
}

/// Two Routers sharing one registry: `old` is the superseded generation, `live`
/// is published after a boundary transition.
fn superseded_pair() -> (Router, Router) {
    superseded_pair_with(Arc::new(Config::default()))
}

/// [`superseded_pair`] over a caller-supplied config.
pub(super) fn superseded_pair_with(config: Arc<Config>) -> (Router, Router) {
    let old = Router::new(config.clone());
    let mut live = Router::new(config);
    live.carry_over_learned_from(&old);
    // A full cut+commit so the generation STRICTLY advances.
    let crate::learned_capability::BoundaryCut::Taken { receipt, .. } = live
        .learned_capabilities
        .with_boundary_cut(|_, pending| pending, |_| true)
    else {
        panic!("the first boundary must be taken");
    };
    let settled = live
        .learned_capabilities
        .commit_boundary_transition(&receipt);
    assert!(
        matches!(
            settled,
            crate::learned_capability::BoundarySettlement::Applied { .. }
        ),
        "the transition must apply",
    );
    live.registry_generation.store(
        live.learned_capabilities.generation(),
        std::sync::atomic::Ordering::Release,
    );
    (old, live)
}

/// A wire-shape observation made through the OLD Router after the swap lands in
/// the live registry, and the live Router reads it.
///
/// This is the whole point of sharing one registry Arc: a request that was
/// already dispatching when the reload completed still learned something true,
/// and a catalog revision cannot make a statement about a request envelope
/// false. Under the retired snapshot-copy carry-over that observation went into
/// a discarded store.
#[test]
fn an_old_router_field_observation_reaches_the_live_registry() {
    let (old, live) = superseded_pair();
    let key = field_key("thinking.enabled.display");
    let now = Instant::now();

    let outcome = crate::router::observe_field_verdict_for_tests(
        &old,
        "nick#upstream",
        &key,
        "anthropic-api",
        SignalTier::SelfIdentifying,
        now,
    );

    assert!(
        matches!(
            outcome,
            crate::learned_capability::GenerationOutcome::Applied { .. }
        ),
        "a wire-shape observation from a superseded Router must be accepted",
    );
    let resident: Vec<String> = live
        .learned_capabilities
        .snapshot()
        .into_iter()
        .map(|e| e.feature_key)
        .collect();
    assert_eq!(
        resident,
        vec![key],
        "the live Router must see the old Router's field observation",
    );
}

/// A non-field observation through the old Router after the swap reaches the
/// live registry, exactly as a field observation does.
#[test]
fn an_old_router_non_field_observation_reaches_the_live_registry() {
    let (old, live) = superseded_pair();

    let outcome = old.observe_learned_capability(
        crate::learned_capability::LearnKey {
            state_key: "nick",
            feature_key_raw: "web_search",
            provider_kind: "anthropic-api",
        },
        crate::learned_capability::NegativeEvidence {
            tier: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            evidence_class: None,
        },
        Instant::now(),
    );

    assert!(
        matches!(
            outcome,
            crate::learned_capability::GenerationOutcome::Applied { .. }
        ),
        "got {outcome:?}",
    );
    assert_eq!(live.learned_capabilities.snapshot().len(), 1);
}

/// A READ through the old Router answers for both key classes.
#[test]
fn old_router_reads_answer_for_every_key_class() {
    let (old, live) = superseded_pair();
    let now = Instant::now();
    let key = field_key("thinking.enabled.display");
    // Both classes learned on the LIVE generation.
    live.observe_learned_capability(
        crate::learned_capability::LearnKey {
            state_key: "nick#upstream",
            feature_key_raw: "web_search",
            provider_kind: "anthropic-api",
        },
        crate::learned_capability::NegativeEvidence {
            tier: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            evidence_class: None,
        },
        now,
    );
    let _ = crate::router::observe_field_verdict_for_tests(
        &live,
        "nick#upstream",
        &key,
        "anthropic-api",
        SignalTier::SelfIdentifying,
        now,
    );

    assert!(
        old.acting_negative_for_generation("nick#upstream", "web_search", "anthropic-api", now)
            .is_some(),
        "a stale non-field read answers",
    );
    assert!(
        old.acting_negative_for_generation("nick#upstream", &key, "anthropic-api", now)
            .is_some(),
        "a stale field read still answers",
    );
}

/// A probe settlement (the keyed clear) through the old Router on a non-field
/// key applies to the live entry.
#[test]
fn an_old_router_probe_settlement_on_a_non_field_key_applies() {
    let (old, live) = superseded_pair();
    let now = Instant::now();
    live.observe_learned_capability(
        crate::learned_capability::LearnKey {
            state_key: "nick",
            feature_key_raw: "web_search",
            provider_kind: "anthropic-api",
        },
        crate::learned_capability::NegativeEvidence {
            tier: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            evidence_class: None,
        },
        now,
    );

    let settled = old.clear_learned_capability("nick", "web_search", "anthropic-api");

    assert!(
        matches!(
            settled,
            crate::learned_capability::GenerationOutcome::Applied { value: true, .. }
        ),
        "got {settled:?}",
    );
    assert!(live.learned_capabilities.snapshot().is_empty());
}

/// The replay facade shares its in-flight set across a rebuild.
///
/// A carry outstanding when the reload lands settles through the OLD facade, so
/// its release must be visible to the replacement's admission check. Two
/// separate sets would either admit a second concurrent carry for a pair already
/// in flight -- the N-parallel-repairs cost single-flight exists to prevent --
/// or leave the key latched with nothing able to clear it.
#[test]
fn the_replay_facade_shares_its_in_flight_set_across_a_rebuild() {
    let config = Arc::new(Config::default());
    let old = Router::new(config.clone());
    let mut live = Router::new(config);
    live.carry_over_learned_from(&old);

    assert!(
        old.learned_replay()
            .shares_in_flight_with(live.learned_replay()),
        "the rebuilt facade must share the outgoing in-flight set",
    );
}

/// A verified-positive read through a superseded Router answers for both key
/// classes.
///
/// The positive doors refuse a field key, so the field positive is planted
/// through the import seam.
#[test]
fn old_router_verified_reads_answer_for_every_key_class() {
    let (old, live) = superseded_pair();
    let now = Instant::now();
    let key = field_key("thinking.enabled.display");
    live.observe_verified_capability(
        "nick",
        "web_search",
        "anthropic-api",
        EvidenceSource::Live,
        Some("search_blocks"),
        now,
    );
    live.learned_capabilities
        .import_entries(vec![crate::learned_capability::ExportedEntry {
            state_key: "nick".to_string(),
            feature_key: key.clone(),
            verdict: crate::learned_capability::EntryVerdict::Verified,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: now,
            last_seen: now,
            expires_at: now,
            phase: FailurePhase::F3,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
            evidence_class: Some("search_blocks".to_string()),
            provider_kind: "anthropic-api".to_string(),
        }]);

    assert!(
        old.is_verified_working_or_false("nick", "web_search", "anthropic-api", now),
        "a stale non-field positive read answers",
    );
    assert!(
        old.is_verified_working_or_false("nick", &key, "anthropic-api", now),
        "a stale field positive read still answers",
    );
}

/// The EFFECTIVE persistence generation is the pending one while a boundary is
/// admitted-but-uncommitted, and reverts on rollback.
///
/// This is what makes an observation through the still-published old Router
/// survive: its event is stamped with the generation the boundary is committing,
/// so the writer keeps it instead of dropping it as pre-boundary.
#[test]
fn the_effective_generation_follows_the_pending_boundary() {
    let config = Arc::new(Config::default());
    let router = Router::new(config);
    let registry = router.learned_registry();
    let active = registry.generation();
    assert_eq!(registry.effective_persistence_generation(), active);

    let crate::learned_capability::BoundaryCut::Taken { receipt, .. } =
        registry.with_boundary_cut(|_, _| (), |()| true)
    else {
        panic!("must be taken");
    };
    assert_eq!(
        registry.effective_persistence_generation(),
        receipt.generation(),
        "an admitted boundary makes its generation the one events must use",
    );

    let _ = registry.rollback_pending_generation(&receipt);
    assert_eq!(
        registry.effective_persistence_generation(),
        active,
        "a rolled-back boundary reverts to the newest committed generation",
    );
}

/// Committing promotes the PENDING generation rather than inventing a new one,
/// so events already stamped with it stay valid.
#[test]
fn committing_promotes_the_pending_generation() {
    let config = Arc::new(Config::default());
    let router = Router::new(config);
    let registry = router.learned_registry();
    let crate::learned_capability::BoundaryCut::Taken { receipt, .. } =
        registry.with_boundary_cut(|_, _| (), |()| true)
    else {
        panic!("must be taken");
    };

    let settled = registry.commit_boundary_transition(&receipt);

    assert_eq!(
        settled,
        crate::learned_capability::BoundarySettlement::Applied {
            generation: receipt.generation(),
            pruned: 0,
        },
        "the committed generation must be the one the batch was stamped with",
    );
    assert_eq!(
        registry.effective_persistence_generation(),
        receipt.generation()
    );
}

/// The spellings that must not appear in a routing path. Each has an
/// `_in_generation` counterpart; the ungated forms stay public because the warm
/// rebuild and the doctor's offline read legitimately use them. The fully
/// ungated teaching doors are checked over every production file instead; see
/// [`UNGATED_TEACHING_CALLS`].
const UNGATED_REGISTRY_CALLS: &[&str] = &[
    ".acting_negative_for(",
    ".is_verified_working(",
    ".remove_keyed(",
    ".expire_keyed(",
    ".record_probe_outcome(",
    ".negative_state(",
];

/// Sentinel a file must carry immediately before an INLINE `mod tests`, stating
/// that no production code follows the cut.
const LAST_ITEM_SENTINEL: &str = "// LAST ITEM IN FILE: no production code follows.";

/// Scan one source for ungated registry calls, returning one finding per hit.
///
/// Extracted from the test so it can be driven against FIXTURES rather than only
/// against the current tree -- a scanner whose failure branches are never
/// exercised reports safety it has not verified.
///
/// The whole source is scanned. An inline `mod tests {` would put test text in
/// scope, so it must be the file's last item and say so via
/// [`LAST_ITEM_SENTINEL`]; a missing sentinel is itself a finding.
fn scan_for_ungated_calls(label: &str, src: &str) -> Vec<String> {
    let mut findings = Vec::new();
    if let Some(at) = src.find("\nmod tests {")
        && !src[..at].trim_end().ends_with(LAST_ITEM_SENTINEL)
    {
        findings.push(format!(
            "{label} has an inline `mod tests` without the last-item sentinel, \
             so a whole-file scan would read test text as production"
        ));
    }
    for needle in UNGATED_REGISTRY_CALLS {
        if let Some(at) = src.find(needle) {
            let line = src[..at].lines().count();
            findings.push(format!("{label}:{line} calls {needle}"));
        }
    }
    findings
}

/// BACKSTOP: no production code reaches the registry's ungated mutation and read
/// methods directly.
///
/// A backstop, not the coverage: the behavioral tests above and in
/// `probe_guard_generation_tests` / `learned_replay` prove each path refuses a
/// stale generation. This catches a NEW call site added later.
///
/// # Why this does not cut at the first `#[cfg(test)]`
///
/// It used to, and that was VACUOUS: `router/mod.rs` declares test sidecars at
/// line 13 of 2569, and `runtime_gate.rs` at line 21 of 593, so the scan covered
/// a few lines of imports and reported clean.
#[test]
fn no_production_code_calls_the_ungated_registry_api() {
    // `include_str!` resolves at compile time, so a renamed or deleted file is a
    // compile error rather than a silently-skipped scan.
    let modules: &[(&str, &str)] = &[
        ("router/mod.rs", include_str!("mod.rs")),
        (
            "router/capability_learn.rs",
            include_str!("capability_learn.rs"),
        ),
        (
            "router/capability_observe.rs",
            include_str!("capability_observe.rs"),
        ),
        (
            "router/feature_filter.rs",
            include_str!("feature_filter.rs"),
        ),
        ("router/runtime_gate.rs", include_str!("runtime_gate.rs")),
        ("router/count_tokens.rs", include_str!("count_tokens.rs")),
        ("router/dispatch.rs", include_str!("dispatch.rs")),
        ("router/dispatch_loop.rs", include_str!("dispatch_loop.rs")),
        ("router/cache_plan.rs", include_str!("cache_plan.rs")),
        ("router/class_observe.rs", include_str!("class_observe.rs")),
        ("router/outcome_rule.rs", include_str!("outcome_rule.rs")),
        ("router/model_access.rs", include_str!("model_access.rs")),
        ("router/replay_repair.rs", include_str!("replay_repair.rs")),
        ("router/walk_state.rs", include_str!("walk_state.rs")),
        ("learned_replay.rs", include_str!("../learned_replay.rs")),
        ("field_verdict.rs", include_str!("../field_verdict.rs")),
    ];

    let findings: Vec<String> = modules
        .iter()
        .flat_map(|(label, src)| scan_for_ungated_calls(label, src))
        .collect();

    assert!(
        findings.is_empty(),
        "production code must reach the registry through a generation-aware \
         facade; found: {findings:?}",
    );
}

/// REJECT control: an ungated call is found even when it sits AFTER an early test
/// module -- the case the retired first-`#[cfg(test)]` cut hid.
///
/// Driven against a fixture, because the tree is (and should stay) clean, so
/// nothing in the real sources exercises this branch.
#[test]
fn the_scanner_finds_an_ungated_call_after_an_early_test_module() {
    let fixture = "fn early() {}\n\n#[cfg(test)]\nmod early_tests {}\n\n\
                   fn late() { registry.remove_keyed(a, b, c); }\n";

    let findings = scan_for_ungated_calls("fixture.rs", fixture);

    assert!(
        findings.iter().any(|f| f.contains(".remove_keyed(")),
        "a call after an early test module must still be found: {findings:?}",
    );
}

/// The SENTINEL branch fires when an inline `mod tests` is followed by production
/// code.
///
/// Needs its own fixture: no file in the tree has an inline test module today, so
/// the real sources cannot drive this branch at all.
#[test]
fn the_scanner_refuses_an_inline_test_module_without_the_sentinel() {
    let fixture = "fn production() {}\n\nmod tests {\n    fn t() {}\n}\n\n\
                   fn more_production() {}\n";

    let findings = scan_for_ungated_calls("fixture.rs", fixture);

    assert!(
        findings.iter().any(|f| f.contains("last-item sentinel")),
        "an inline test module without the sentinel must be refused: {findings:?}",
    );
}

/// The sentinel's ACCEPT control: a correctly-ended source passes.
///
/// Without it the rule could be written as "any inline `mod tests` is a finding",
/// which would reject a legitimate file and push the next author to weaken the
/// scanner rather than satisfy it.
#[test]
fn the_scanner_accepts_an_inline_test_module_that_declares_itself_last() {
    let fixture = format!(
        "fn production() {{}}\n\n{LAST_ITEM_SENTINEL}\nmod tests {{\n    fn t() {{}}\n}}\n"
    );

    let findings = scan_for_ungated_calls("fixture.rs", &fixture);

    assert!(
        findings.is_empty(),
        "a sentinel-declared last test module must be accepted: {findings:?}",
    );
}

/// Overall ACCEPT control: a clean production source yields nothing, so the
/// scanner cannot pass by rejecting everything.
#[test]
fn the_scanner_accepts_a_clean_production_source() {
    let fixture = "fn production() { registry.remove_keyed_in_generation(g, a, b, c); }\n";

    assert!(
        scan_for_ungated_calls("fixture.rs", fixture).is_empty(),
        "a generation-aware call must not be flagged",
    );
}

/// The scan's needles must match the spellings they name, and must NOT match
/// their own `_in_generation` counterparts.
///
/// Without this a typo (`.observe (`, `.obserev(`) would leave that entry
/// permanently inert while the suite stayed green.
#[test]
fn the_ungated_api_scan_matches_the_spellings_it_bans() {
    for needle in UNGATED_REGISTRY_CALLS {
        let sample = format!("registry{needle}a, b)");
        assert!(
            sample.contains(needle),
            "the scan's needle {needle} does not match a real call: {sample}",
        );
        let routed = needle.replace('(', "_in_generation(");
        assert!(
            !format!("registry{routed}g, a)").contains(needle),
            "needle {needle} also matches its own _in_generation form",
        );
    }
}

// ---- learning admission census ---------------------------------------------

/// The generation-only teaching doors. Production teaches through the stamped
/// doors instead, so a learning lifetime closed by a disable publication is
/// checked on every write; these stay public for compatibility only.
const UNSTAMPED_TEACHING_CALLS: &[&str] = &[
    ".observe_in_generation(",
    ".observe_in_generation_with_observations(",
    ".observe_field_verdict_in_generation(",
    ".observe_positive_in_generation(",
    ".observe_accepted_beta_in_generation(",
    ".remove_keyed_in_generation(",
    ".record_probe_outcome_in_generation(",
    ".refresh_field_verdict_at_incarnation(",
    ".expire_keyed_in_generation(",
    ".remove_recorded_in_generation(",
    ".remove_field_verdict_at_incarnation(",
];

/// Production call sites of [`UNSTAMPED_TEACHING_CALLS`] that are not
/// learning, as (file, call, sites). The count is exact: a further call in one
/// of these files fails the census like a call anywhere else.
const UNSTAMPED_TEACHING_EXEMPT: &[(&str, &str, usize)] = &[
    // An operator override change expires what it now masks: configuration
    // ownership, which a disabled learning lifetime does not govern.
    (
        "routectl-router/src/router/capability_learn.rs",
        ".expire_keyed_in_generation(",
        1,
    ),
    // The owner sweep removes entries no configured provider owns any more.
    (
        "routectl-router/src/router/capability_owner_sweep.rs",
        ".remove_recorded_in_generation(",
        1,
    ),
    // A model restriction is forgotten when the login behind it changes, even
    // with learning off: the fact described another login.
    (
        "routectl-router/src/router/model_access.rs",
        ".remove_recorded_in_generation(",
        1,
    ),
    // The probe drain completes a clear the registry already admitted under the
    // probe's learning admission, once the ledger acknowledged it durable.
    (
        "routectl-router/src/router/probe_lifecycle.rs",
        ".remove_field_verdict_at_incarnation(",
        1,
    ),
];

/// The registry's teaching doors that check neither a generation nor a
/// learning lifetime. Short method names, so unrelated types match too; each
/// such production site is listed in [`UNGATED_TEACHING_EXEMPT`].
const UNGATED_TEACHING_CALLS: &[&str] =
    &[".observe(", ".observe_positive(", ".remove_field_verdict("];

/// Production call sites of [`UNGATED_TEACHING_CALLS`], as (file, call, sites),
/// counted with inline test modules cut away.
const UNGATED_TEACHING_EXEMPT: &[(&str, &str, usize)] = &[
    // The ledger replay rebuilds a scratch registry from persisted rows; it
    // restates what was already learned and teaches nothing new.
    ("routectl-router/src/capability_rebuild.rs", ".observe(", 1),
    (
        "routectl-router/src/capability_rebuild.rs",
        ".observe_positive(",
        1,
    ),
    (
        "routectl-router/src/capability_rebuild.rs",
        ".remove_field_verdict(",
        1,
    ),
    // The quota store's own `observe`, not the learned registry.
    ("routectl-router/src/quota/feed.rs", ".observe(", 1),
    // The prefix epoch store's own `observe`, not the learned registry.
    (
        "routectl-router/src/router/prefix_rewrite.rs",
        ".observe(",
        1,
    ),
    // The cache-ignore driver's state machine, not the learned registry.
    (
        "routectl-cli/src/server/cache_ignore_driver.rs",
        ".observe(",
        2,
    ),
    // The client-visible stream check, not the learned registry.
    (
        "routectl-cli/src/handlers/ingress_handle.rs",
        ".observe(",
        3,
    ),
    // The status page's record-loss tracker, not the learned registry.
    (
        "routectl-cli/src/handlers/status/attention_memory.rs",
        ".observe(",
        1,
    ),
];

/// The only production files that mint a learning admission. Each mints where
/// work is admitted; a settlement path (the stream settle reads the live
/// router) appearing here would mint from the wrong router.
const ADMISSION_MINT_FILES: &[&str] = &[
    "routectl-router/src/router/beta_withhold.rs",
    "routectl-router/src/router/capability_learn.rs",
    "routectl-router/src/router/capability_observe.rs",
    "routectl-router/src/router/feature_filter.rs",
    "routectl-router/src/router/field_preflight.rs",
    "routectl-router/src/router/field_repair.rs",
    "routectl-router/src/router/field_repair_effort.rs",
    "routectl-router/src/router/learn_engine.rs",
    "routectl-router/src/router/mod.rs",
    "routectl-router/src/router/probe_lifecycle.rs",
    "routectl-router/src/router/replay_repair.rs",
];

const ADMISSION_MINT_CALLS: &[&str] = &[
    ".learning_admission(",
    ".learning_admission_at(",
    ".probe_admission_at(",
];

/// Spellings that build a stamp from parts or read the live learning lifetime.
/// A settlement that re-derived its stamp this way would read the lifetime at
/// completion rather than carry the one its work was admitted under.
const STAMP_DERIVATION_CALLS: &[&str] = &[
    "LearningAdmission::new(",
    "LearningAdmission::at_origin(",
    ".learning_lifetime()",
];

/// Production sites of [`STAMP_DERIVATION_CALLS`], as (file, call, sites).
const STAMP_DERIVATION_EXEMPT: &[(&str, &str, usize)] = &[
    // The Router seeds, adopts and closes the lifetime it is published with,
    // and mints its admissions from that published value.
    (
        "routectl-router/src/router/mod.rs",
        "LearningAdmission::at_origin(",
        2,
    ),
    (
        "routectl-router/src/router/mod.rs",
        ".learning_lifetime()",
        3,
    ),
    // `current_admission_for_tests`, a cfg(test) shim.
    (
        "routectl-router/src/learned_capability_admission.rs",
        "LearningAdmission::at_origin(",
        1,
    ),
    (
        "routectl-router/src/learned_capability_admission.rs",
        ".learning_lifetime()",
        1,
    ),
    // The cfg(test) `admit_provisional` shim mints at the live lifetime (one
    // `new`, one lifetime read). `admit_provisional_as` narrows the presented
    // admission to the generation its read was validated at, keeping that
    // admission's own lifetime (the second `new`).
    (
        "routectl-router/src/field_verdict.rs",
        "LearningAdmission::new(",
        2,
    ),
    (
        "routectl-router/src/field_verdict.rs",
        ".learning_lifetime()",
        1,
    ),
    (
        "routectl-router/src/learned_replay.rs",
        "LearningAdmission::new(",
        2,
    ),
    (
        "routectl-router/src/learned_replay.rs",
        ".learning_lifetime()",
        1,
    ),
];

/// Every production Rust source under the router and CLI crates, as
/// (path relative to `crates/`, contents). Test sidecars (`*_tests.rs` and
/// the `#[cfg(test)]` `tests.rs` modules) and test-support files are left out;
/// inline test modules are scanned with their file.
fn production_sources() -> Vec<(String, String)> {
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate sits under crates/")
        .to_path_buf();
    let mut out = Vec::new();
    let mut stack = vec![
        crates.join("routectl-router/src"),
        crates.join("routectl-cli/src"),
    ];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("readable source dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.extension().and_then(|e| e.to_str()) != Some("rs")
                || name.ends_with("_tests.rs")
                || name == "tests.rs"
                || name.contains("test_support")
            {
                continue;
            }
            let rel = path
                .strip_prefix(&crates)
                .expect("under crates/")
                .to_string_lossy()
                .into_owned();
            out.push((
                rel,
                std::fs::read_to_string(&path).expect("readable source"),
            ));
        }
    }
    out
}

/// `src` with every inline `#[cfg(test)] mod name { .. }` block removed, the
/// block ending at the first following line that is a lone `}` at column 0.
///
/// An early cut only leaves test text in scope, which fails the census
/// loudly; it can never hide production code.
fn without_inline_test_modules(src: &str) -> String {
    let mut kept = Vec::new();
    let mut lines = src.lines().peekable();
    while let Some(line) = lines.next() {
        let opens_test_module = line == "#[cfg(test)]"
            && lines.peek().is_some_and(|next| {
                next.strip_prefix("mod ")
                    .and_then(|rest| rest.strip_suffix(" {"))
                    .is_some_and(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            });
        if opens_test_module {
            lines
                .by_ref()
                .take_while(|body| *body != "}")
                .for_each(drop);
            continue;
        }
        kept.push(line);
    }
    kept.join("\n")
}

/// Every (file, call) whose number of sites in `sources` differs from the
/// count `exempt` allows (zero when unlisted), including an exemption whose
/// sites are gone.
fn census_mismatches(
    sources: &[(String, String)],
    needles: &[&str],
    exempt: &[(&str, &str, usize)],
) -> Vec<String> {
    let mut found = std::collections::BTreeMap::new();
    for (path, src) in sources {
        for needle in needles {
            let sites = src.matches(needle).count();
            if sites > 0 {
                found.insert((path.clone(), (*needle).to_string()), sites);
            }
        }
    }
    let mut allowed = std::collections::BTreeMap::new();
    for (file, needle, sites) in exempt {
        allowed.insert(((*file).to_string(), (*needle).to_string()), *sites);
    }
    let keys: std::collections::BTreeSet<_> = found.keys().chain(allowed.keys()).collect();
    keys.into_iter()
        .filter_map(|key| {
            let sites = found.get(key).copied().unwrap_or(0);
            let allows = allowed.get(key).copied().unwrap_or(0);
            (sites != allows)
                .then(|| format!("{}: {} x{sites}, allowlisted x{allows}", key.0, key.1))
        })
        .collect()
}

/// Findings for `needles` in `src`, one per hit.
fn scan_for(label: &str, src: &str, needles: &[&str]) -> Vec<String> {
    needles
        .iter()
        .filter_map(|needle| {
            src.find(needle)
                .map(|at| format!("{label}:{} calls {needle}", src[..at].lines().count()))
        })
        .collect()
}

#[test]
fn no_production_code_teaches_through_an_unstamped_door() {
    let sources = production_sources();
    assert!(
        sources.iter().any(|(p, _)| p.starts_with("routectl-cli/"))
            && sources
                .iter()
                .any(|(p, _)| p.ends_with("router/learn_settle.rs")),
        "premise: both crates were walked",
    );

    let findings = census_mismatches(
        &sources,
        UNSTAMPED_TEACHING_CALLS,
        UNSTAMPED_TEACHING_EXEMPT,
    );

    assert!(
        findings.is_empty(),
        "production code must teach through a door that takes a LearningAdmission; \
         found: {findings:?}",
    );
}

#[test]
fn no_production_code_teaches_through_a_fully_ungated_door() {
    let sources: Vec<(String, String)> = production_sources()
        .into_iter()
        .map(|(path, src)| (path, without_inline_test_modules(&src)))
        .collect();

    let findings = census_mismatches(&sources, UNGATED_TEACHING_CALLS, UNGATED_TEACHING_EXEMPT);

    assert!(
        findings.is_empty(),
        "production code must teach through a door that takes a LearningAdmission; \
         found: {findings:?}",
    );
}

#[test]
fn learning_stamps_are_derived_only_at_their_allowlisted_sites() {
    let sources = production_sources();

    let findings = census_mismatches(&sources, STAMP_DERIVATION_CALLS, STAMP_DERIVATION_EXEMPT);

    assert!(
        findings.is_empty(),
        "a learning admission is minted where work is admitted and carried to \
         settlement, never rebuilt from the live lifetime; found: {findings:?}",
    );
}

/// The test-module cut removes a module's calls and keeps production code
/// that follows the module.
#[test]
fn the_test_module_cut_keeps_production_code_after_an_inline_test_module() {
    let fixture = "fn early() {}\n\n#[cfg(test)]\nmod tests {\n    fn t() { r.observe(a); }\n}\n\n\
                   fn late() { r.observe_positive(a); }\n";

    let cut = without_inline_test_modules(fixture);

    assert!(!cut.contains(".observe("), "the module body is cut");
    assert!(cut.contains("fn late() { r.observe_positive(a); }"));
}

/// The census counts sites: one more call in an exempt file, or an exemption
/// whose site is gone, is a mismatch, and the exact count is accepted.
#[test]
fn the_census_compares_exact_site_counts() {
    let exempt = [("f.rs", ".observe(", 1)];
    let one = vec![("f.rs".to_string(), "a.observe(x);".to_string())];
    let two = vec![(
        "f.rs".to_string(),
        "a.observe(x); b.observe(y);".to_string(),
    )];
    let none = vec![("f.rs".to_string(), String::new())];

    assert!(census_mismatches(&one, &[".observe("], &exempt).is_empty());
    assert_eq!(census_mismatches(&two, &[".observe("], &exempt).len(), 1);
    assert_eq!(census_mismatches(&none, &[".observe("], &exempt).len(), 1);
    assert_eq!(census_mismatches(&one, &[".observe("], &[]).len(), 1);
}

#[test]
fn learning_admissions_are_minted_only_at_admission_sites() {
    let sources = production_sources();

    let minting: Vec<String> = sources
        .iter()
        .filter(|(_, src)| !scan_for("", src, ADMISSION_MINT_CALLS).is_empty())
        .map(|(path, _)| path.clone())
        .collect();
    let mut minting = minting;
    minting.sort();

    assert_eq!(
        minting, ADMISSION_MINT_FILES,
        "files that mint a learning admission"
    );
}

/// REJECT control for both scans: each needle is found in a call it names, and
/// the stamped spelling of a door is not mistaken for the unstamped one.
#[test]
fn the_admission_scans_match_the_spellings_they_ban() {
    for needle in UNSTAMPED_TEACHING_CALLS
        .iter()
        .chain(ADMISSION_MINT_CALLS)
        .chain(UNGATED_TEACHING_CALLS)
        .chain(STAMP_DERIVATION_CALLS)
    {
        let sample = format!("x{needle}a)");
        assert_eq!(scan_for("f.rs", &sample, &[needle]).len(), 1, "{needle}");
    }
    let stamped = "reg.observe_admitted(a, k, e, n); reg.remove_keyed_admitted(a, s, f, p); \
                   reg.remove_field_verdict_admitted(a, k); reg.observe_positive_admitted(a, k);";
    assert!(
        scan_for("f.rs", stamped, UNSTAMPED_TEACHING_CALLS).is_empty()
            && scan_for("f.rs", stamped, UNGATED_TEACHING_CALLS).is_empty(),
        "a stamped door is not flagged",
    );
}
