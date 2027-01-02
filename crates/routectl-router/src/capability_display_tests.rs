//! The display projections of the seam's display mode: one row per tier and
//! polarity, pinning the verdict token, polarity, source tag and shown layer
//! a read-only surface renders next to the action the seam decided. The
//! action itself is pinned against dispatch by the walk and withheld-beta
//! parity tests; here it rides along so a shown signal that does not act (an
//! advisory or uncorroborated negative, the kill switch off) is visibly
//! distinct from the tier that decided.

use super::*;

use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, Verdict};

use crate::capability_precedence::{
    ACTION_ALLOW, ACTION_DROP, ACTION_NONE, ACTION_REPROBE, ACTION_ROUTE_AWAY, ACTION_STRIP,
    ACTION_WITHHOLD, CellContext, DisplayInputs, Layer, LearnedInput, SeedCell, resolve_display,
};
use crate::override_registry::OverrideVerdict;

const ROUTE_AWAY: Option<OverrideVerdict> = Some(OverrideVerdict::RouteAway);
const FORCE: Option<OverrideVerdict> = Some(OverrideVerdict::ForceSupported);
const WITHHOLD: Option<SeedCell> = Some(SeedCell::Withhold);
const CLEARED: Option<SeedCell> = Some(SeedCell::Cleared);

const FEATURE: CellContext = CellContext::from_facts(true, false, false, true);
const DROPPABLE: CellContext = CellContext::from_facts(true, false, true, true);
const FEATURE_OFF: CellContext = CellContext::from_facts(false, false, false, true);
const BETA: CellContext = CellContext::from_facts(true, true, true, true);
const BETA_OFF: CellContext = CellContext::from_facts(false, true, true, true);
const BETA_UNREPRESENTABLE: CellContext = CellContext::from_facts(true, true, true, false);

const fn acting(phase: FailurePhase, source: EvidenceSource) -> Option<LearnedInput> {
    Some(LearnedInput::Acting {
        phase,
        tier: SignalTier::SelfIdentifying,
        source,
    })
}

const LIVE_F1: Option<LearnedInput> = acting(FailurePhase::F1, EvidenceSource::Live);
const LIVE_F2: Option<LearnedInput> = acting(FailurePhase::F2, EvidenceSource::Live);
const LIVE_F3: Option<LearnedInput> = acting(FailurePhase::F3, EvidenceSource::Live);
const PROBE_F1: Option<LearnedInput> = acting(FailurePhase::F1, EvidenceSource::Probe);
const LAPSED: Option<LearnedInput> = Some(LearnedInput::Lapsed {
    source: EvidenceSource::Live,
});
const VERIFIED: Option<LearnedInput> = Some(LearnedInput::Verified {
    source: EvidenceSource::Live,
});
const VERIFIED_PROBE: Option<LearnedInput> = Some(LearnedInput::Verified {
    source: EvidenceSource::Probe,
});
const UNCORROBORATED: Option<LearnedInput> = Some(LearnedInput::Uncorroborated {
    source: EvidenceSource::Live,
});

const fn inputs(ctx: CellContext) -> DisplayInputs {
    DisplayInputs {
        pinned: false,
        override_verdict: None,
        learned: None,
        refusal_answer: None,
        seed: None,
        ctx,
    }
}

const BROKEN_TOKEN: &str = Verdict::LearnedBroken(FailurePhase::F1).as_str();
const VERIFIED_TOKEN: &str = Verdict::VerifiedWorking.as_str();
const CLEARED_TOKEN: &str = Verdict::Cleared.as_str();
const UNKNOWN: &str = Verdict::Unknown.as_str();

type Projection = (
    &'static str,
    Option<bool>,
    Option<&'static str>,
    Option<Layer>,
    &'static str,
);

#[test]
#[rustfmt::skip]
fn each_tier_projects_its_verdict_source_and_layer() {
    let rows: &[(&str, DisplayInputs, Projection)] = &[
        // --- operator tiers ---
        ("a pinned beta flag shows the pin over a learned negative",
         DisplayInputs { pinned: true, learned: LIVE_F1, seed: WITHHOLD, ..inputs(BETA) },
         (FORCED_SUPPORTED, Some(true), Some(SOURCE_PIN), Some(Layer::Pin), ACTION_ALLOW)),
        ("a pin beats representability",
         DisplayInputs { pinned: true, ..inputs(BETA_UNREPRESENTABLE) },
         (FORCED_SUPPORTED, Some(true), Some(SOURCE_PIN), Some(Layer::Pin), ACTION_ALLOW)),
        ("an unrepresentable beta flag shows representability over force_supported",
         DisplayInputs { override_verdict: FORCE, ..inputs(BETA_UNREPRESENTABLE) },
         (VERDICT_UNREPRESENTABLE, Some(false), Some(SOURCE_REPRESENTABILITY),
          Some(Layer::Representability), ACTION_WITHHOLD)),
        ("a route-away override beats an acting negative",
         DisplayInputs { override_verdict: ROUTE_AWAY, learned: LIVE_F1, ..inputs(FEATURE) },
         (FORCED_UNSUPPORTED, Some(false), Some(SOURCE_OVERRIDE), Some(Layer::Override), ACTION_DROP)),
        ("a route-away override beats a verified positive",
         DisplayInputs { override_verdict: ROUTE_AWAY, learned: VERIFIED, ..inputs(FEATURE) },
         (FORCED_UNSUPPORTED, Some(false), Some(SOURCE_OVERRIDE), Some(Layer::Override), ACTION_DROP)),
        ("a route-away override acts with the kill switch off",
         DisplayInputs { override_verdict: ROUTE_AWAY, ..inputs(FEATURE_OFF) },
         (FORCED_UNSUPPORTED, Some(false), Some(SOURCE_OVERRIDE), Some(Layer::Override), ACTION_DROP)),
        ("a route-away override withholds a beta flag",
         DisplayInputs { override_verdict: ROUTE_AWAY, ..inputs(BETA) },
         (FORCED_UNSUPPORTED, Some(false), Some(SOURCE_OVERRIDE), Some(Layer::Override), ACTION_WITHHOLD)),
        ("force_supported masks a negative",
         DisplayInputs { override_verdict: FORCE, learned: LIVE_F1, ..inputs(FEATURE) },
         (FORCED_SUPPORTED, Some(true), Some(SOURCE_OVERRIDE), Some(Layer::Override), ACTION_ALLOW)),
        ("force_supported sends over the seed",
         DisplayInputs { override_verdict: FORCE, seed: WITHHOLD, ..inputs(BETA) },
         (FORCED_SUPPORTED, Some(true), Some(SOURCE_OVERRIDE), Some(Layer::Override), ACTION_ALLOW)),
        // --- learned ---
        ("a non-droppable F1 negative routes away",
         DisplayInputs { learned: LIVE_F1, ..inputs(FEATURE) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_ROUTE_AWAY)),
        ("an F2 negative never strips",
         DisplayInputs { learned: LIVE_F2, ..inputs(DROPPABLE) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_ROUTE_AWAY)),
        ("a droppable F1 negative strips",
         DisplayInputs { learned: LIVE_F1, ..inputs(DROPPABLE) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_STRIP)),
        ("a probe negative is tagged probe",
         DisplayInputs { learned: PROBE_F1, ..inputs(FEATURE) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_PROBE), Some(Layer::Learned), ACTION_ROUTE_AWAY)),
        ("a verified positive allows",
         DisplayInputs { learned: VERIFIED, ..inputs(FEATURE) },
         (VERIFIED_TOKEN, Some(true), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_ALLOW)),
        ("a probe positive is tagged probe",
         DisplayInputs { learned: VERIFIED_PROBE, ..inputs(FEATURE) },
         (VERIFIED_TOKEN, Some(true), Some(SOURCE_PROBE), Some(Layer::Learned), ACTION_ALLOW)),
        ("a lapsed negative re-probes",
         DisplayInputs { learned: LAPSED, ..inputs(DROPPABLE) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_REPROBE)),
        ("a learned beta negative withholds over a cleared seed",
         DisplayInputs { learned: LIVE_F1, seed: CLEARED, ..inputs(BETA) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_WITHHOLD)),
        ("a learned beta positive sends over the seed",
         DisplayInputs { learned: VERIFIED, seed: WITHHOLD, ..inputs(BETA) },
         (VERIFIED_TOKEN, Some(true), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_ALLOW)),
        // --- a shown learned signal with no opinion ---
        ("an advisory live F3 negative is shown with no action",
         DisplayInputs { learned: LIVE_F3, ..inputs(FEATURE) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_NONE)),
        ("an uncorroborated negative is shown while the seed decides",
         DisplayInputs { learned: UNCORROBORATED, seed: WITHHOLD, ..inputs(BETA) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_WITHHOLD)),
        ("the kill switch off shows a negative that takes no action",
         DisplayInputs { learned: LIVE_F1, ..inputs(FEATURE_OFF) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_NONE)),
        // --- seed ---
        ("the seed withholds",
         DisplayInputs { seed: WITHHOLD, ..inputs(BETA) },
         (BROKEN_TOKEN, Some(false), Some(SOURCE_SEED), Some(Layer::Seed), ACTION_WITHHOLD)),
        ("a cleared seed sends",
         DisplayInputs { seed: CLEARED, ..inputs(BETA) },
         (CLEARED_TOKEN, Some(true), Some(SOURCE_SEED), Some(Layer::Seed), ACTION_ALLOW)),
        ("the seed withholds with the kill switch off",
         DisplayInputs { seed: WITHHOLD, learned: VERIFIED, ..inputs(BETA_OFF) },
         (VERIFIED_TOKEN, Some(true), Some(SOURCE_LIVE), Some(Layer::Learned), ACTION_WITHHOLD)),
        // --- no signal ---
        ("no signal is unknown", inputs(FEATURE),
         (UNKNOWN, None, None, None, ACTION_NONE)),
        ("an unseeded beta key with no signal is unknown", inputs(BETA),
         (UNKNOWN, None, None, None, ACTION_NONE)),
    ];
    for (name, display_inputs, expected) in rows {
        let resolution = resolve_display(*display_inputs);

        assert_eq!(
            (
                resolution.display_verdict(),
                resolution.display_supported(),
                resolution.display_source(),
                resolution.display_layer(),
                resolution.as_str(),
            ),
            *expected,
            "{name}"
        );
    }
}

const ON: [CellContext; 2] = [FEATURE, BETA];
const OFF: [CellContext; 2] = [FEATURE_OFF, BETA_OFF];

/// One learned input's expected projection in every cell context:
/// (verdict, supported, source, evidence, actions on [feature, beta] with the
/// kill switch on, actions on [feature, beta] with it off).
type LearnedRow = (
    &'static str,
    LearnedInput,
    (&'static str, bool, &'static str, &'static str),
    [&'static str; 2],
    [&'static str; 2],
);

const fn negative(phase: FailurePhase, tier: SignalTier, source: EvidenceSource) -> LearnedInput {
    LearnedInput::Acting {
        phase,
        tier,
        source,
    }
}

/// Every learned input on a feature and a beta key, with the kill switch on
/// and off: the existing projections keep their literal tokens, and the
/// evidence strength is reported whether or not the signal acts.
#[test]
#[rustfmt::skip]
fn every_learned_input_reports_its_evidence_and_keeps_its_tokens() {
    use EvidenceSource::{Live, Probe};
    use FailurePhase::{F1, F2, F3};
    use SignalTier::{Inferred, SelfIdentifying};
    let rows: &[LearnedRow] = &[
        ("live F1", negative(F1, SelfIdentifying, Live),
         ("broken", false, "live", "authoritative"), ["route_away", "withhold"], ["none", "none"]),
        ("probe F1", negative(F1, SelfIdentifying, Probe),
         ("broken", false, "probe", "authoritative"), ["route_away", "withhold"], ["none", "none"]),
        ("live F2", negative(F2, SelfIdentifying, Live),
         ("broken", false, "live", "authoritative"), ["route_away", "withhold"], ["none", "none"]),
        ("probe F2", negative(F2, Inferred, Probe),
         ("broken", false, "probe", "authoritative"), ["route_away", "withhold"], ["none", "none"]),
        ("live F3 self-identifying", negative(F3, SelfIdentifying, Live),
         ("broken", false, "live", "advisory"), ["none", "none"], ["none", "none"]),
        ("live F3 corroborated inferred", negative(F3, Inferred, Live),
         ("broken", false, "live", "advisory"), ["none", "none"], ["none", "none"]),
        ("probe F3 self-identifying", negative(F3, SelfIdentifying, Probe),
         ("broken", false, "probe", "authoritative"), ["route_away", "withhold"], ["none", "none"]),
        ("probe F3 corroborated inferred", negative(F3, Inferred, Probe),
         ("broken", false, "probe", "authoritative"), ["route_away", "withhold"], ["none", "none"]),
        ("lapsed live", LearnedInput::Lapsed { source: Live },
         ("broken", false, "live", "authoritative"), ["reprobe", "reprobe"], ["none", "none"]),
        ("lapsed probe", LearnedInput::Lapsed { source: Probe },
         ("broken", false, "probe", "authoritative"), ["reprobe", "reprobe"], ["none", "none"]),
        ("verified live", LearnedInput::Verified { source: Live },
         ("verified", true, "live", "verified"), ["allow", "allow"], ["none", "none"]),
        ("verified probe", LearnedInput::Verified { source: Probe },
         ("verified", true, "probe", "verified"), ["allow", "allow"], ["none", "none"]),
        ("uncorroborated live", LearnedInput::Uncorroborated { source: Live },
         ("broken", false, "live", "pending"), ["none", "none"], ["none", "none"]),
        ("uncorroborated probe", LearnedInput::Uncorroborated { source: Probe },
         ("broken", false, "probe", "pending"), ["none", "none"], ["none", "none"]),
    ];
    let keys = ["feature", "beta"];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for &(name, learned, (verdict, supported, source, evidence), on, off) in rows {
        for (switch, contexts, actions) in [("on", ON, on), ("off", OFF, off)] {
            for ((key, ctx), action) in keys.iter().zip(contexts).zip(actions) {
                let resolution =
                    resolve_display(DisplayInputs { learned: Some(learned), ..inputs(ctx) });
                let label = format!("{name}, {key} key, kill switch {switch}");
                got.push((
                    label.clone(),
                    resolution.display_verdict(),
                    resolution.display_supported(),
                    resolution.display_source(),
                    resolution.display_layer().map(Layer::as_str),
                    resolution.as_str(),
                    resolution.display_evidence(),
                ));
                want.push((
                    label,
                    verdict,
                    Some(supported),
                    Some(source),
                    Some("learned"),
                    action,
                    Some(evidence),
                ));
            }
        }
    }

    assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
}

/// The evidence tokens are the panel vocabulary the surfaces render.
#[test]
fn evidence_tokens_keep_their_values() {
    assert_eq!(
        [
            EVIDENCE_PENDING,
            EVIDENCE_ADVISORY,
            EVIDENCE_AUTHORITATIVE,
            EVIDENCE_VERIFIED
        ],
        ["pending", "advisory", "authoritative", "verified"]
    );
}

/// A cell whose shown signal is not learned reports no evidence, even with a
/// learned entry resident beneath it.
#[test]
#[rustfmt::skip]
fn a_cell_shown_by_another_tier_reports_no_evidence() {
    let rows: &[(&str, DisplayInputs)] = &[
        ("a pinned beta flag over an acting negative",
         DisplayInputs { pinned: true, learned: LIVE_F1, ..inputs(BETA) }),
        ("a pinned beta flag over an advisory negative",
         DisplayInputs { pinned: true, learned: LIVE_F3, ..inputs(BETA) }),
        ("an unrepresentable beta flag over a verified positive",
         DisplayInputs { learned: VERIFIED, ..inputs(BETA_UNREPRESENTABLE) }),
        ("a route-away override over an advisory negative",
         DisplayInputs { override_verdict: ROUTE_AWAY, learned: LIVE_F3, ..inputs(FEATURE) }),
        ("a route-away override over a pending negative, kill switch off",
         DisplayInputs { override_verdict: ROUTE_AWAY, learned: UNCORROBORATED, ..inputs(FEATURE_OFF) }),
        ("force_supported over an acting negative",
         DisplayInputs { override_verdict: FORCE, learned: LIVE_F1, ..inputs(FEATURE) }),
        ("force_supported over a lapsed negative on a beta flag",
         DisplayInputs { override_verdict: FORCE, learned: LAPSED, ..inputs(BETA) }),
        ("a withholding seed alone", DisplayInputs { seed: WITHHOLD, ..inputs(BETA) }),
        ("a cleared seed alone", DisplayInputs { seed: CLEARED, ..inputs(BETA) }),
        ("no signal on a feature key", inputs(FEATURE)),
        ("no signal on a beta key", inputs(BETA)),
    ];
    for (name, display_inputs) in rows {
        let resolution = resolve_display(*display_inputs);

        assert_ne!(resolution.display_layer(), Some(Layer::Learned), "premise: {name}");
        assert_eq!(resolution.display_evidence(), None, "{name}");
    }
}

/// A learned registry driven through its public doors, read back the way a
/// display surface reads it: snapshot, then [`LearnedInput::from_entry`],
/// then [`resolve_display`].
mod registry_sequence {
    use std::time::{Duration, Instant};

    use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};

    use super::{FEATURE, inputs};
    use crate::capability_precedence::{DisplayInputs, LearnedInput, resolve_display};
    use crate::learned_capability::{
        DEFAULT_MAX_ENTRIES, LearnKey, LearnedCapabilityRegistry, NegativeEvidence,
    };

    const LANE: &str = "p1#wire-1";
    const CAPABILITY: &str = "web_search";
    const KIND: &str = "openai-compat";

    fn registry() -> LearnedCapabilityRegistry {
        LearnedCapabilityRegistry::new(
            Duration::from_hours(48),
            Duration::from_hours(1),
            DEFAULT_MAX_ENTRIES,
        )
    }

    fn observe(
        reg: &LearnedCapabilityRegistry,
        phase: FailurePhase,
        tier: SignalTier,
        source: EvidenceSource,
        at: Instant,
    ) {
        let stored = reg.observe(
            LearnKey {
                state_key: LANE,
                feature_key_raw: CAPABILITY,
                provider_kind: KIND,
            },
            NegativeEvidence {
                tier,
                phase,
                source,
                evidence_class: None,
            },
            at,
        );
        assert!(stored.is_some(), "premise: the observation was admitted");
    }

    fn observe_positive(reg: &LearnedCapabilityRegistry, at: Instant) {
        reg.observe_positive(LANE, CAPABILITY, KIND, EvidenceSource::Live, None, at);
    }

    /// The lane cell's evidence and action token as a display surface reads it.
    fn evidence(
        reg: &LearnedCapabilityRegistry,
        now: Instant,
    ) -> (Option<&'static str>, &'static str) {
        let learned = reg
            .snapshot()
            .iter()
            .find(|entry| entry.state_key == LANE && entry.feature_key == CAPABILITY)
            .and_then(|entry| LearnedInput::from_entry(entry, now));
        let resolution = resolve_display(DisplayInputs {
            learned,
            ..inputs(FEATURE)
        });
        (resolution.display_evidence(), resolution.as_str())
    }

    #[test]
    fn a_live_suspicion_strengthens_from_pending_to_advisory_to_authoritative() {
        // Arrange
        let reg = registry();
        let start = Instant::now();
        let mut got = Vec::new();

        // Act
        observe(
            &reg,
            FailurePhase::F3,
            SignalTier::Inferred,
            EvidenceSource::Live,
            start,
        );
        got.push(("one live F3 inferred", evidence(&reg, start)));
        let second = start + Duration::from_mins(10);
        observe(
            &reg,
            FailurePhase::F3,
            SignalTier::Inferred,
            EvidenceSource::Live,
            second,
        );
        got.push(("two within the window", evidence(&reg, second)));
        let third = second + Duration::from_mins(10);
        observe(
            &reg,
            FailurePhase::F1,
            SignalTier::SelfIdentifying,
            EvidenceSource::Live,
            third,
        );
        got.push(("then F1 self-identifying", evidence(&reg, third)));

        // Assert
        assert_eq!(
            got,
            [
                ("one live F3 inferred", (Some("pending"), "none")),
                ("two within the window", (Some("advisory"), "none")),
                (
                    "then F1 self-identifying",
                    (Some("authoritative"), "route_away")
                ),
            ]
        );
    }

    #[test]
    fn a_live_positive_after_an_advisory_suspicion_reads_verified() {
        // Arrange
        let reg = registry();
        let start = Instant::now();
        let second = start + Duration::from_mins(10);
        observe(
            &reg,
            FailurePhase::F3,
            SignalTier::Inferred,
            EvidenceSource::Live,
            start,
        );
        observe(
            &reg,
            FailurePhase::F3,
            SignalTier::Inferred,
            EvidenceSource::Live,
            second,
        );
        assert_eq!(
            evidence(&reg, second),
            (Some("advisory"), "none"),
            "premise"
        );

        // Act
        let later = second + Duration::from_mins(10);
        observe_positive(&reg, later);

        // Assert
        assert_eq!(evidence(&reg, later), (Some("verified"), "allow"));
    }

    #[test]
    fn a_probe_confirmed_negative_stays_authoritative() {
        // Arrange
        let start = Instant::now();
        let confirmed_at = start + Duration::from_mins(10);
        let later = confirmed_at + Duration::from_mins(10);
        let probe_confirmed = || {
            let reg = registry();
            for at in [start, confirmed_at] {
                observe(
                    &reg,
                    FailurePhase::F3,
                    SignalTier::Inferred,
                    EvidenceSource::Probe,
                    at,
                );
            }
            reg
        };
        let suspected = probe_confirmed();
        let positive = probe_confirmed();

        // Act
        let alone = evidence(&probe_confirmed(), confirmed_at);
        observe(
            &suspected,
            FailurePhase::F3,
            SignalTier::Inferred,
            EvidenceSource::Live,
            later,
        );
        observe_positive(&positive, later);

        // Assert
        let authoritative = (Some("authoritative"), "route_away");
        assert_eq!(
            [
                alone,
                evidence(&suspected, later),
                evidence(&positive, later)
            ],
            [authoritative; 3],
            "probe-confirmed alone, then a live F3 suspicion, then a live positive"
        );
    }
}

mod labels {
    use routectl_core::capability::WELL_KNOWN_CAPABILITY_KEYS;

    use super::capability_label;
    use crate::beta_capability::beta_capability_key;
    use crate::field_capability::field_capability_key;

    fn is_ascii_sentence_case(label: &str) -> bool {
        let mut chars = label.chars();
        label.is_ascii()
            && chars.next().is_some_and(|c| c.is_ascii_uppercase())
            && chars.all(|c| !c.is_ascii_uppercase())
    }

    /// The key with its underscores spaced and the namespace prefix kept:
    /// the form a surface showed before any label existed.
    fn spaced(key: &str) -> String {
        key.replace('_', " ")
    }

    #[test]
    fn the_max_tokens_field_key_reads_output_limit() {
        // Arrange
        let key = field_capability_key("max_tokens").expect("a qualified path");

        // Act
        let label = capability_label(&key);

        // Assert
        assert_eq!(label, "Output limit");
    }

    #[test]
    fn the_model_key_reads_model_access() {
        assert_eq!(
            capability_label(routectl_core::capability::MODEL_ACCESS),
            "Model access"
        );
    }

    #[test]
    fn every_well_known_key_has_an_approved_sentence_case_label() {
        for key in WELL_KNOWN_CAPABILITY_KEYS {
            let label = capability_label(key);
            assert_ne!(label, spaced(key), "{key} has no approved label");
            assert!(is_ascii_sentence_case(&label), "{key} -> {label:?}");
        }
    }

    #[test]
    fn approved_labels_are_distinct_across_well_known_keys() {
        let mut labels: Vec<String> = WELL_KNOWN_CAPABILITY_KEYS
            .iter()
            .map(|key| capability_label(key))
            .collect();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), WELL_KNOWN_CAPABILITY_KEYS.len());
    }

    #[test]
    fn a_key_without_an_approved_label_keeps_the_spaced_fallback() {
        let unmapped_field = field_capability_key("response_format").expect("a qualified path");
        let unmapped_effort =
            field_capability_key("output_config.effort.ultra_high").expect("a qualified path");
        let beta = beta_capability_key("token_efficient-tools-2025-02-19").expect("a flag");
        let cases = [
            ("unknown bare key", "next_gen_tool".to_string()),
            ("unmapped field key", unmapped_field),
            ("unmapped effort level", unmapped_effort),
            ("beta flag key", beta),
        ];
        for (name, key) in cases {
            assert_eq!(capability_label(&key), spaced(&key), "{name}");
        }
        assert_eq!(capability_label("next_gen_tool"), "next gen tool");
    }

    #[test]
    fn a_closed_table_path_outside_the_field_namespace_is_not_labelled() {
        // A bare path is not a field key; only the minted key earns the label.
        assert_eq!(capability_label("max_tokens"), "max tokens");
    }
}
