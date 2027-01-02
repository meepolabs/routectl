//! Which evidence may replace which on one learned lane, driven through real
//! dispatches on the scripted provider of the parent module.
//!
//! - A success replaces a live suspicion only when it began after the
//!   suspicion landed: a completion held across the suspicion leaves it
//!   resident. Ordering comes from the held reply, never from wall time.
//! - A success never replaces an explicit or probe-confirmed negative, and a
//!   weak absence never demotes a verified capability, while an explicit
//!   rejection does.
//! - Another lane, an operator override and a disabled subsystem keep their
//!   own answers.
//!
//! Every row reads back the resident entry, the dispatch-path decision, the
//! chain filter, the shared display resolution and the events that rode out
//! on the final dispatch.

use super::*;

use crate::capability_precedence::{CellContext, DisplayInputs, LearnedInput, resolve_display};
use crate::learned_capability::{LearnKey, NegativeEvidence};

/// The display resolution of `capability` on [`LANE`]: (deciding layer,
/// shown verdict, shown source, action token).
type Display = (
    Option<&'static str>,
    &'static str,
    Option<&'static str>,
    &'static str,
);

fn display(router: &Router, capability: &str) -> Display {
    let now = Instant::now();
    let learned = router
        .learned_capabilities
        .snapshot()
        .iter()
        .find(|e| e.state_key == LANE && e.feature_key == capability)
        .and_then(|entry| LearnedInput::from_entry(entry, now));
    let resolution = resolve_display(DisplayInputs {
        pinned: false,
        override_verdict: router.override_registry.resolve(
            "p1",
            "m1",
            capability,
            kind_of(capability),
        ),
        learned,
        refusal_answer: None,
        seed: None,
        ctx: CellContext::for_lane(&router.config, "p1", "wire-1", capability),
    });
    (
        resolution.layer().map(|layer| layer.as_str()),
        resolution.display_verdict(),
        resolution.display_source(),
        resolution.as_str(),
    )
}

/// One row's whole readback, compared at once so a table reports every row.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    outcome: Outcome,
    display: Display,
}

fn seen(router: &Router, got: Readback, capability: &str) -> Seen {
    Seen {
        outcome: got.into(),
        display: display(router, capability),
    }
}

/// A resident live F3 suspicion that routes nothing: what a held success
/// must leave behind, and what a suspicion alone shows.
fn advisory(observed: Vec<ObservationDirection>) -> Seen {
    Seen {
        outcome: Outcome {
            learned: vec![],
            observed,
            resident: Some((
                Verdict::LearnedBroken(FailurePhase::F3),
                FailurePhase::F3,
                SignalTier::Inferred,
                EvidenceSource::Live,
            )),
            decision: RoutingDecision::Allow,
            filtered: names(HEAD_KEPT),
        },
        display: (None, "broken", Some("live"), "none"),
    }
}

fn verified(observed: Vec<ObservationDirection>) -> Seen {
    Seen {
        outcome: Outcome {
            learned: vec![],
            observed,
            resident: Some((
                Verdict::VerifiedWorking,
                FailurePhase::F3,
                SignalTier::SelfIdentifying,
                EvidenceSource::Live,
            )),
            decision: RoutingDecision::Allow,
            filtered: names(HEAD_KEPT),
        },
        display: (Some("learned"), "verified", Some("live"), "allow"),
    }
}

/// An acting self-identifying negative in `phase` from `source`.
fn route_away(
    phase: FailurePhase,
    source: EvidenceSource,
    learned: Vec<(FailurePhase, SignalTier)>,
) -> Seen {
    Seen {
        outcome: Outcome {
            learned,
            observed: vec![],
            resident: Some((
                Verdict::LearnedBroken(phase),
                phase,
                SignalTier::SelfIdentifying,
                source,
            )),
            decision: RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase,
            },
            filtered: names(DEMOTED),
        },
        display: (
            Some("learned"),
            "broken",
            Some(source.as_str()),
            "route_away",
        ),
    }
}

// --- held completion ------------------------------------------------------

/// Where the held counted-search success is admitted relative to the prose
/// replies that record the suspicion.
#[derive(Debug, Clone, Copy)]
enum Admitted {
    /// Admitted first, released only after every suspicion has landed.
    BeforeTheSuspicion,
    /// Admitted after the suspicion landed, then released.
    AfterTheSuspicion,
}

/// Dispatch `prior` prose replies and one held counted-search success to a
/// forced-search request, in the order `admitted` names, and read the lane
/// back after the held reply is released.
async fn held_success(admitted: Admitted, prior: usize) -> Seen {
    let hold = Arc::new(Hold::default());
    let held = Step::Held(hold.clone(), Box::new(searched()));
    let prose_steps = vec![Step::Serve(Box::new(prose())); prior];
    let steps = match admitted {
        Admitted::BeforeTheSuspicion => [vec![held], prose_steps].concat(),
        Admitted::AfterTheSuspicion => [prose_steps, vec![held]].concat(),
    };
    let provider = Scripted::arc(steps);
    let router = router_with(provider.clone(), WEB_SEARCH);
    let dispatch =
        || router.complete_with_options(forced_search_request(), RouterOptions::default());

    let held_dispatch = match admitted {
        Admitted::BeforeTheSuspicion => {
            let suspicions = async {
                hold.entered.notified().await;
                for _ in 0..prior {
                    drop(dispatch().await);
                }
                hold.release.notify_one();
            };
            tokio::join!(dispatch(), suspicions).0
        }
        Admitted::AfterTheSuspicion => {
            for _ in 0..prior {
                drop(dispatch().await);
            }
            hold.release.notify_one();
            dispatch().await
        }
    };

    assert_eq!(provider.remaining(), 0, "premise: every scripted step ran");
    let (entry, decision, filtered) = lane_state(&router, WEB_SEARCH);
    let got = Readback {
        entry,
        decision,
        filtered,
        last_learned: held_dispatch.meta.learned_capabilities,
        last_observed: held_dispatch.meta.capability_observations,
        all_observed: vec![],
    };
    seen(&router, got, WEB_SEARCH)
}

/// A counted-search success admitted before a suspicion and released after it
/// leaves the suspicion resident and rides out no verification; the same
/// success admitted after the suspicion supersedes it. Both arms run on a
/// pending and on a corroborated suspicion.
#[tokio::test]
async fn a_success_supersedes_a_suspicion_only_when_admitted_after_it() {
    // Arrange
    let rows = [
        (Admitted::BeforeTheSuspicion, 1),
        (Admitted::BeforeTheSuspicion, 2),
        (Admitted::AfterTheSuspicion, 1),
        (Admitted::AfterTheSuspicion, 2),
    ];

    // Act
    let mut got = Vec::new();
    for (admitted, prior) in rows {
        got.push((admitted, prior, held_success(admitted, prior).await));
    }

    // Assert
    let want: Vec<_> = rows
        .iter()
        .map(|&(admitted, prior)| {
            let expected = match admitted {
                Admitted::BeforeTheSuspicion => advisory(vec![]),
                Admitted::AfterTheSuspicion => verified(vec![ObservationDirection::Verified]),
            };
            (admitted, prior, expected)
        })
        .collect();
    assert_eq!(
        format!("{got:#?}"),
        format!("{want:#?}"),
        "rows: (admitted, prior suspicions, readback)",
    );
}

// --- authority over a resident verdict --------------------------------------

/// Plant a self-identifying F3 negative from a routectl-issued probe. No
/// production producer mints a probe-sourced negative today, so it is written
/// through the registry's own ungated door, as a replayed probe row is.
fn plant_probe_confirmed_absence(router: &Router) {
    let planted = router.learned_capabilities.observe(
        LearnKey {
            state_key: LANE,
            feature_key_raw: WEB_SEARCH,
            provider_kind: kind_of(WEB_SEARCH),
        },
        NegativeEvidence {
            tier: SignalTier::SelfIdentifying,
            phase: FailurePhase::F3,
            source: EvidenceSource::Probe,
            evidence_class: Some(routectl_core::capability::SEARCH_ABSENT_FORCED),
        },
        Instant::now(),
    );
    assert!(planted.is_some(), "premise: the probe negative was stored");
}

/// What follows the dispatched prefix of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    /// Nothing: the prefix's own readback.
    Nothing,
    /// A counted-search success through the public teaching door. A lane whose
    /// only target holds an acting negative refuses the next dispatch, so a
    /// success can reach the reducer there only on a request admitted
    /// elsewhere; the door mints a stamp later than everything resident, so
    /// only authority can refuse it.
    LaterSuccess,
}

/// Run `steps` on a forced-search request on a router `prepare` seeded, then
/// `then`. Returns the readback and, for a door success, its outcome.
async fn row(prepare: fn(&Router), steps: Vec<Step>, then: Then) -> (Seen, Option<String>) {
    let provider = Scripted::arc(steps);
    let router = router_with(provider.clone(), WEB_SEARCH);
    prepare(&router);
    let mut got = if provider.remaining() == 0 {
        let (entry, decision, filtered) = lane_state(&router, WEB_SEARCH);
        Readback {
            entry,
            decision,
            filtered,
            last_learned: vec![],
            last_observed: vec![],
            all_observed: vec![],
        }
    } else {
        run_on(&router, &provider, forced_search_request(), WEB_SEARCH).await
    };
    let door = match then {
        Then::Nothing => None,
        Then::LaterSuccess => {
            let outcome = router.observe_verified_capability(
                LANE,
                WEB_SEARCH,
                kind_of(WEB_SEARCH),
                EvidenceSource::Live,
                Some(routectl_core::capability::SEARCH_BLOCKS),
                Instant::now(),
            );
            let (entry, decision, filtered) = lane_state(&router, WEB_SEARCH);
            got = Readback {
                entry,
                decision,
                filtered,
                last_learned: vec![],
                last_observed: vec![],
                all_observed: vec![],
            };
            Some(format!("{outcome:?}"))
        }
    };
    (seen(&router, got, WEB_SEARCH), door)
}

/// (name, seeding, steps, then, expected readback)
type AuthorityRow = (&'static str, fn(&Router), Vec<Step>, Then, Seen);

/// A success never clears an explicit or probe-confirmed negative, a weak
/// absence never demotes a verified capability, and an explicit rejection
/// does. The same later success on a live suspicion is the positive control
/// that the door reaches the reducer and may supersede.
#[tokio::test]
async fn evidence_never_weakens_a_verdict_with_more_authority() {
    let serve = |r: fn() -> ChatResponse| Step::Serve(Box::new(r()));
    let reject = || Step::RejectSearch;
    let none = |_: &Router| {};
    let f1 = || vec![(FailurePhase::F1, SignalTier::SelfIdentifying)];
    let suppressed = || Some("Applied { value: SuppressedByNegative, ..".to_string());
    let rows: Vec<AuthorityRow> = vec![
        (
            "suspicion then later success (control)",
            none,
            vec![serve(prose), serve(prose)],
            Then::LaterSuccess,
            verified(vec![]),
        ),
        (
            "probe-confirmed absence alone (control)",
            plant_probe_confirmed_absence,
            vec![],
            Then::Nothing,
            route_away(FailurePhase::F3, EvidenceSource::Probe, vec![]),
        ),
        (
            "probe-confirmed absence then later success",
            plant_probe_confirmed_absence,
            vec![],
            Then::LaterSuccess,
            route_away(FailurePhase::F3, EvidenceSource::Probe, vec![]),
        ),
        (
            "explicit rejection alone (control)",
            none,
            vec![reject()],
            Then::Nothing,
            route_away(FailurePhase::F1, EvidenceSource::Live, f1()),
        ),
        (
            "explicit rejection then later success",
            none,
            vec![reject()],
            Then::LaterSuccess,
            route_away(FailurePhase::F1, EvidenceSource::Live, vec![]),
        ),
        (
            "verified then inferred absence twice",
            none,
            vec![serve(searched), serve(prose), serve(prose)],
            Then::Nothing,
            verified(vec![]),
        ),
        (
            "verified then explicit rejection",
            none,
            vec![serve(searched), reject()],
            Then::Nothing,
            route_away(FailurePhase::F1, EvidenceSource::Live, f1()),
        ),
    ];

    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, prepare, steps, then, expected) in rows {
        let (seen, door) = row(prepare, steps, then).await;
        let door = door.map(|d| {
            if d.starts_with("Applied { value: SuppressedByNegative") {
                "Applied { value: SuppressedByNegative, ..".to_string()
            } else {
                d.split(',').next().unwrap_or_default().to_string()
            }
        });
        got.push((name, seen, door));
        let door_want = match (then, expected.outcome.resident) {
            (Then::Nothing, _) => None,
            (Then::LaterSuccess, Some((Verdict::VerifiedWorking, ..))) => {
                Some("Applied { value: Recorded".to_string())
            }
            (Then::LaterSuccess, _) => suppressed(),
        };
        want.push((name, expected, door_want));
    }
    assert_eq!(format!("{got:#?}"), format!("{want:#?}"));
}

// --- isolation ---------------------------------------------------------------

/// A suspicion on one lane is replaced neither by a rejection nor by a success
/// on another lane of the same provider entry, and each lane keeps its own
/// answer.
#[tokio::test]
async fn another_lane_neither_replaces_nor_inherits_a_suspicion() {
    // Arrange: m1 serves wire-1 (the suspicion), m2 serves wire-2.
    const OTHER: &str = "p1#wire-2";
    let steps = vec![
        Step::Serve(Box::new(prose())),
        Step::Serve(Box::new(prose())),
        Step::RejectSearch,
        Step::Serve(Box::new(prose())),
    ];
    let provider = Scripted::arc(steps);
    let router = router_from(
        kind_of(WEB_SEARCH),
        "[capability]\nenabled = true\n",
        provider.clone(),
        &[("m1", "wire-1"), ("m2", "wire-2")],
    );
    let on = |model: &str| ChatRequest {
        model: model.into(),
        ..forced_search_request()
    };

    // Act: corroborate on wire-1, reject on wire-2, then one more wire-1
    // suspicion after the other lane's rejection.
    for model in ["m1", "m1", "m2", "m1"] {
        drop(
            router
                .complete_with_options(on(model), RouterOptions::default())
                .await,
        );
    }
    assert_eq!(provider.remaining(), 0, "premise: every scripted step ran");
    let lane = |lane| {
        let (entry, decision) = lane_reading(&router, lane, WEB_SEARCH);
        (
            entry.map(|e| (e.verdict, e.phase, e.signal_tier, e.source)),
            decision,
        )
    };

    // Assert
    assert_eq!(
        [lane(LANE), lane(OTHER)],
        [
            (
                Some((
                    Verdict::LearnedBroken(FailurePhase::F3),
                    FailurePhase::F3,
                    SignalTier::Inferred,
                    EvidenceSource::Live,
                )),
                RoutingDecision::Allow,
            ),
            (
                Some((
                    Verdict::LearnedBroken(FailurePhase::F1),
                    FailurePhase::F1,
                    SignalTier::SelfIdentifying,
                    EvidenceSource::Live,
                )),
                RoutingDecision::RouteAway {
                    signal: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F1,
                },
            ),
        ],
    );
}

/// An operator `force_supported` override keeps deciding the cell: the
/// rejection on the masked cell teaches nothing, so the suspicion it would
/// otherwise have replaced stays as it was, shown below the override.
#[tokio::test]
async fn an_operator_override_keeps_the_cell_and_masks_the_rejection() {
    // Arrange
    let steps = vec![
        Step::Serve(Box::new(prose())),
        Step::Serve(Box::new(prose())),
        Step::RejectSearch,
    ];
    let provider = Scripted::arc(steps);
    let router = router_from(
        kind_of(WEB_SEARCH),
        "[capability]\nenabled = true\n[capability.overrides.p1]\nforce_supported = [\"web_search\"]\n",
        provider.clone(),
        &[("m1", "wire-1")],
    );

    // Act
    let got = run_on(&router, &provider, forced_search_request(), WEB_SEARCH).await;
    let got = seen(&router, got, WEB_SEARCH);

    // Assert
    assert_eq!(
        (got.outcome.resident, got.outcome.filtered, got.display),
        (
            Some((
                Verdict::LearnedBroken(FailurePhase::F3),
                FailurePhase::F3,
                SignalTier::Inferred,
                EvidenceSource::Live,
            )),
            names(HEAD_KEPT),
            (
                Some("override"),
                "forced_supported",
                Some("override"),
                "allow"
            ),
        ),
    );
}

/// With learning disabled, neither a suspicion, a rejection nor a success is
/// admitted: nothing resides and nothing rides out.
#[tokio::test]
async fn disabled_learning_admits_no_evidence_in_any_order() {
    // Arrange
    let steps = vec![
        Step::Serve(Box::new(prose())),
        Step::Serve(Box::new(prose())),
        Step::RejectSearch,
        Step::Serve(Box::new(searched())),
    ];
    let provider = Scripted::arc(steps);
    let router = router_from(
        kind_of(WEB_SEARCH),
        "[capability]\nenabled = false\n",
        provider.clone(),
        &[("m1", "wire-1")],
    );

    // Act
    let got = run_on(&router, &provider, forced_search_request(), WEB_SEARCH).await;
    let got = seen(&router, got, WEB_SEARCH);

    // Assert
    assert_eq!(
        (
            got.outcome.resident,
            got.outcome.learned,
            got.outcome.observed,
            router.learned_capabilities.snapshot().len(),
        ),
        (None, vec![], vec![], 0),
    );
}
