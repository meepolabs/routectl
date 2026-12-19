// The reactive field repair with the learned-capability switch off: every
// eligible rejection is still repaired once on the same target with the same
// edit as with learning on, on the complete, pre-content stream and token
// count walks, while no verdict is read to act, claimed, minted, refreshed or
// cleared. Each case runs the same seat and request at both switch positions
// so the enabled row proves the disabled row reached the same gate.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and readers.

/// [`ONE_ATTEMPT`] with the learned-capability switch at `enabled`.
fn learning_toml(enabled: bool) -> String {
    format!("{ONE_ATTEMPT}\n[capability]\nenabled = {enabled}\n")
}

/// The learned lane of the one openai-compat seat [`chain_router`] installs.
const COMPAT_LANE: &str = "p0#acme-chat-1";

fn anthropic_router_learning(seat: &Arc<ChainSeat>, enabled: bool) -> Router {
    anthropic_router(seat, &learning_toml(enabled))
}

/// Whether a repair-outcome `Result` served, without rendering its error.
fn served<T>(result: &Result<T>) -> bool {
    result.is_ok()
}

/// Dispatch `req` on `walk`; the metadata and whether it served. The count
/// is the settling variant, so only the switch decides what it may settle.
async fn on_walk(
    router: &Router,
    walk: Walk,
    req: ChatRequest,
) -> (crate::router::DispatchMeta, bool) {
    match walk {
        Walk::Complete => {
            let done = router
                .complete_with_options(req, RouterOptions::new())
                .await;
            let ok = served(&done.result);
            (done.meta, ok)
        }
        Walk::Stream => {
            let opened = router.stream_with_options(req, RouterOptions::new()).await;
            let ok = match opened.result {
                Ok(body) => body
                    .collect::<Vec<_>>()
                    .await
                    .iter()
                    .all(std::result::Result::is_ok),
                Err(_) => false,
            };
            (opened.meta, ok)
        }
        Walk::Count => {
            let counted = router.count_tokens_with_meta(req).await;
            let ok = served(&counted.result);
            (counted.meta, ok)
        }
    }
}

/// What a disabled dispatch must leave behind: no learn or clear event, no
/// record claiming learning, no verdict staged, and nothing resident.
fn assert_taught_nothing(router: &Router, meta: &crate::router::DispatchMeta, label: &str) {
    assert!(
        meta.learned_capabilities.is_empty(),
        "{label}: no learn event"
    );
    assert!(
        meta.cleared_capabilities.is_empty(),
        "{label}: no clear event"
    );
    assert!(
        meta.field_repairs.iter().all(|record| !record.learned),
        "{label}: no repair record claims learning",
    );
    assert_eq!(
        router.field_repair_counters().verdicts_learned,
        0,
        "{label}: no verdict staged",
    );
    assert_eq!(
        router.field_verdicts().snapshot_len(),
        0,
        "{label}: nothing resident",
    );
}

// ---------------------------------------------------------------------------
// The disabled thinking rewrite and the reported ceiling, on every walk
// ---------------------------------------------------------------------------

/// Two refused fields on one request: the disabled thinking is rewritten to
/// adaptive, then the reported output ceiling clamps max_tokens, and the
/// retry serves, on every walk, with either switch position. Only the enabled
/// row learns.
///
/// Mutation check: restore the early `None` for a disabled switch in
/// `plan_field_carry` -> red on every disabled row (one refused attempt).
#[tokio::test]
async fn a_rewrite_and_a_ceiling_clamp_are_repaired_on_every_walk_with_learning_off() {
    for walk in WALKS {
        for enabled in [true, false] {
            let label = format!("{walk:?} learning enabled={enabled}");
            let seat = ChainSeat::new(Egress::Anthropic, two_key);
            let router = anthropic_router_learning(&seat, enabled);

            let (meta, ok) = on_walk(&router, walk, two_key_req()).await;

            assert!(ok, "{label}: the twice-repaired retry serves");
            assert_two_key_bodies(&seat, &label);
            let records: Vec<(&str, &str, bool)> = meta
                .field_repairs
                .iter()
                .map(|record| (record.field_path, record.action, record.repair_succeeded))
                .collect();
            assert_eq!(
                records,
                vec![
                    (
                        THINKING_DISABLED_PATH,
                        super::super::FIELD_ACTION_REWRITE_REPAIR,
                        true
                    ),
                    (
                        MAX_TOKENS_PATH,
                        super::super::FIELD_ACTION_CEILING_REPAIR,
                        true
                    ),
                ],
                "{label}",
            );
            if enabled {
                assert_two_key_settled(&meta, &label);
                assert_eq!(router.field_verdicts().snapshot_len(), 2, "{label}");
            } else {
                assert_taught_nothing(&router, &meta, &label);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The ranked effort rewrite
// ---------------------------------------------------------------------------

/// An adaptive request's refused `xhigh` is retried at the level the refusal
/// lists, with either switch position; disabled, the next request goes out
/// at `xhigh` again and is repaired again, so nothing was learned or acted on.
///
/// Mutation check: return `None` from the ranked arm of
/// `FieldEdit::for_rejection` -> red on both rows (no retry).
#[tokio::test]
async fn a_refused_effort_level_is_rewritten_with_learning_off_and_again_next_time() {
    for enabled in [true, false] {
        let label = format!("learning enabled={enabled}");
        let seat = ChainSeat::new(Egress::Anthropic, refuse_xhigh);
        let router = anthropic_router_learning(&seat, enabled);
        let adaptive = || effort_req("xhigh", Some(json!({"type": "adaptive"})));

        let first = router
            .complete_with_options(adaptive(), RouterOptions::new())
            .await;

        assert!(served(&first.result), "{label}: the rewritten retry serves");
        let bodies = seat.bodies();
        assert_eq!(bodies.len(), 2, "{label}: one refused attempt, one retry");
        assert_eq!(sent_effort(&bodies[0]), Some("xhigh"), "{label}: as sent");
        assert_eq!(sent_effort(&bodies[1]), Some("high"), "{label}");
        let [repair] = first.meta.field_repairs.as_slice() else {
            panic!("{label}: exactly one repair record");
        };
        assert!(repair.repair_succeeded, "{label}");
        assert_eq!(repair.field_path, XHIGH_PATH, "{label}");
        assert_eq!(repair.chosen_level, Some("high"), "{label}");
        if enabled {
            assert_eq!(succeeded(&first.meta), vec![(XHIGH_PATH, true, true)]);
            continue;
        }
        assert_taught_nothing(&router, &first.meta, &label);

        let second = router
            .complete_with_options(adaptive(), RouterOptions::new())
            .await;

        assert!(served(&second.result), "{label}: repaired again");
        let bodies = seat.bodies();
        assert_eq!(bodies.len(), 4, "{label}: refused again, repaired again");
        assert_eq!(sent_effort(&bodies[2]), Some("xhigh"), "{label}");
        assert_eq!(sent_effort(&bodies[3]), Some("high"), "{label}");
        assert!(
            second
                .meta
                .field_preflight
                .iter()
                .all(|record| !record.acted),
            "{label}: no learned pre-flight acts",
        );
        assert_taught_nothing(&router, &second.meta, &label);
    }
}

// ---------------------------------------------------------------------------
// Bounds: the shared allowance, ordinary failures, post-content streams
// ---------------------------------------------------------------------------

/// Every seat of a chain refuses the field on every attempt: the shared
/// per-request allowance pays for exactly as many repairs with learning off
/// as with it on, and every seat is still visited once.
///
/// Mutation check: give each target its own allowance -> red on both rows.
#[tokio::test]
async fn the_shared_repair_allowance_bounds_a_disabled_request_as_it_bounds_an_enabled_one() {
    for enabled in [true, false] {
        let label = format!("learning enabled={enabled}");
        let _injection = provisional::inject(REJECTED_PATH);
        let mut config = chain_config(ALIAS, CHAIN_TARGETS);
        config.capability.enabled = enabled;
        let (router, observed, _mocks) = install(config, CHAIN_TARGETS, Answer::AlwaysRejectField);

        let dispatched = router
            .complete_with_options(req_on(ALIAS), RouterOptions::new())
            .await;

        assert!(!served(&dispatched.result), "{label}: nothing serves");
        assert_every_seat_dispatched(&observed, &label);
        assert_eq!(
            repairs_observed(&observed),
            usize::from(REPAIRS_PER_REQUEST),
            "{label}: the shared allowance, not one repair per target",
        );
        assert_eq!(
            calls_observed(&observed),
            CHAIN_TARGETS + usize::from(REPAIRS_PER_REQUEST),
            "{label}",
        );
        if !enabled {
            assert_taught_nothing(&router, &dispatched.meta, &label);
        }
    }
}

/// A 400 that names nothing, an unrelated 503, and a refusal of the value
/// the repair just wrote each end the request on the ordinary error path
/// with learning off, exactly as with it on: no guessed edit, no extra retry.
#[tokio::test]
async fn an_ambiguous_or_ineligible_rejection_is_not_repaired_with_learning_off() {
    type Case = (&'static str, Respond, usize);
    let cases: [Case; 3] = [
        ("unlocalized 400", |_, _| Some(unlocalized_rejection()), 1),
        ("unrelated 503", |_, _| Some(unavailable()), 1),
        (
            "the rewritten value is refused too",
            |body, _| disabled_then(body, adaptive_refused),
            2,
        ),
    ];
    for (name, respond, calls) in cases {
        for enabled in [true, false] {
            let label = format!("{name}, learning enabled={enabled}");
            let seat = ChainSeat::new(Egress::Anthropic, respond);
            let router = anthropic_router_learning(&seat, enabled);

            let dispatched = router
                .complete_with_options(anthropic_req(4096, false), RouterOptions::new())
                .await;

            assert!(!served(&dispatched.result), "{label}: the rejection stands");
            assert_eq!(seat.calls(), calls, "{label}");
            if !enabled {
                assert_taught_nothing(&router, &dispatched.meta, &label);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pre-existing learned state is neither acted on nor changed
// ---------------------------------------------------------------------------

/// An ACTING `temperature` verdict resident on an openai-compat lane: with
/// learning on pre-flight drops the field before the request is sent and
/// nothing is refused; with learning off the request goes out as the client
/// sent it, is refused, is repaired reactively, and the resident verdict is
/// exactly as it was.
///
/// Mutation check: drop the switch check in `preflight_lane_admits` -> red
/// on the disabled row (pre-flight acts on the resident verdict).
#[tokio::test]
async fn a_resident_verdict_is_neither_acted_on_nor_changed_with_learning_off() {
    for enabled in [true, false] {
        let label = format!("learning enabled={enabled}");
        let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
            refuse_first_of(&["temperature"], body)
        });
        let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], &learning_toml(enabled));
        crate::plant_acting_field_verdict_for_tests(&router, COMPAT_LANE, "temperature", 1);
        let before = router.learned_capability_snapshot();
        assert_eq!(before.len(), 1, "{label}: premise: one resident verdict");

        let dispatched = router
            .complete_with_options(compat_req(&["temperature"]), RouterOptions::new())
            .await;

        assert!(served(&dispatched.result), "{label}");
        let bodies = seat.bodies();
        if enabled {
            assert_eq!(bodies.len(), 1, "{label}: control: pre-flight dropped it");
            assert!(bodies[0].get("temperature").is_none(), "{label}");
            continue;
        }
        assert_eq!(bodies.len(), 2, "{label}: sent as asked, then repaired");
        assert_eq!(bodies[0].get("temperature"), Some(&json!(0.5)), "{label}");
        assert!(bodies[1].get("temperature").is_none(), "{label}");
        assert!(
            dispatched
                .meta
                .field_preflight
                .iter()
                .all(|record| !record.acted),
            "{label}: no learned pre-flight acts",
        );
        assert_eq!(dispatched.meta.field_repairs.len(), 1, "{label}");
        assert!(dispatched.meta.learned_capabilities.is_empty(), "{label}");
        assert!(dispatched.meta.cleared_capabilities.is_empty(), "{label}");
        assert_eq!(
            router.learned_capability_snapshot(),
            before,
            "{label}: the resident verdict is unchanged",
        );
    }
}

/// A LAPSED verdict resident on the row a disabled request carries and the
/// upstream accepts: the unrepaired success clears it with learning on and
/// leaves it untouched with learning off.
///
/// Mutation check: plan a disabled walk in its caller's settlement mode in
/// `plan_field_carry` -> red on the disabled row (the success clears the
/// verdict).
#[tokio::test]
async fn an_accepted_field_clears_nothing_with_learning_off() {
    for enabled in [true, false] {
        let label = format!("learning enabled={enabled}");
        let seat = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
        let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], &learning_toml(enabled));
        let stamped = std::time::Instant::now();
        router.learned_capabilities.import_entries(vec![
            crate::learned_capability::ExportedEntry {
                provider_kind: "openai-compat".to_string(),
                state_key: COMPAT_LANE.to_string(),
                feature_key: key("temperature"),
                verdict: crate::learned_capability::EntryVerdict::Negative,
                signal: routectl_core::capability::SignalTier::SelfIdentifying,
                observations: 1,
                first_seen: stamped,
                last_seen: stamped,
                expires_at: stamped,
                phase: routectl_core::capability::FailurePhase::F1,
                source: routectl_core::capability::EvidenceSource::Live,
                in_flight: false,
                consecutive_failed_probes: 0,
                evidence_class: None,
            },
        ]);
        let before = router.learned_capability_snapshot();
        assert_eq!(before.len(), 1, "{label}: premise: one resident verdict");

        let dispatched = router
            .complete_with_options(compat_req(&["temperature"]), RouterOptions::new())
            .await;

        assert!(served(&dispatched.result), "{label}");
        assert_eq!(seat.calls(), 1, "{label}: accepted as sent");
        if enabled {
            assert_eq!(
                dispatched.meta.cleared_capabilities.len(),
                1,
                "{label}: control: the accepted field clears the lapsed verdict",
            );
            assert!(router.learned_capability_snapshot().is_empty(), "{label}");
        } else {
            assert!(dispatched.meta.cleared_capabilities.is_empty(), "{label}");
            assert_eq!(router.learned_capability_snapshot(), before, "{label}");
        }
    }
}

// ---------------------------------------------------------------------------
// Concurrency
// ---------------------------------------------------------------------------

/// Many disabled requests racing on one lane each repair their own attempt:
/// none waits on, takes, or strands a single-flight slot, and the registry
/// stays empty. With learning on the same race commits at most one verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_disabled_requests_each_repair_and_none_claims_a_slot() {
    const RACERS: usize = 32;
    for enabled in [true, false] {
        let label = format!("learning enabled={enabled}");
        let seat = ChainSeat::new(Egress::Anthropic, |body, _| {
            (thinking_type(body) == Some("disabled")).then(anthropic_disabled_rejection)
        });
        let router = Arc::new(anthropic_router_learning(&seat, enabled));
        let barrier = Arc::new(tokio::sync::Barrier::new(RACERS));

        let handles: Vec<_> = (0..RACERS)
            .map(|_| {
                let router = Arc::clone(&router);
                let barrier = Arc::clone(&barrier);
                tokio::spawn(async move {
                    barrier.wait().await;
                    let done = router
                        .complete_with_options(anthropic_req(4096, false), RouterOptions::new())
                        .await;
                    (served(&done.result), done.meta)
                })
            })
            .collect();
        let mut learned = 0;
        for handle in handles {
            let (ok, meta) = handle.await.expect("the racer finished");
            if enabled {
                learned += meta.learned_capabilities.len();
                continue;
            }
            assert!(ok, "{label}: every racer is repaired and served");
            assert_eq!(meta.field_repairs.len(), 1, "{label}");
            assert!(meta.learned_capabilities.is_empty(), "{label}");
            assert!(meta.cleared_capabilities.is_empty(), "{label}");
        }
        if enabled {
            assert!(learned <= 1, "{label}: control: one slot, one commit");
            continue;
        }
        assert_eq!(
            seat.calls(),
            2 * RACERS,
            "{label}: one refusal, one retry each"
        );
        assert_eq!(router.field_verdicts().snapshot_len(), 0, "{label}");
        assert_eq!(
            router.field_repair_counters().verdicts_learned,
            0,
            "{label}"
        );
    }
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

/// The repair WARN of a disabled request names the repair and its outcome,
/// says it learned nothing, and no event of the request carries the
/// request's or the refusal's content.
#[test]
fn a_disabled_repair_warns_the_repair_and_outcome_without_claiming_learning() {
    let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
        refuse_first_of(&["temperature"], body)
    });
    let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], &learning_toml(false));

    let events = routectl_testkit::capture_events(|| {
        let done = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a current-thread runtime with timers")
            .block_on(
                router.complete_with_options(compat_req(&["temperature"]), RouterOptions::new()),
            );
        assert!(served(&done.result), "premise: the repaired request serves");
    });

    let warns: Vec<_> = events
        .iter()
        .filter(|e| e.message == "envelope_field_repaired")
        .collect();
    assert_eq!(warns.len(), 1, "one repair WARN");
    assert_eq!(warns[0].level, tracing::Level::WARN);
    assert_eq!(warns[0].field("field_path"), Some("temperature"));
    assert_eq!(
        warns[0].field("action"),
        Some(super::super::FIELD_ACTION_DROP_REPAIR)
    );
    assert_eq!(warns[0].field("repair_attempted"), Some("true"));
    assert_eq!(warns[0].field("repair_succeeded"), Some("true"));
    assert_eq!(warns[0].field("learned"), Some("false"));
    let refusal_text = "is not supported with this model";
    assert!(
        compat_rejection("temperature")
            .parsed_body()
            .and_then(|parsed| parsed.error_message())
            .is_some_and(|message| message.contains(refusal_text)),
        "premise: the refusal the seat returns carries the text checked for",
    );
    for event in &events {
        assert!(
            !event.message.contains(refusal_text)
                && event
                    .fields
                    .iter()
                    .all(|(_, value)| !value.contains(refusal_text) && !value.contains("hello")),
            "no event carries request or refusal content: {}",
            event.message,
        );
    }
}
