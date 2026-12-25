// The same two-seat pair as the order tests, across what else decides the
// chain order: the surface resolving it, the kill switch, a lapse, a restart,
// operator overrides, and restrictions the output limit does not answer.
// An `include!`d FRAGMENT of the `converse_ceiling` module in
// `field_repair_ceiling_tests.rs`, after `field_repair_ceiling_order_tests.rs`.

const BELOW: u32 = 4096;
const ABOVE: u32 = 16_384;

/// The nicknames of the chain `surface` resolves for `limit` on `router`.
fn chain_order(
    router: &Router,
    surface: crate::router::class_observe::DispatchSurface,
    limit: Option<u32>,
) -> Vec<String> {
    let (chain, _admissions) = router
        .dispatch_chain_for_request(&limit_req(limit), surface)
        .expect("the chain resolves");
    chain
        .into_iter()
        .map(|target| target.nickname.unwrap_or_default())
        .collect()
}

/// Plant an acting self-identifying negative on the preferred lane for
/// `capability_key`, with no value recorded for it.
fn plant_preferred_negative(
    pair: &OrderedPair,
    event: &crate::router::CapabilityLearnEvent,
    key: &str,
) {
    let outcome = pair.router.learned_capabilities.observe_any_key_for_tests(
        crate::learned_capability::LearnKey {
            state_key: &event.state_key,
            feature_key_raw: key,
            provider_kind: &event.provider_kind,
        },
        crate::learned_capability::NegativeEvidence {
            tier: routectl_core::capability::SignalTier::SelfIdentifying,
            phase: routectl_core::capability::FailurePhase::F1,
            source: routectl_core::capability::EvidenceSource::Live,
            evidence_class: None,
        },
        std::time::Instant::now(),
    );
    assert_eq!(
        outcome,
        crate::learned_capability::ObserveOutcome::Acting,
        "premise: the planted negative acts",
    );
}

/// The token-count walk resolves its chain through the same filter: the
/// preferred seat stays first there too, for a limit within the ceiling and for
/// one above it, which is lowered before sending.
#[tokio::test]
async fn the_count_surface_orders_the_chain_by_the_same_ceiling_rule() {
    use crate::router::class_observe::DispatchSurface;
    // Arrange
    let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
    pair.learn_on_preferred().await;

    for surface in [
        DispatchSurface::Complete,
        DispatchSurface::Stream,
        DispatchSurface::CountTokens,
    ] {
        // Act
        let rows: Vec<(u32, Vec<String>)> = [BELOW, NAMED_LIMIT, ABOVE]
            .into_iter()
            .map(|limit| (limit, chain_order(&pair.router, surface, Some(limit))))
            .collect();

        // Assert
        assert_eq!(
            rows,
            vec![
                (BELOW, vec![PREFERRED.to_string(), FALLBACK.to_string()]),
                (
                    NAMED_LIMIT,
                    vec![PREFERRED.to_string(), FALLBACK.to_string()]
                ),
                (ABOVE, vec![PREFERRED.to_string(), FALLBACK.to_string()]),
            ],
            "surface={}",
            surface.as_str(),
        );
    }
}

/// What one token count did on the pair: whether it served, the dial order,
/// the served model, and the limit each seat's count received.
type Counted = (
    bool,
    Vec<&'static str>,
    Option<String>,
    Vec<serde_json::Value>,
    Vec<serde_json::Value>,
);

/// Count `limit` on the pair through the settling count entry point and
/// observe only what this request did.
async fn count_on(pair: &OrderedPair, limit: u32) -> Counted {
    pair.dials.lock().clear();
    let preferred_before = pair.preferred.sent_limits().len();
    let fallback_before = pair.fallback.sent_limits().len();
    let counted = pair
        .router
        .count_tokens_with_meta(limit_req(Some(limit)))
        .await;
    (
        counted.result.is_ok(),
        pair.dials(),
        counted.meta.served_model.clone(),
        pair.preferred.sent_limits().split_off(preferred_before),
        pair.fallback.sent_limits().split_off(fallback_before),
    )
}

/// A token count walks the chain the same ceiling rule orders: a limit at or
/// below the preferred seat's learned ceiling counts on the preferred seat
/// with the client's limit, and one above it counts there at the ceiling. The
/// no-ceiling twin is refused first, so the single call is the learned
/// ceiling's.
#[tokio::test]
async fn a_token_count_dials_the_seats_in_the_ceiling_order() {
    let preferred_serves = |limit: u32| -> Counted {
        (
            true,
            vec![PREFERRED],
            Some(PREFERRED.to_string()),
            vec![json!(limit)],
            Vec::new(),
        )
    };
    // (row, limit, with a learned ceiling, without one)
    let rows: [(&str, u32, Counted, Counted); 3] = [
        (
            "below",
            BELOW,
            preferred_serves(BELOW),
            preferred_serves(BELOW),
        ),
        (
            "equal",
            NAMED_LIMIT,
            preferred_serves(NAMED_LIMIT),
            preferred_serves(NAMED_LIMIT),
        ),
        (
            "above",
            ABOVE,
            (
                true,
                vec![PREFERRED],
                Some(PREFERRED.to_string()),
                vec![json!(NAMED_LIMIT)],
                Vec::new(),
            ),
            (
                true,
                vec![PREFERRED, PREFERRED],
                Some(PREFERRED.to_string()),
                vec![json!(ABOVE), json!(NAMED_LIMIT)],
                Vec::new(),
            ),
        ),
    ];

    let mut got = Vec::new();
    let mut want = Vec::new();
    for (row, limit, learned, control) in rows {
        // Arrange
        let pair = OrderedPair::counting(Seat::CapsThenServes, Seat::ServesAll);
        pair.learn_on_preferred().await;
        let fresh = OrderedPair::counting(Seat::CapsThenServes, Seat::ServesAll);

        // Act
        got.push((row, "learned", count_on(&pair, limit).await));
        got.push((row, "no ceiling", count_on(&fresh, limit).await));

        want.push((row, "learned", learned));
        want.push((row, "no ceiling", control));
    }

    // Assert
    assert_eq!(got, want);
}

/// With learning switched off, the learned ceiling decides no order: the
/// preferred seat is first whatever the limit, and serves a limit within it.
#[tokio::test]
async fn with_learning_disabled_the_ceiling_moves_no_target() {
    // Arrange: learn on an enabled router, then reload with the kill switch off.
    let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
    pair.learn_on_preferred().await;
    let mut config = (*pair.router.config).clone();
    config.capability.enabled = false;
    let mut disabled = Router::new(Arc::new(config));
    disabled.install_resolved_models(OrderedPair::models(
        &pair.preferred,
        &pair.fallback,
        &pair.dials,
    ));
    disabled.carry_over_learned_from(&pair.router);
    assert_eq!(
        disabled.learned_capability_snapshot().len(),
        1,
        "premise: the learned row is still resident",
    );
    use crate::router::class_observe::DispatchSurface;

    // Act
    let orders: Vec<Vec<String>> = [BELOW, ABOVE]
        .into_iter()
        .map(|limit| chain_order(&disabled, DispatchSurface::Complete, Some(limit)))
        .collect();
    let (meta, served) = dispatch(&disabled, false, limit_req(Some(BELOW))).await;

    // Assert
    let preferred_first = vec![PREFERRED.to_string(), FALLBACK.to_string()];
    assert_eq!(orders, vec![preferred_first.clone(), preferred_first]);
    assert!(served);
    assert_eq!(pair.dials(), vec![PREFERRED]);
    assert_eq!(meta.served_model.as_deref(), Some(PREFERRED));
}

/// A lapsed ceiling routes no target away at any limit, and the request
/// still claims the lapsed verdict's single re-check: the within-ceiling
/// exception never stands in for the lapse.
#[tokio::test]
async fn a_lapsed_ceiling_keeps_the_preferred_seat_and_still_claims_its_recheck() {
    use crate::router::class_observe::DispatchSurface;
    for limit in [BELOW, ABOVE] {
        // Arrange
        let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
        let event = pair.learn_on_preferred().await;
        assert!(
            pair.router.learned_capabilities.expire_keyed(
                &event.state_key,
                &event.capability_key,
                &event.provider_kind,
                std::time::Instant::now(),
            ),
            "premise: the verdict lapsed",
        );
        let attempts_before = pair.router.metrics.probe_attempts_total();

        // Act
        let (chain, admissions) = pair
            .router
            .dispatch_chain_for_request(&limit_req(Some(limit)), DispatchSurface::Complete)
            .expect("the chain resolves");

        // Assert
        let order: Vec<&str> = chain
            .iter()
            .map(|target| target.nickname.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(order, vec![PREFERRED, FALLBACK], "limit={limit}");
        assert_eq!(
            admissions
                .iter()
                .map(|admission| admission.feature.as_str())
                .collect::<Vec<_>>(),
            vec![event.capability_key.as_str()],
            "limit={limit}: the lapsed verdict's re-check is claimed",
        );
        assert_eq!(
            pair.router.metrics.probe_attempts_total(),
            attempts_before + 1,
            "limit={limit}",
        );
    }
}

/// After a restart that replays the committed ceiling into a fresh router,
/// the same rule holds: the preferred seat serves, with the client's limit
/// within the ceiling and at the ceiling above it.
#[tokio::test]
async fn after_a_warm_rebuild_the_restored_ceiling_orders_the_chain_the_same_way() {
    // Arrange: learn on one router, replay its committed row into a fresh one.
    let first = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
    let event = first.learn_on_preferred().await;
    let restarted = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
    let row = crate::capability_rebuild::CapabilityEventRow::new(
        1,
        std::time::Instant::now(),
        "broken".to_string(),
        Some(event.phase.as_str().to_string()),
        event.source.as_str().to_string(),
        Some(event.signal_tier.as_str().to_string()),
        None,
        event.capability_key.clone(),
        event.state_key.clone(),
        event.provider_kind.clone(),
        restarted.router.catalog_version(),
        restarted.router.overlay_revision(),
    )
    .with_vocab_version(Some(crate::capability_vocab::CURRENT_VOCAB_VERSION))
    .with_upstream_token(event.value.as_ref().map(crate::VerdictValue::encode));
    let summary = restarted.router.rebuild_learned_from_ledger(&EventLedger {
        catalog_version: restarted.router.catalog_version(),
        overlay_revision: restarted.router.overlay_revision(),
        rows: vec![row],
    });
    assert_eq!(summary.replayed_negative, 1, "premise: the row replayed");

    // Act
    let within = observe(&restarted, false, Some(BELOW)).await;
    restarted.dials.lock().clear();
    let above = observe(&restarted, false, Some(ABOVE)).await;

    // Assert
    assert!(within.served && above.served);
    assert_eq!(within.dials, vec![PREFERRED]);
    assert_eq!(within.preferred_sent, vec![json!(BELOW)]);
    assert_eq!(above.dials, vec![PREFERRED]);
    assert_eq!(above.preferred_sent, vec![json!(NAMED_LIMIT)]);
    assert!(above.fallback_sent.is_empty());
}

/// Operator overrides decide before any learned fact: a `force_supported`
/// mask keeps the preferred seat first even above the ceiling, and an
/// `unsupported` override drops it even within the ceiling.
#[tokio::test]
async fn operator_overrides_on_the_limit_decide_before_the_learned_ceiling() {
    use crate::router::class_observe::DispatchSurface;
    // (override list, limit, expected order)
    let rows = [
        ("force_supported", BELOW, vec![PREFERRED, FALLBACK]),
        ("force_supported", ABOVE, vec![PREFERRED, FALLBACK]),
        ("unsupported", BELOW, vec![FALLBACK]),
        ("unsupported", ABOVE, vec![FALLBACK]),
    ];
    for (list, limit, expected) in rows {
        // Arrange
        let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
        let event = pair.learn_on_preferred().await;
        let mut config = (*pair.router.config).clone();
        let mut entry = crate::config::OverrideEntry::default();
        let keys = vec![event.capability_key.clone()];
        if list == "force_supported" {
            entry.force_supported = keys;
        } else {
            entry.unsupported = keys;
        }
        config
            .capability
            .overrides
            .insert(format!("p0:{PREFERRED}"), entry);
        let mut overridden = Router::new(Arc::new(config));
        overridden.install_resolved_models(OrderedPair::models(
            &pair.preferred,
            &pair.fallback,
            &pair.dials,
        ));
        overridden.carry_over_learned_from(&pair.router);

        // Act
        let order = chain_order(&overridden, DispatchSurface::Complete, Some(limit));

        // Assert
        assert_eq!(order, expected, "{list} limit={limit}");
    }
}

/// A restriction the output limit does not answer still demotes the preferred
/// seat within its ceiling: an acting negative on another field the request
/// carries. The same request without that negative keeps the preferred seat
/// first, so the demotion is that negative's.
///
/// Mutation check: make `ExplicitLimit::names` answer every key -> red (the
/// unrelated negative is ignored and the preferred seat is dialed).
#[tokio::test]
async fn an_unrelated_restriction_still_demotes_the_preferred_seat_within_its_ceiling() {
    let temperature =
        crate::field_capability::field_capability_key("temperature").expect("a qualified path");
    let req = || {
        let mut req = limit_req(Some(BELOW));
        req.temperature = Some(0.5);
        req
    };
    for restricted in [false, true] {
        // Arrange
        let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
        let event = pair.learn_on_preferred().await;
        if restricted {
            plant_preferred_negative(&pair, &event, &temperature);
        }

        // Act
        let (meta, served) = dispatch(&pair.router, false, req()).await;

        // Assert
        let expected = if restricted { FALLBACK } else { PREFERRED };
        assert!(served, "restricted={restricted}");
        assert_eq!(pair.dials(), vec![expected], "restricted={restricted}");
        assert_eq!(meta.served_model.as_deref(), Some(expected));
    }
}

/// The exception rests only on a valid stored value for the acting verdict's
/// own incarnation: a ceiling negative with no value, or one whose value was
/// recorded for an earlier incarnation, still demotes the preferred seat.
///
/// Mutation check: let `limit_fits_learned_ceiling` fall back to the value
/// of the previous incarnation -> red on the superseded row; treat a missing
/// value as fitting -> red on the valueless row.
#[tokio::test]
async fn a_ceiling_without_a_value_for_its_incarnation_still_demotes_the_preferred_seat() {
    use crate::router::class_observe::DispatchSurface;
    for case in ["valueless", "superseded"] {
        // Arrange
        let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
        let event = pair.learn_on_preferred().await;
        let key = event_key(&event);
        match case {
            "valueless" => {
                pair.router
                    .field_verdicts()
                    .seed_value_from_rebuild(&key, event.incarnation, None);
            }
            _ => pair.router.learned_capabilities.bump_incarnation_for_tests(
                &event.state_key,
                &event.capability_key,
                &event.provider_kind,
            ),
        }
        assert!(
            pair.router
                .field_verdicts()
                .is_negative_acting(&key, std::time::Instant::now()),
            "premise: {case}: the verdict still acts",
        );

        // Act
        let order = chain_order(&pair.router, DispatchSurface::Complete, Some(BELOW));

        // Assert
        assert_eq!(
            order,
            vec![FALLBACK.to_string(), PREFERRED.to_string()],
            "{case}"
        );
    }
}

/// The action a status read shows for the one stored refusal, with the field
/// answer the router gives for it.
fn shown_action(router: &Router) -> &'static str {
    let now = std::time::Instant::now();
    let stored = router.learned_capability_snapshot();
    let [entry] = stored.as_slice() else {
        panic!("one stored refusal: {}", stored.len());
    };
    let answers = router.learned_field_answers(&stored, now);
    crate::capability_precedence::resolve_display(crate::capability_precedence::DisplayInputs {
        pinned: false,
        override_verdict: None,
        learned: crate::capability_precedence::LearnedInput::from_entry(entry, now),
        field_answer: answers.get(&entry.state_key, &entry.feature_key),
        seed: None,
        ctx: crate::capability_precedence::CellContext::new(
            &entry.feature_key,
            &router.config.capability,
            None,
            "wire-0",
        ),
    })
    .as_str()
}

/// What is stored and what one request did are reported apart. The stored
/// ceiling stays resident after every request, and its cell says what a request
/// above it meets: adjusted while pre-flight lowers it, routed away once
/// capability writes are not durable. A `route_away` event is emitted only for
/// the request that pre-flight does not lower.
#[tokio::test]
async fn the_stored_ceiling_and_this_requests_routing_are_reported_apart() {
    // Arrange
    let mut pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
    pair.learn_on_preferred().await;
    let route_aways = |events: &[routectl_testkit::CapturedEvent]| {
        events
            .iter()
            .filter(|event| event.field("event") == Some("route_away"))
            .map(|event| event.field("state_key").unwrap_or("").to_string())
            .collect::<Vec<_>>()
    };

    // Act
    let (within, within_events) =
        routectl_testkit::with_capture(observe(&pair, false, Some(BELOW))).await;
    pair.dials.lock().clear();
    let (above, above_events) =
        routectl_testkit::with_capture(observe(&pair, false, Some(ABOVE))).await;
    pair.dials.lock().clear();
    let shown_while_lowered = shown_action(&pair.router);
    pair.router.capability_health = None;
    let (not_lowered, not_lowered_events) =
        routectl_testkit::with_capture(observe(&pair, false, Some(ABOVE))).await;

    // Assert: this request's routing.
    assert_eq!(within.dials, vec![PREFERRED]);
    assert_eq!(route_aways(&within_events), Vec::<String>::new());
    assert_eq!(
        within.preferred_preflight,
        Some(crate::router::field_preflight::FIELD_PREFLIGHT_WITHIN_CEILING),
    );
    assert_eq!(above.dials, vec![PREFERRED]);
    assert_eq!(route_aways(&above_events), Vec::<String>::new());
    assert_eq!(not_lowered.dials, vec![FALLBACK]);
    assert_eq!(
        route_aways(&not_lowered_events),
        vec![PREFERRED.to_string()]
    );
    // Assert: the stored fact, unchanged by any request.
    assert_eq!(
        (shown_while_lowered, shown_action(&pair.router)),
        (
            crate::capability_precedence::ACTION_ADJUST,
            crate::capability_precedence::ACTION_ROUTE_AWAY,
        ),
    );
    let now = std::time::Instant::now();
    let stored = pair.router.learned_capability_snapshot();
    assert_eq!(
        crate::router::field_repair::learned_output_ceiling(&stored, &stored[0].state_key, now),
        Some(NAMED_LIMIT),
        "the stored ceiling is still what a status read reports",
    );
}
