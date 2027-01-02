// What a request that tests a remembered refusal again leaves behind: the
// repair record, the counters, the wire finding and its warning, and the
// verdict itself. A retest comes from the cadence of an acting verdict (the
// field is restored) or from a verdict that lapsed.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

mod retest {
    use super::*;

    use crate::wire_check_state::FieldRepairOutcome;

    const LANE: &str = "p0#acme-chat-1";
    const FIELD: &str = "temperature";
    const NOT_REPAIRED: &str = "upstream rejected a request field and it was not repaired";

    fn refuse_sampling(body: &serde_json::Value, _: usize) -> Option<Error> {
        refuse_first_of(&FOUR_KEYS, body)
    }

    /// Hold an acting refusal of `field` on the first seat, its retest due on
    /// the next whole reply.
    fn make_retest_due(router: &Router, field: &str) {
        crate::plant_acting_field_verdict_for_tests(router, LANE, field, 1);
        crate::make_field_canary_due_for_tests(router, LANE, field);
    }

    fn records(
        meta: &crate::router::DispatchMeta,
    ) -> Vec<(&'static str, &'static str, bool, bool)> {
        meta.field_repairs
            .iter()
            .map(|r| (r.action, r.field_path, r.repair_succeeded, r.learned))
            .collect()
    }

    fn warnings(events: &[routectl_testkit::CapturedEvent]) -> usize {
        events
            .iter()
            .filter(|event| event.message == NOT_REPAIRED)
            .count()
    }

    #[tokio::test]
    async fn a_refused_retest_whose_retry_serves_is_recorded_as_repaired() {
        for field in FOUR_KEYS {
            let seat = ChainSeat::new(Egress::OpenAiCompat, refuse_sampling);
            let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
            make_retest_due(&router, field);

            let (done, events) = routectl_testkit::with_capture(Box::pin(
                router.complete_with_options(compat_req(&[field]), RouterOptions::new()),
            ))
            .await;

            assert!(done.result.is_ok(), "{field}");
            let carried: Vec<_> = seat
                .bodies()
                .iter()
                .map(|body| body.get(field).is_some())
                .collect();
            assert_eq!(carried, [true, false], "{field}: premise: a retest");
            assert_eq!(
                records(&done.meta),
                [("field_drop_repair", field, true, true)],
                "{field}",
            );
            assert_eq!(
                rejection_outcomes(&router),
                [FieldRepairOutcome::Repaired],
                "{field}",
            );
            assert_eq!(warnings(&events), 0, "{field}");
            let counters = router.field_repair_counters();
            assert_eq!(
                (
                    counters.repair_attempted,
                    counters.repair_lossy,
                    counters.repair_succeeded,
                    counters.verdicts_learned,
                ),
                (1, 0, 1, 1),
                "{field}",
            );
        }
    }

    /// The retest's own retry decides its record: an answer from a later
    /// attempt or from another target leaves the refusal unrepaired.
    #[tokio::test]
    async fn a_refused_retest_whose_retry_fails_is_recorded_as_not_repaired() {
        fn then_unavailable(_: &serde_json::Value, call: usize) -> Option<Error> {
            Some(if call == 0 {
                compat_rejection(FIELD)
            } else {
                unavailable()
            })
        }
        fn then_unavailable_once(body: &serde_json::Value, call: usize) -> Option<Error> {
            (call < 2).then(|| then_unavailable(body, call)).flatten()
        }
        let cases: [(&str, Respond, &str, bool, usize, bool); 3] = [
            (
                "nothing answers",
                then_unavailable,
                ONE_ATTEMPT,
                false,
                2,
                false,
            ),
            (
                "a later attempt answers",
                then_unavailable_once,
                THREE_ATTEMPTS,
                false,
                3,
                true,
            ),
            (
                "another target answers",
                then_unavailable,
                ONE_ATTEMPT,
                true,
                2,
                true,
            ),
        ];
        for (name, respond, retry, has_fallback, calls, served) in cases {
            let seat = ChainSeat::new(Egress::OpenAiCompat, respond);
            let fallback = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
            let mut seats = vec![(OPENAI_COMPAT_TOML, &seat)];
            if has_fallback {
                seats.push((OPENAI_COMPAT_TOML, &fallback));
            }
            let router = chain_router(&seats, retry);
            make_retest_due(&router, FIELD);

            let (done, events) = routectl_testkit::with_capture(Box::pin(
                router.complete_with_options(compat_req(&[FIELD]), RouterOptions::new()),
            ))
            .await;

            assert_eq!(done.result.is_ok(), served, "{name}");
            assert_eq!(seat.calls(), calls, "{name}: premise");
            assert_eq!(fallback.calls(), usize::from(has_fallback), "{name}");
            assert_eq!(
                records(&done.meta),
                [("field_drop_repair", FIELD, false, false)],
                "{name}",
            );
            assert_eq!(
                rejection_outcomes(&router),
                [FieldRepairOutcome::Unrepaired],
                "{name}",
            );
            assert_eq!(warnings(&events), 1, "{name}");
            assert_eq!(router.field_repair_counters().repair_succeeded, 0, "{name}");
            assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}: kept");
        }
    }

    /// A lapsed refusal is tested again by the next request, whole or
    /// streamed, for every kind of repair.
    #[tokio::test]
    async fn a_refused_retest_of_a_lapsed_verdict_is_recorded_as_repaired() {
        fn refuse_caller(body: &serde_json::Value, _: usize) -> Option<Error> {
            body.pointer("/messages/1/content/0/caller").map(|_| {
                anthropic_rejection("messages.1.content.0.caller: Extra inputs are not permitted")
            })
        }
        type Case = (
            &'static str,
            Egress,
            &'static str,
            Respond,
            ChatRequest,
            FieldRepairOutcome,
        );
        let adaptive = Some(json!({"type": "adaptive"}));
        let mut member = crate::router::field_repair::generic_tests::caller_req();
        member.model = ALIAS.into();
        let cases: [Case; 4] = [
            (
                "removal",
                Egress::OpenAiCompat,
                OPENAI_COMPAT_TOML,
                refuse_sampling,
                compat_req(&[FIELD]),
                FieldRepairOutcome::Repaired,
            ),
            (
                "thinking type and limit",
                Egress::Anthropic,
                ANTHROPIC_API_TOML,
                two_key,
                two_key_req(),
                FieldRepairOutcome::RepairedLossy,
            ),
            (
                "effort",
                Egress::Anthropic,
                ANTHROPIC_API_TOML,
                refuse_xhigh,
                effort_req("xhigh", adaptive),
                FieldRepairOutcome::RepairedLossy,
            ),
            (
                "member",
                Egress::Anthropic,
                ANTHROPIC_API_TOML,
                refuse_caller,
                member,
                FieldRepairOutcome::Repaired,
            ),
        ];
        for (kind, egress, provider_toml, respond, req, outcome) in cases {
            for surface in SURFACES {
                let name = format!("{kind} {surface:?}");
                let seat = ChainSeat::new(egress, respond);
                let router = chain_router(&[(provider_toml, &seat)], ONE_ATTEMPT);
                let send = || async {
                    match surface {
                        Surface::Whole => {
                            let done = router
                                .complete_with_options(req.clone(), RouterOptions::new())
                                .await;
                            (done.result.is_ok(), done.meta)
                        }
                        Surface::Streamed => {
                            let done = router
                                .stream_with_options(req.clone(), RouterOptions::new())
                                .await;
                            (done.result.is_ok(), done.meta)
                        }
                    }
                };
                let (served, learned) = Box::pin(send()).await;
                assert!(served, "{name}: premise");
                let refusals = learned.learned_capabilities.len();
                assert!(refusals > 0, "{name}: premise: learned");
                for event in &learned.learned_capabilities {
                    assert!(
                        router.learned_registry().expire_keyed(
                            &event.state_key,
                            &event.capability_key,
                            &event.provider_kind,
                            std::time::Instant::now(),
                        ),
                        "{name}: premise: lapsed",
                    );
                }

                let ((served, meta), events) =
                    routectl_testkit::with_capture(Box::pin(send())).await;

                assert!(served, "{name}");
                let bodies = seat.bodies();
                assert_eq!(bodies.len(), 2 * (refusals + 1), "{name}: refused again");
                assert_eq!(bodies[refusals + 1], bodies[0], "{name}: sent as asked");
                assert_eq!(meta.field_repairs.len(), refusals, "{name}");
                assert!(
                    meta.field_repairs
                        .iter()
                        .all(|r| r.repair_succeeded && r.learned),
                    "{name}: {:?}",
                    meta.field_repairs,
                );
                assert_eq!(
                    rejection_outcomes(&router),
                    vec![outcome; 2 * refusals],
                    "{name}",
                );
                assert_eq!(warnings(&events), 0, "{name}");
            }
        }
    }

    /// Whether the verdict lapses between the retest's planning and the
    /// admission of the ordinary repair, and whether another request then
    /// holds that repair's slot.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Lapse {
        No,
        SlotFree,
        SlotHeld,
    }

    /// Mutation check: ask for the admission of a row pre-flight handled -> red
    /// (the refused lapse rows leave no record of the retest).
    #[tokio::test]
    async fn a_verdict_that_lapses_under_its_retest_is_settled_by_the_retest_alone() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        fn accept(_: &serde_json::Value, _: usize) -> Option<Error> {
            None
        }
        async fn run(
            respond: Respond,
            lapse: Lapse,
            at_read: usize,
        ) -> (usize, bool, usize, Vec<bool>) {
            let seat = ChainSeat::new(Egress::OpenAiCompat, respond);
            let router = Arc::new(chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT));
            make_retest_due(&router, FIELD);
            let reads = Arc::new(AtomicUsize::new(0));
            let hook = {
                let (router, reads) = (Arc::clone(&router), Arc::clone(&reads));
                move || {
                    let read = reads.fetch_add(1, Ordering::SeqCst) + 1;
                    if lapse == Lapse::No || read != at_read {
                        return;
                    }
                    let now = std::time::Instant::now();
                    assert!(router.learned_registry().expire_keyed(
                        LANE,
                        &key(FIELD),
                        "openai-compat",
                        now,
                    ));
                    if lapse == Lapse::SlotHeld {
                        let lane = crate::StateKey::parse(LANE).expect("a lane");
                        let field = crate::field_verdict::FieldVerdictKey::new(
                            &lane,
                            FIELD,
                            "openai-compat",
                        )
                        .expect("a key");
                        let held = router.field_verdicts().admit_provisional(
                            &field,
                            "https://example.test/v1",
                            router.registry_generation(),
                            now,
                        );
                        assert!(matches!(
                            held,
                            crate::field_verdict::FieldAdmission::Admitted(_)
                        ));
                        // The other request outlives this one.
                        std::mem::forget(held);
                    }
                }
            };
            let interposed = crate::field_verdict::eligibility_interpose::install(hook);
            let done = router
                .complete_with_options(compat_req(&[FIELD]), RouterOptions::new())
                .await;
            drop(interposed);
            assert!(done.result.is_ok(), "{lapse:?}");
            assert!(
                done.meta
                    .field_preflight
                    .iter()
                    .any(|record| record.reason == "canary_restored"),
                "{lapse:?}: premise: the request is the retest",
            );
            let outcome = router
                .field_verdicts()
                .canaries()
                .snapshot(
                    &crate::field_verdict::FieldVerdictKey::new(
                        &crate::StateKey::parse(LANE).expect("a lane"),
                        FIELD,
                        "openai-compat",
                    )
                    .expect("a key"),
                )
                .and_then(|state| state.last_outcome);
            assert_eq!(
                outcome == Some(crate::field_canary::CanaryOutcome::Confirmed),
                seat.calls() == 2,
                "{lapse:?}: a refused retest confirms, an accepted one does not",
            );
            (
                reads.load(Ordering::SeqCst),
                done.meta.cleared_capabilities.is_empty(),
                router.field_verdicts().snapshot_len(),
                seat.bodies()
                    .iter()
                    .map(|body| body.get(FIELD).is_some())
                    .collect(),
            )
        }

        // The planner's own read is the last one of an undisturbed request.
        let (planning_read, ..) = run(accept, Lapse::No, 0).await;
        for lapse in [Lapse::No, Lapse::SlotFree, Lapse::SlotHeld] {
            let (_, kept, resident, carried) = run(refuse_sampling, lapse, planning_read).await;
            assert_eq!(carried, [true, false], "{lapse:?}: refused, then repaired");
            assert!(
                kept,
                "{lapse:?}: a success without the field clears nothing"
            );
            assert_eq!(resident, 1, "{lapse:?}: still remembered");

            let (_, kept, resident, carried) = run(accept, lapse, planning_read).await;
            assert_eq!(carried, [true], "{lapse:?}: accepted");
            assert!(!kept, "{lapse:?}: an accepted field clears the verdict");
            assert_eq!(resident, 0, "{lapse:?}: forgotten");
        }
    }
}
