// A field the upstream refuses again: a value pre-flight, an earlier step or
// an earlier commit wrote is replaced by the value the new refusal names, and
// the replacement is learned only once the upstream accepts it or goes on to
// refuse a different field. A repeated, a
// contradictory and an unlearnable value each leave what was learned as it
// was. Read off the bodies an upstream would receive.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

mod again {
    use super::*;

    const LANE: &str = "p0#upstream";
    const CLIENT: u32 = 100_000;
    const LEARNED: u32 = 32_000;
    const LOWER: u32 = 16_000;
    /// Below the lowest limit a lane may learn.
    const TINY: u32 = 2_000;

    /// The captured Messages refusal, spelled for a body sending `sent` on a
    /// model whose limit is `limit`.
    fn limit_message(sent: u32, limit: u32) -> Error {
        anthropic_rejection(&format!(
            "max_tokens: {sent} > {limit}, which is the maximum allowed number of output \
             tokens for claude-haiku-5-5"
        ))
    }

    fn sent_limit(body: &serde_json::Value) -> u32 {
        u32::try_from(sent_max_tokens(body).expect("a limit")).expect("u32")
    }

    /// Refuse a body above `limit`, naming it.
    fn above(body: &serde_json::Value, limit: u32) -> Option<Error> {
        let sent = sent_limit(body);
        (sent > limit).then(|| limit_message(sent, limit))
    }

    /// A model capped at [`LEARNED`] for the two attempts that teach it, and
    /// at [`LOWER`] from then on.
    fn lowered_after_learning(body: &serde_json::Value, position: usize) -> Option<Error> {
        above(body, if position < 2 { LEARNED } else { LOWER })
    }

    fn sent_limits(seat: &ChainSeat) -> Vec<u32> {
        seat.bodies().iter().map(sent_limit).collect()
    }

    /// An Anthropic client's request at `max_tokens`, thinking left out.
    fn limit_req(max_tokens: u32) -> ChatRequest {
        let mut req = anthropic_req(max_tokens, false);
        req.reasoning = None;
        req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;
        let client = json!({
            "model": ALIAS,
            "max_tokens": max_tokens,
            "messages": [{"role": "user", "content": "hello"}],
        });
        if let Some(wire) = req.routectl_internal.ingress_wire.as_mut() {
            wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
        }
        req
    }

    #[derive(Clone, Copy, Debug)]
    enum Surface {
        Whole,
        Stream,
        Count,
    }

    const SURFACES: [Surface; 3] = [Surface::Whole, Surface::Stream, Surface::Count];
    /// The walks whose request the upstream answers with content.
    const WALKS: [Surface; 2] = [Surface::Whole, Surface::Stream];

    async fn send(
        router: &Router,
        surface: Surface,
        req: ChatRequest,
    ) -> (bool, crate::router::DispatchMeta) {
        match surface {
            Surface::Whole => {
                let done = router
                    .complete_with_options(req, RouterOptions::new())
                    .await;
                (done.result.is_ok(), done.meta)
            }
            Surface::Stream => {
                let opened = router.stream_with_options(req, RouterOptions::new()).await;
                (opened.result.is_ok(), opened.meta)
            }
            Surface::Count => {
                let counted = router.count_tokens_with_meta(req).await;
                (counted.result.is_ok(), counted.meta)
            }
        }
    }

    /// Teach the lane [`LEARNED`] with one refused and repaired request, and
    /// acknowledge its durable write.
    async fn learn(router: &Router) -> crate::router::CapabilityLearnEvent {
        let (served, meta) = send(router, Surface::Whole, limit_req(CLIENT)).await;
        assert!(served, "premise: the repaired request serves");
        assert_eq!(learned_limits(&meta), vec![LEARNED], "premise");
        acknowledge_meta(router, &meta);
        meta.learned_capabilities[0].clone()
    }

    fn learned_limits(meta: &crate::router::DispatchMeta) -> Vec<u32> {
        meta.learned_capabilities
            .iter()
            .filter(|event| event.capability_key == key(MAX_TOKENS_PATH))
            .map(|event| match event.value {
                Some(VerdictValue::Ceiling(limit)) => limit,
                other => panic!("a limit verdict carries its limit: {other:?}"),
            })
            .collect()
    }

    /// The limit resident for the lane, whatever its state.
    fn resident_limit(router: &Router) -> Option<VerdictValue> {
        let field = crate::field_verdict::FieldVerdictKey::new(
            &crate::StateKey::parse(LANE).expect("a lane"),
            MAX_TOKENS_PATH,
            "anthropic-api",
        )
        .expect("a key");
        let incarnation = router.learned_registry().resident_incarnation_for_tests(
            LANE,
            field.capability_key(),
            field.provider_kind(),
        );
        router.field_verdicts().verdict_value(&field, incarnation)
    }

    /// The ledger holding exactly `events`, in order.
    struct Rows {
        catalog: u32,
        overlay: u64,
        rows: Vec<crate::capability_rebuild::CapabilityEventRow>,
    }

    impl crate::capability_rebuild::CapabilityLedgerReader for Rows {
        fn tombstone(&self) -> Option<crate::capability_rebuild::ReplayTombstone> {
            Some(crate::capability_rebuild::ReplayTombstone::new(
                0,
                self.catalog,
                self.overlay,
            ))
        }

        fn read_events(&self) -> Vec<crate::capability_rebuild::CapabilityEventRow> {
            self.rows.clone()
        }
    }

    /// The limits a client asking for [`CLIENT`] is sent at by a router
    /// started from the ledger rows `events`.
    async fn sent_after_restart(events: &[crate::router::CapabilityLearnEvent]) -> Vec<u32> {
        let bodies = bodies_after_restart(events, limit_req(CLIENT)).await;
        bodies.iter().map(sent_limit).collect()
    }

    /// Start `router` from the ledger rows `events`, in order.
    pub(super) fn replay(router: &Router, events: &[crate::router::CapabilityLearnEvent]) {
        let (catalog, overlay) = (router.catalog_version(), router.overlay_revision());
        let rows = (1..)
            .zip(events)
            .map(|(id, event)| {
                crate::capability_rebuild::CapabilityEventRow::new(
                    id,
                    std::time::Instant::now(),
                    "broken".to_string(),
                    Some(event.phase.as_str().to_string()),
                    event.source.as_str().to_string(),
                    Some(event.signal_tier.as_str().to_string()),
                    None,
                    event.capability_key.clone(),
                    event.state_key.clone(),
                    event.provider_kind.clone(),
                    catalog,
                    overlay,
                )
                .with_vocab_version(Some(crate::capability_vocab::CURRENT_VOCAB_VERSION))
                .with_upstream_token(event.value.as_ref().map(VerdictValue::encode))
            })
            .collect();
        router.rebuild_learned_from_ledger(&Rows {
            catalog,
            overlay,
            rows,
        });
    }

    /// The bodies `req` is sent as by a router started from the ledger rows
    /// `events`, to an upstream that takes everything.
    async fn bodies_after_restart(
        events: &[crate::router::CapabilityLearnEvent],
        req: ChatRequest,
    ) -> Vec<serde_json::Value> {
        let seat = ChainSeat::new(Egress::Anthropic, |_, _| None);
        let router = anthropic_router(&seat, ONE_ATTEMPT);
        replay(&router, events);
        let (served, _) = send(&router, Surface::Whole, req).await;
        assert!(served, "the seat serves everything");
        seat.bodies()
    }

    /// A learned limit the model has since lowered: the request pre-flight
    /// sent at the old limit is repaired at the one its refusal names, which
    /// then replaces the old one for the next request and after a restart.
    #[tokio::test]
    async fn a_learned_limit_refused_again_is_replaced_by_the_limit_the_refusal_names() {
        for surface in SURFACES {
            // Arrange
            let seat = ChainSeat::new(Egress::Anthropic, lowered_after_learning);
            let router = anthropic_router(&seat, ONE_ATTEMPT);
            let first = learn(&router).await;

            // Act
            let (served, meta) = send(&router, surface, limit_req(CLIENT)).await;

            // Assert
            assert_eq!(
                sent_limits(&seat)[2..],
                [LEARNED, LOWER],
                "{surface:?}: sent at the learned limit, then at the named one",
            );
            assert!(served, "{surface:?}");
            assert_eq!(learned_limits(&meta), vec![LOWER], "{surface:?}");
            assert_eq!(
                succeeded(&meta),
                vec![(MAX_TOKENS_PATH, true, true)],
                "{surface:?}: one repair record, settled",
            );
            acknowledge_meta(&router, &meta);
            let (served, next) = send(&router, surface, limit_req(CLIENT)).await;
            assert!(served && next.field_repairs.is_empty(), "{surface:?}: next");
            assert_eq!(sent_limits(&seat)[4..], [LOWER], "{surface:?}: next");
            let rows = [first, meta.learned_capabilities[0].clone()];
            assert_eq!(
                sent_after_restart(&rows).await,
                vec![LOWER],
                "{surface:?}: after a restart",
            );
        }
    }

    /// Two limits in one request: both are applied, and the last one written
    /// is the one learned.
    #[tokio::test]
    async fn a_limit_refused_twice_in_one_request_is_lowered_twice() {
        for surface in SURFACES {
            let seat = ChainSeat::new(Egress::Anthropic, |body, position| {
                above(body, if position == 0 { LEARNED } else { LOWER })
            });
            let router = anthropic_router(&seat, ONE_ATTEMPT);

            let (served, meta) = send(&router, surface, limit_req(CLIENT)).await;

            assert_eq!(
                sent_limits(&seat),
                vec![CLIENT, LEARNED, LOWER],
                "{surface:?}"
            );
            assert!(served, "{surface:?}");
            assert_eq!(learned_limits(&meta), vec![LOWER], "{surface:?}");
            assert_eq!(
                succeeded(&meta),
                vec![
                    (MAX_TOKENS_PATH, true, false),
                    (MAX_TOKENS_PATH, true, true)
                ],
                "{surface:?}: each record settled once, the last one learned",
            );
            let counters = router.field_repair_counters();
            assert_eq!(
                (counters.chain_steps_committed, counters.chain_steps_dropped),
                (2, 0),
                "{surface:?}",
            );
        }
    }

    /// The pre-flight record of the learned limit acting.
    fn preflight_clamped(meta: &crate::router::DispatchMeta) -> bool {
        meta.field_preflight
            .iter()
            .any(|record| record.acted && record.field_path == Some(MAX_TOKENS_PATH))
    }

    /// One request at [`CLIENT`] on a lane that learned [`LEARNED`] at
    /// positions 0 and 1, and what it must leave behind.
    struct Kept {
        name: &'static str,
        respond: Respond,
        sent: &'static [u32],
        served: bool,
    }

    /// The learned limit stays, in memory and after a restart, unless the
    /// provider accepts another learnable one.
    ///
    /// Mutation checks: let `can_learn` admit any ceiling -> red on "a limit
    /// too small to learn"; drop the `answers_another_body` check in
    /// `next_edit` -> red on "the refusal of another body".
    #[tokio::test]
    async fn a_refusal_that_teaches_no_limit_keeps_the_learned_one() {
        let rows = [
            Kept {
                name: "the retry fails",
                respond: |body, position| {
                    above(body, if position < 2 { LEARNED } else { LOWER })
                        .or_else(|| (position > 1).then(unavailable))
                },
                sent: &[LEARNED, LOWER],
                served: false,
            },
            Kept {
                name: "the retry is refused naming no setting",
                respond: |body, position| {
                    above(body, if position < 2 { LEARNED } else { LOWER })
                        .or_else(|| (position > 1).then(unlocalized_rejection))
                },
                sent: &[LEARNED, LOWER],
                served: false,
            },
            Kept {
                name: "the retry draws the refusal of another body",
                respond: |body, position| {
                    above(body, if position < 2 { LEARNED } else { LOWER })
                        .or_else(|| (position > 1).then(|| limit_message(CLIENT, LOWER / 2)))
                },
                sent: &[LEARNED, LOWER],
                served: false,
            },
            Kept {
                name: "a limit too small to learn",
                respond: |body, position| above(body, if position < 2 { LEARNED } else { TINY }),
                sent: &[LEARNED, TINY],
                served: true,
            },
            Kept {
                name: "a second limit too small to learn",
                respond: |body, position| {
                    above(body, [LEARNED, LEARNED, LOWER, TINY][position.min(3)])
                },
                sent: &[LEARNED, LOWER, TINY],
                served: true,
            },
            Kept {
                name: "a limit above the one sent",
                respond: |body, position| {
                    above(body, LEARNED)
                        .or_else(|| (position > 1).then(|| limit_message(sent_limit(body), 64_000)))
                },
                sent: &[LEARNED],
                served: false,
            },
            Kept {
                name: "the refusal of another body",
                respond: |body, position| {
                    above(body, LEARNED)
                        .or_else(|| (position > 1).then(|| limit_message(CLIENT, LOWER)))
                },
                sent: &[LEARNED],
                served: false,
            },
        ];
        for row in rows {
            for surface in SURFACES {
                let name = format!("{} {surface:?}", row.name);
                let seat = ChainSeat::new(Egress::Anthropic, row.respond);
                let router = anthropic_router(&seat, ONE_ATTEMPT);
                let first = learn(&router).await;

                let (served, meta) = send(&router, surface, limit_req(CLIENT)).await;

                assert!(preflight_clamped(&meta), "{name}: premise");
                assert_eq!(sent_limits(&seat)[2..], *row.sent, "{name}");
                assert_eq!(served, row.served, "{name}");
                assert_eq!(meta.field_repairs.len(), row.sent.len() - 1, "{name}");
                assert!(meta.learned_capabilities.is_empty(), "{name}");
                assert!(meta.cleared_capabilities.is_empty(), "{name}");
                assert_eq!(
                    resident_limit(&router),
                    Some(VerdictValue::Ceiling(LEARNED)),
                    "{name}: the learned limit stands",
                );
                assert_eq!(
                    sent_after_restart(&[first]).await,
                    vec![LEARNED],
                    "{name}: and after a restart",
                );
                let (_, next) = send(&router, surface, limit_req(CLIENT)).await;
                assert!(preflight_clamped(&next), "{name}: it still acts");
            }
        }
    }

    /// On a lane that learned nothing, a chain ending at a limit too small to
    /// learn teaches none of the limits it passed through.
    ///
    /// Mutation check: let `can_learn` admit any ceiling -> red.
    #[tokio::test]
    async fn a_chain_ending_at_a_limit_too_small_to_learn_teaches_nothing() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, position| {
            above(body, if position % 3 == 0 { LEARNED } else { TINY })
        });
        let router = anthropic_router(&seat, ONE_ATTEMPT);

        for request in 1..=2 {
            let (served, meta) = send(&router, Surface::Whole, limit_req(CLIENT)).await;

            assert!(served, "request {request}");
            assert_eq!(
                sent_limits(&seat),
                [CLIENT, LEARNED, TINY].repeat(request),
                "request {request}: sent as the client asked",
            );
            assert_eq!(
                succeeded(&meta),
                vec![(MAX_TOKENS_PATH, true, false); 2],
                "request {request}",
            );
            assert_eq!(router.field_verdicts().snapshot_len(), 0);
        }
    }

    /// A model that names a lower limit each time is answered five times.
    #[tokio::test]
    async fn a_limit_lowered_by_every_refusal_stops_at_the_request_allowance() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, _| {
            let sent = sent_limit(body);
            Some(limit_message(sent, sent - 10_000))
        });
        let router = anthropic_router(&seat, ONE_ATTEMPT);

        let (served, meta) = send(&router, Surface::Whole, limit_req(CLIENT)).await;

        assert!(!served);
        assert_eq!(
            sent_limits(&seat),
            [100_000, 90_000, 80_000, 70_000, 60_000, 50_000]
        );
        assert!(meta.learned_capabilities.is_empty());
        assert_eq!(router.field_verdicts().snapshot_len(), 0);
        assert_eq!(exhausted_lanes(&router), [(LANE.to_string(), 1)]);
        assert_eq!(step_exits(&router), (0, 5));
    }

    /// The fallback is sent the client's own limit, whatever the target before
    /// it was sent.
    #[tokio::test]
    async fn the_fallback_gets_the_clients_own_limit_after_two_repairs() {
        let first = ChainSeat::new(Egress::Anthropic, |body, position| {
            above(body, if position == 0 { LEARNED } else { LOWER }).or_else(|| Some(unavailable()))
        });
        let second = ChainSeat::new(Egress::Anthropic, |_, _| None);
        let router = chain_router(
            &[(ANTHROPIC_API_TOML, &first), (ANTHROPIC_API_TOML, &second)],
            ONE_ATTEMPT,
        );

        let (served, meta) = send(&router, Surface::Whole, limit_req(CLIENT)).await;

        assert!(served);
        assert_eq!(sent_limits(&first), [CLIENT, LEARNED, LOWER]);
        assert_eq!(sent_limits(&second), [CLIENT]);
        assert!(meta.learned_capabilities.is_empty());
    }

    /// A server on this machine and a router with learning off lower a limit
    /// as often as it is refused, and remember neither value.
    #[tokio::test]
    async fn a_lane_that_does_not_learn_lowers_twice_on_every_request() {
        let local =
            ANTHROPIC_API_TOML.replace("https://api.anthropic.com", "http://localhost:18080");
        assert_ne!(local, ANTHROPIC_API_TOML, "premise");
        let off = format!("{ONE_ATTEMPT}\n[capability]\nenabled = false\n");
        for (name, provider_toml, config) in [
            ("local", local.as_str(), ONE_ATTEMPT),
            ("learning off", ANTHROPIC_API_TOML, off.as_str()),
        ] {
            let seat = ChainSeat::new(Egress::Anthropic, |body, position| {
                above(body, if position % 3 == 0 { LEARNED } else { LOWER })
            });
            let router = chain_router(&[(provider_toml, &seat)], config);
            for request in 1..=2 {
                let (served, meta) = send(&router, Surface::Whole, limit_req(CLIENT)).await;

                assert!(served, "{name}");
                assert_eq!(
                    sent_limits(&seat),
                    [CLIENT, LEARNED, LOWER].repeat(request),
                    "{name}",
                );
                assert!(meta.learned_capabilities.is_empty(), "{name}");
                assert!(router.learned_capability_snapshot().is_empty(), "{name}");
            }
        }
    }

    /// A learned limit applied before sending, then refused for a lower one
    /// after another field was repaired: the refusal proves that field, and
    /// both are learned.
    #[tokio::test]
    async fn a_refused_learned_limit_proves_the_field_repaired_before_it() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, position| {
            if thinking_type(body) == Some("disabled") {
                return Some(anthropic_disabled_rejection());
            }
            lowered_after_learning(body, position)
        });
        let router = anthropic_router(&seat, ONE_ATTEMPT);
        learn(&router).await;

        let (served, meta) = send(&router, Surface::Whole, anthropic_req(CLIENT, false)).await;

        assert!(served);
        assert_eq!(sent_limits(&seat)[2..], [LEARNED, LEARNED, LOWER]);
        assert_eq!(
            verdicts(&meta),
            vec![
                (
                    thinking_disabled_key(),
                    Some(VerdictValue::Shape("thinking.type.adaptive")),
                ),
                (key(MAX_TOKENS_PATH), Some(VerdictValue::Ceiling(LOWER))),
            ],
        );
        assert_eq!(
            succeeded(&meta),
            vec![
                (THINKING_DISABLED_PATH, true, true),
                (MAX_TOKENS_PATH, true, true),
            ],
        );
    }

    /// A refusal at a limit pre-flight wrote that names no usable one stops
    /// there: nothing is repaired, and the field repaired before it is not
    /// taken as proven.
    ///
    /// Mutation check: drop the `answers_another_body` check in `next_edit` ->
    /// red on "the refusal of another body" (the limit is repaired).
    #[tokio::test]
    async fn a_refused_learned_limit_naming_no_usable_one_proves_nothing() {
        let rows: [(&str, Respond); 2] = [
            ("a limit above the one sent", |body, position| {
                if thinking_type(body) == Some("disabled") {
                    return Some(anthropic_disabled_rejection());
                }
                above(body, LEARNED)
                    .or_else(|| (position > 1).then(|| limit_message(CLIENT, 64_000)))
            }),
            ("the refusal of another body", |body, position| {
                if thinking_type(body) == Some("disabled") {
                    return Some(anthropic_disabled_rejection());
                }
                above(body, LEARNED)
                    .or_else(|| (position > 1).then(|| limit_message(CLIENT, LOWER)))
            }),
        ];
        for (name, respond) in rows {
            let seat = ChainSeat::new(Egress::Anthropic, respond);
            let router = anthropic_router(&seat, ONE_ATTEMPT);
            learn(&router).await;

            let (served, meta) = send(&router, Surface::Whole, anthropic_req(CLIENT, false)).await;

            assert!(!served, "{name}");
            assert_eq!(sent_limits(&seat)[2..], [LEARNED, LEARNED], "{name}");
            assert!(meta.learned_capabilities.is_empty(), "{name}");
            assert_eq!(
                succeeded(&meta),
                vec![(THINKING_DISABLED_PATH, false, false)],
                "{name}",
            );
        }
    }

    /// A limit is learned, as the lane's first one and in place of a learned
    /// one alike, once the provider goes on to refuse a different setting,
    /// even when the request then fails.
    ///
    /// Mutation check: delete the `settle_field_moved_on` call in
    /// `decide_rejection` -> red (the limit is not learned).
    #[tokio::test]
    async fn a_limit_the_provider_read_past_is_learned_though_the_request_fails() {
        let rows: [(&str, bool, Respond, &[u32], u32); 2] = [
            (
                "the first limit",
                false,
                |body, _| above(body, LEARNED).or_else(|| disabled_then(body, unavailable)),
                &[CLIENT, LEARNED, LEARNED],
                LEARNED,
            ),
            (
                "a replacement",
                true,
                |body, position| {
                    if position < 2 {
                        return above(body, LEARNED);
                    }
                    above(body, LOWER).or_else(|| disabled_then(body, unavailable))
                },
                &[LEARNED, LOWER, LOWER],
                LOWER,
            ),
        ];
        for (name, taught, respond, sent, learned) in rows {
            for surface in WALKS {
                let name = format!("{name} {surface:?}");
                let seat = ChainSeat::new(Egress::Anthropic, respond);
                let router = anthropic_router(&seat, ONE_ATTEMPT);
                let mut rows = Vec::new();
                if taught {
                    rows.push(learn(&router).await);
                }
                let before = seat.calls();

                let (served, meta) = send(&router, surface, anthropic_req(CLIENT, false)).await;

                assert!(!served, "{name}: the client gets the error");
                assert_eq!(sent_limits(&seat)[before..], *sent, "{name}");
                assert_eq!(
                    succeeded(&meta),
                    vec![
                        (MAX_TOKENS_PATH, true, true),
                        (THINKING_DISABLED_PATH, false, false),
                    ],
                    "{name}: the limit is proven, the type is not",
                );
                assert_eq!(learned_limits(&meta), vec![learned], "{name}");
                assert_eq!(
                    resident_limit(&router),
                    Some(VerdictValue::Ceiling(learned)),
                    "{name}",
                );
                rows.extend(meta.learned_capabilities);
                assert_eq!(sent_after_restart(&rows).await, vec![learned], "{name}");
            }
        }
    }

    /// The disabled thinking request of an Anthropic client that sends no
    /// limit, so routectl fills one in.
    fn no_limit_req() -> ChatRequest {
        let mut req = disabled_req(None);
        req.max_tokens = None;
        let mut client = disabled_client_body(None);
        client
            .as_object_mut()
            .expect("an object")
            .remove("max_tokens");
        if let Some(wire) = req.routectl_internal.ingress_wire.as_mut() {
            wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
        }
        req
    }

    /// A limit refusal repeating another limit than the one sent answers some
    /// other body: it repairs nothing, and proves no field repaired before it.
    ///
    /// Mutation check: drop the `answers_another_body` check in `moved_on_by`
    /// -> red (the thinking type is learned).
    #[tokio::test]
    async fn a_limit_refusal_repeating_a_limit_not_sent_proves_nothing() {
        const OTHER: u32 = 50_000;
        type Row = (
            &'static str,
            bool,
            Respond,
            fn() -> ChatRequest,
            &'static [u32],
            &'static [u32],
        );
        let rows: [Row; 3] = [
            (
                "a limit the client sent",
                false,
                |body, _| disabled_then(body, || limit_message(OTHER, LOWER)),
                || anthropic_req(CLIENT, false),
                &[CLIENT, CLIENT],
                &[],
            ),
            (
                "after a client limit was replaced",
                true,
                |body, position| {
                    if position < 2 {
                        return above(body, LEARNED);
                    }
                    above(body, LOWER)
                        .or_else(|| disabled_then(body, || limit_message(OTHER, LOWER / 2)))
                },
                || anthropic_req(CLIENT, false),
                &[LEARNED, LOWER, LOWER],
                &[LOWER],
            ),
            (
                "after the fill was replaced",
                true,
                |body, position| {
                    if position < 2 {
                        return above(body, LEARNED);
                    }
                    above(body, LOWER)
                        .or_else(|| disabled_then(body, || limit_message(OTHER, LOWER / 2)))
                },
                no_limit_req,
                &[LEARNED, LOWER, LOWER],
                &[LOWER],
            ),
        ];
        for (name, taught, respond, req, sent, learned) in rows {
            for surface in WALKS {
                let name = format!("{name} {surface:?}");
                let seat = ChainSeat::new(Egress::Anthropic, respond);
                let router = anthropic_router(&seat, ONE_ATTEMPT);
                if taught {
                    learn(&router).await;
                }
                let before = seat.calls();

                let (served, meta) = send(&router, surface, req()).await;

                assert!(!served, "{name}");
                assert_eq!(sent_limits(&seat)[before..], *sent, "{name}");
                assert_eq!(learned_limits(&meta), learned, "{name}");
                assert_eq!(
                    succeeded(&meta).last(),
                    Some(&(THINKING_DISABLED_PATH, false, false)),
                    "{name}: the type repaired before it is not proven",
                );
                assert_eq!(meta.learned_capabilities.len(), learned.len(), "{name}");
            }
        }
    }

    /// The success of a request whose refused value was dropped says nothing
    /// about the value the client sent: what was known of the row stays.
    ///
    /// Mutation check: clear the row in `release_unteaching` instead of only
    /// letting its slot go -> red (the evidence is gone).
    #[tokio::test]
    async fn a_dropped_values_success_leaves_what_was_known_of_the_row() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, position| {
            body.get("temperature").map(|_| {
                anthropic_rejection(if position == 0 {
                    "\"temperature\" is not supported on this lane"
                } else {
                    "temperature: Input should be 'low'"
                })
            })
        });
        let router = anthropic_router(&seat, ONE_ATTEMPT);
        let mut req = limit_req(CLIENT);
        req.temperature = Some(0.5);
        let known = |router: &Router| -> Vec<(String, u32)> {
            router
                .learned_capability_snapshot()
                .into_iter()
                .map(|entry| (entry.feature_key, entry.observations))
                .collect()
        };
        let (served, _) = send(&router, Surface::Whole, req.clone()).await;
        let before = known(&router);
        assert!(served && before.len() == 1, "premise: {before:?}");

        let (served, meta) = send(&router, Surface::Whole, req).await;

        assert!(served);
        assert_eq!(succeeded(&meta), [("temperature", true, false)]);
        assert!(meta.cleared_capabilities.is_empty());
        assert_eq!(known(&router), before);
    }

    /// An effort the operator set, refused and undone, was sent too: a
    /// refusal of the client's own level that lists it does not bring it back.
    ///
    /// Mutation check: drop `note_undone` from `answer_declared` -> red (the
    /// operator's level is sent a second time).
    #[tokio::test]
    async fn an_operator_level_refused_and_undone_is_not_sent_again() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, _| match sent_effort(body) {
            Some("xhigh") => Some(anthropic_rejection(
                "This model does not support effort level 'xhigh'. Supported levels: low, high.",
            )),
            Some("high") => Some(anthropic_rejection(
                "This model does not support effort level 'high'. Supported levels: xhigh.",
            )),
            _ => None,
        });
        let toml = format!(
            "{ANTHROPIC_API_TOML}payload_extras = {{ output_config = {{ effort = \"xhigh\" }} }}\n"
        );
        let router = chain_router(&[(&toml, &seat)], ONE_ATTEMPT);

        let (served, meta) = send(
            &router,
            Surface::Whole,
            effort_req("high", Some(json!({"type": "adaptive"}))),
        )
        .await;

        let bodies = seat.bodies();
        let sent: Vec<_> = bodies.iter().filter_map(sent_effort).collect();
        assert_eq!(sent, ["xhigh", "high"], "each level goes out once");
        assert!(!served);
        assert!(meta.learned_capabilities.is_empty());
    }

    /// A learned limit that lapses after pre-flight applied it is not cleared
    /// by the success of the body it lowered, which never sent more.
    ///
    /// Mutation check: admit a `PreflightedRow::Changed` row like any other in
    /// `plan_field_carry` -> red on `lapses` (the success clears the limit).
    #[tokio::test]
    async fn a_limit_that_lapses_after_pre_flight_applied_it_is_not_cleared_by_the_success() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        async fn run(lapse_at: Option<usize>) -> usize {
            let seat = ChainSeat::new(Egress::Anthropic, |body, _| above(body, LEARNED));
            let router = Arc::new(anthropic_router(&seat, ONE_ATTEMPT));
            learn(&router).await;
            let reads = Arc::new(AtomicUsize::new(0));
            let hook = {
                let (router, reads) = (Arc::clone(&router), Arc::clone(&reads));
                move || {
                    let read = reads.fetch_add(1, Ordering::SeqCst) + 1;
                    if lapse_at == Some(read) {
                        assert!(router.learned_registry().expire_keyed(
                            LANE,
                            &key(MAX_TOKENS_PATH),
                            "anthropic-api",
                            std::time::Instant::now(),
                        ));
                    }
                }
            };
            let interposed = crate::field_verdict::eligibility_interpose::install(hook);

            let (served, meta) = send(&router, Surface::Whole, limit_req(CLIENT)).await;

            drop(interposed);
            assert!(served, "{lapse_at:?}");
            assert!(preflight_clamped(&meta), "{lapse_at:?}: premise");
            assert_eq!(sent_limits(&seat)[2..], [LEARNED], "{lapse_at:?}");
            assert!(meta.cleared_capabilities.is_empty(), "{lapse_at:?}: lapses");
            assert_eq!(
                resident_limit(&router),
                Some(VerdictValue::Ceiling(LEARNED)),
                "{lapse_at:?}: still remembered",
            );
            reads.load(Ordering::SeqCst)
        }

        // The planner's own read is the last one of an undisturbed request.
        let planning_read = run(None).await;
        run(Some(planning_read)).await;
    }

    /// A chain seat whose answers at chosen positions wait to be released.
    struct HeldSeat {
        seat: Arc<ChainSeat>,
        held: Vec<(usize, tokio::sync::Notify, tokio::sync::Notify)>,
    }

    impl HeldSeat {
        fn new(respond: Respond, positions: &[usize]) -> Arc<Self> {
            Arc::new(Self {
                seat: ChainSeat::new(Egress::Anthropic, respond),
                held: positions
                    .iter()
                    .map(|at| (*at, tokio::sync::Notify::new(), tokio::sync::Notify::new()))
                    .collect(),
            })
        }

        fn gate(&self, position: usize) -> &(usize, tokio::sync::Notify, tokio::sync::Notify) {
            self.held
                .iter()
                .find(|(at, ..)| *at == position)
                .expect("a held position")
        }

        async fn reached(&self, position: usize) {
            let reached = self.gate(position).1.notified();
            tokio::time::timeout(std::time::Duration::from_secs(10), reached)
                .await
                .unwrap_or_else(|_| panic!("no attempt reached position {position}"));
        }

        fn release(&self, position: usize) {
            self.gate(position).2.notify_one();
        }

        async fn answer(&self, req: &ChatRequest) -> Result<()> {
            let position = self.seat.calls();
            let answer = self.seat.answer(req);
            if let Some((_, reached, release)) = self.held.iter().find(|(at, ..)| *at == position) {
                reached.notify_one();
                release.notified().await;
            }
            answer
        }
    }

    #[async_trait::async_trait]
    impl Provider for HeldSeat {
        fn id(&self) -> &'static str {
            "held-seat"
        }
        fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
            Ok(json!({}))
        }
        fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
            Err(Error::normalize_response("held-seat", "unused"))
        }
        async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
            self.answer(&req).await.map(|()| success_response())
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            self.answer(&req).await?;
            Ok(stream::iter(vec![Ok(content_chunk())]).boxed())
        }
    }

    fn held_router(held: &Arc<HeldSeat>, config: &str) -> Arc<Router> {
        let mut router = anthropic_router(&held.seat, config);
        router.install_resolved_models(BTreeMap::from([(
            "m0".to_string(),
            Arc::new(ResolvedModel::new(
                "m0",
                "p0",
                Arc::clone(held) as Arc<dyn Provider>,
                "upstream",
            )),
        )]));
        Arc::new(router)
    }

    type Sent = tokio::task::JoinHandle<(bool, crate::router::DispatchMeta)>;

    fn spawn_send(router: &Arc<Router>) -> Sent {
        let router = Arc::clone(router);
        tokio::spawn(async move { send(&router, Surface::Whole, limit_req(CLIENT)).await })
    }

    /// A retry at the named limit that is never answered runs into the
    /// attempt deadline, and leaves the learned limit in memory and in the
    /// rows.
    #[tokio::test(start_paused = true)]
    async fn a_retry_that_times_out_keeps_the_learned_limit() {
        const RETRY: usize = 3;
        let config =
            format!("{ONE_ATTEMPT}request_timeout_ms = 50\nstream_first_byte_timeout_ms = 50\n");
        for surface in WALKS {
            let held = HeldSeat::new(lowered_after_learning, &[RETRY]);
            let router = held_router(&held, &config);
            let first = learn(&router).await;

            let (served, meta) = send(&router, surface, limit_req(CLIENT)).await;

            assert!(!served, "{surface:?}");
            assert_eq!(
                sent_limits(&held.seat)[2..],
                [LEARNED, LOWER],
                "{surface:?}"
            );
            assert!(meta.learned_capabilities.is_empty(), "{surface:?}");
            assert!(meta.cleared_capabilities.is_empty(), "{surface:?}");
            assert_eq!(
                resident_limit(&router),
                Some(VerdictValue::Ceiling(LEARNED)),
                "{surface:?}",
            );
            assert_eq!(sent_after_restart(&[first]).await, vec![LEARNED]);
        }
    }

    /// A request sent at the old learned limit and served only after another
    /// one replaced it leaves the new limit, in memory, in the rows it hands
    /// the ledger, and after a restart from them.
    ///
    /// Mutation check: claim an acting row at admission for a
    /// `PreflightedRow::Changed` row, so its success settles it -> red (the
    /// late success clears the new limit).
    #[tokio::test]
    async fn a_late_success_at_the_old_limit_does_not_bring_it_back() {
        // Arrange: the model takes the old limit up to position 2.
        const LATE: usize = 2;
        let held = HeldSeat::new(
            |body, position| above(body, if position <= LATE { LEARNED } else { LOWER }),
            &[LATE],
        );
        let router = held_router(&held, ONE_ATTEMPT);
        let mut rows = vec![learn(&router).await];
        let late = spawn_send(&router);
        held.reached(LATE).await;
        let (served, replaced) = send(&router, Surface::Whole, limit_req(CLIENT)).await;
        assert!(served, "premise");
        assert_eq!(learned_limits(&replaced), vec![LOWER], "premise");
        acknowledge_meta(&router, &replaced);
        rows.extend(replaced.learned_capabilities);

        // Act
        held.release(LATE);
        let (served, late) = late.await.expect("the late request finished");

        // Assert
        assert!(served);
        assert_eq!(sent_limits(&held.seat)[LATE..], [LEARNED, LEARNED, LOWER]);
        assert!(late.learned_capabilities.is_empty());
        assert!(late.cleared_capabilities.is_empty());
        assert_eq!(resident_limit(&router), Some(VerdictValue::Ceiling(LOWER)));
        rows.extend(late.learned_capabilities);
        assert_eq!(sent_after_restart(&rows).await, vec![LOWER]);
        let (_, next) = send(&router, Surface::Whole, limit_req(CLIENT)).await;
        assert!(next.field_repairs.is_empty(), "sent at the new limit");
        assert_eq!(sent_limits(&held.seat).last(), Some(&LOWER));
    }

    /// Two requests refused at the old learned limit at once are both served,
    /// and the one holding the slot, the first refused, replaces it, in either
    /// finishing order.
    ///
    /// Mutation check: check the acting verdict before the slot in
    /// `admit_repair_as` and admit it -> red (both learn).
    #[tokio::test]
    async fn of_two_requests_refused_at_the_old_limit_one_replaces_it() {
        for finishing in [[3, 5], [5, 3]] {
            // Position 2 and 4 are each request's refused attempt, 3 and 5
            // its retry.
            let held = HeldSeat::new(lowered_after_learning, &[3, 5]);
            let router = held_router(&held, ONE_ATTEMPT);
            let mut rows = vec![learn(&router).await];
            let first = spawn_send(&router);
            held.reached(3).await;
            let second = spawn_send(&router);
            held.reached(5).await;
            assert_eq!(
                sent_limits(&held.seat)[2..],
                [LEARNED, LOWER, LEARNED, LOWER],
                "premise: the old limit still acts while the first retry is out",
            );
            let mut requests = [(3, Some(first)), (5, Some(second))];

            for position in finishing {
                held.release(position);
                let request = requests
                    .iter_mut()
                    .find(|(at, _)| *at == position)
                    .and_then(|(_, request)| request.take())
                    .expect("each request finishes once");
                let (served, meta) = request.await.expect("the request finished");
                assert!(served, "{finishing:?}");
                assert_eq!(
                    learned_limits(&meta),
                    if position == 3 { vec![LOWER] } else { vec![] },
                    "{finishing:?}: the first refused replaces the limit",
                );
                acknowledge_meta(&router, &meta);
                rows.extend(meta.learned_capabilities);
            }

            assert_eq!(resident_limit(&router), Some(VerdictValue::Ceiling(LOWER)));
            assert_eq!(router.field_verdicts().snapshot_len(), 1);
            assert_eq!(sent_after_restart(&rows).await, vec![LOWER]);
            let (_, next) = send(&router, Surface::Whole, limit_req(CLIENT)).await;
            assert!(next.field_repairs.is_empty(), "{finishing:?}");
        }
    }

    /// `(row, answers, types sent, repairs as (path, learned))`.
    type TypeRow = (
        &'static str,
        Respond,
        &'static [&'static str],
        &'static [(&'static str, &'static str)],
    );

    /// A client that turned thinking off, moved to adaptive by the first
    /// refusal and to enabled by the second: the second repair is reported
    /// and counted as the first is. The type of the last step is learned on
    /// the row that can hold it; the client's own row holds no `enabled`, so
    /// it learns nothing.
    ///
    /// Mutation checks: refuse a repaired field in `is_unsent` -> red; make
    /// `FieldIdentity` keep the value segment -> red.
    #[test]
    fn a_thinking_type_refused_twice_is_reported_like_a_first_refusal() {
        use crate::wire_check_state::FieldRepairOutcome::RepairedLossy;
        let rows: [TypeRow; 2] = [
            (
                "refused once",
                |body, _| {
                    (thinking_type(body) == Some("disabled")).then(anthropic_disabled_rejection)
                },
                &["disabled", "adaptive"],
                &[(THINKING_DISABLED_PATH, "true")],
            ),
            (
                "refused twice",
                |body, _| match thinking_type(body) {
                    Some("disabled") => Some(anthropic_disabled_rejection()),
                    Some("adaptive") => Some(adaptive_refused_for_enabled()),
                    _ => None,
                },
                &["disabled", "adaptive", "enabled"],
                &[
                    (THINKING_DISABLED_PATH, "false"),
                    ("thinking.type.adaptive", "true"),
                ],
            ),
        ];
        for (name, respond, types, repairs) in rows {
            let seat = ChainSeat::new(Egress::Anthropic, respond);
            let router = anthropic_router(&seat, ONE_ATTEMPT);

            let events = routectl_testkit::capture_events(|| {
                let (served, _) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("a current-thread runtime with timers")
                    .block_on(send(&router, Surface::Whole, anthropic_req(4096, false)));
                assert!(served, "{name}");
            });

            let bodies = seat.bodies();
            let sent: Vec<_> = bodies.iter().filter_map(thinking_type).collect();
            assert_eq!(sent, types, "{name}");
            let warned: Vec<_> = events
                .iter()
                .filter(|event| event.message == "envelope_field_repaired")
                .map(|event| {
                    ["field_path", "action", "repair_succeeded", "learned"]
                        .map(|field| event.field(field).unwrap_or_default().to_string())
                })
                .collect();
            let expected: Vec<_> = repairs
                .iter()
                .map(|(path, learned)| {
                    [*path, "field_rewrite_repair", "true", *learned].map(str::to_string)
                })
                .collect();
            assert_eq!(warned, expected, "{name}: one WARN per repair");
            assert_eq!(
                router.field_repair_counters().repair_lossy,
                repairs.len() as u64,
                "{name}: each counted lossy",
            );
            assert_eq!(
                rejection_outcomes(&router),
                vec![RepairedLossy; repairs.len()],
                "{name}",
            );
            let snapshot = router.wire_check_snapshot();
            assert!(snapshot.loss.is_empty(), "{name}: {:?}", snapshot.findings);
        }
    }

    /// `(request, the one value it goes out with once a repair is learned)`.
    type LaterRequest = (fn() -> ChatRequest, &'static str);

    /// One repeated setting: what the client sends and the values that go out
    /// for it, what is learned, and what later requests go out with.
    struct Repeated {
        name: &'static str,
        surfaces: &'static [Surface],
        respond: Respond,
        req: fn() -> ChatRequest,
        read: fn(&serde_json::Value) -> Option<&str>,
        sent: &'static [&'static str],
        learned: &'static [(&'static str, &'static str)],
        later: &'static [LaterRequest],
    }

    /// An effort level and a thinking type refused twice are learned at the
    /// value that was served, and the next request on the same surface and the
    /// next completion go out with it at once, also from a router started from
    /// the rows. A token count does this for the thinking type only. The row
    /// of the client's `disabled` cannot hold `enabled`, so a restarted router
    /// still sends `disabled`.
    #[tokio::test]
    async fn an_effort_and_a_thinking_type_refused_twice_reach_the_next_request() {
        let rows = [
            Repeated {
                name: "effort",
                surfaces: &WALKS,
                respond: refuse_max_then_xhigh,
                req: || effort_req("max", Some(json!({"type": "adaptive"}))),
                read: sent_effort,
                sent: &["max", "xhigh", "high"],
                learned: &[(MAX_PATH, "high"), (XHIGH_PATH, "high")],
                later: &[
                    (
                        || effort_req("max", Some(json!({"type": "adaptive"}))),
                        "high",
                    ),
                    (
                        || effort_req("xhigh", Some(json!({"type": "adaptive"}))),
                        "high",
                    ),
                ],
            },
            Repeated {
                name: "thinking type",
                surfaces: &SURFACES,
                respond: |body, _| match thinking_type(body) {
                    Some("disabled") => Some(anthropic_disabled_rejection()),
                    Some("adaptive") => Some(adaptive_refused_for_enabled()),
                    _ => None,
                },
                req: || anthropic_req(4096, false),
                read: thinking_type,
                sent: &["disabled", "adaptive", "enabled"],
                learned: &[("thinking.type.adaptive", "thinking.type.enabled")],
                later: &[(|| anthropic_adaptive_req(CLIENT), "enabled")],
            },
        ];
        for row in rows {
            for &surface in row.surfaces {
                let name = format!("{} {surface:?}", row.name);
                let seat = ChainSeat::new(Egress::Anthropic, row.respond);
                let router = anthropic_router(&seat, ONE_ATTEMPT);
                let read = |bodies: &[serde_json::Value]| -> Vec<String> {
                    let values = bodies.iter().filter_map(row.read);
                    values.map(str::to_string).collect()
                };

                let (served, meta) = send(&router, surface, (row.req)()).await;

                assert!(served, "{name}");
                assert_eq!(read(&seat.bodies()), row.sent, "{name}");
                let expected: Vec<_> = row
                    .learned
                    .iter()
                    .map(|(path, value)| (key(path), Some(VerdictValue::Shape(value))))
                    .collect();
                assert_eq!(verdicts(&meta), expected, "{name}");
                assert!(meta.cleared_capabilities.is_empty(), "{name}");
                acknowledge_meta(&router, &meta);
                for (later, value) in row.later {
                    for next_surface in [surface, Surface::Whole] {
                        let name = format!("{name}: next {next_surface:?}");
                        let before = seat.calls();
                        let (served, next) = send(&router, next_surface, later()).await;
                        assert!(served && next.field_repairs.is_empty(), "{name}");
                        assert_eq!(read(&seat.bodies()[before..]), [*value], "{name}");
                    }
                    let restarted = bodies_after_restart(&meta.learned_capabilities, later()).await;
                    assert_eq!(read(&restarted), [*value], "{name}: after a restart");
                }
                if row.name == "thinking type" {
                    let restarted =
                        bodies_after_restart(&meta.learned_capabilities, (row.req)()).await;
                    assert_eq!(read(&restarted), ["disabled"], "{name}: nothing learned");
                }
            }
        }
    }

    /// A token count refused for its effort level is not repaired: the
    /// provider's refusal is the answer and nothing is learned.
    ///
    /// Mutation check: keep the effort `read_site` read in
    /// `read_count_rejection_site` -> red.
    #[tokio::test]
    async fn an_effort_refused_in_a_token_count_is_not_repaired() {
        let seat = ChainSeat::new(Egress::Anthropic, refuse_max_then_xhigh);
        let router = anthropic_router(&seat, ONE_ATTEMPT);
        let req = effort_req("max", Some(json!({"type": "adaptive"})));

        let (served, meta) = send(&router, Surface::Count, req).await;

        assert!(!served, "the provider's refusal is the answer");
        let bodies = seat.bodies();
        let sent: Vec<_> = bodies.iter().map(sent_effort).collect();
        assert_eq!(sent, [Some("max")], "one call");
        assert!(meta.field_repairs.is_empty());
        assert!(meta.learned_capabilities.is_empty());
        assert_eq!(router.field_verdicts().snapshot_len(), 0);
    }

    /// A type this target refused is not sent to it again.
    #[tokio::test]
    async fn a_refusal_naming_a_thinking_type_already_refused_ends_the_chain() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, _| match thinking_type(body) {
            Some("disabled") => Some(anthropic_disabled_rejection()),
            Some("adaptive") => Some(adaptive_refused_for_enabled()),
            _ => Some(anthropic_enabled_rejection()),
        });
        let router = anthropic_router(&seat, ONE_ATTEMPT);

        let (served, meta) = send(&router, Surface::Whole, anthropic_req(4096, false)).await;

        assert!(!served, "the provider's refusal is the answer");
        assert_eq!(seat.calls(), 3);
        assert!(meta.learned_capabilities.is_empty());
        assert_eq!(router.field_verdicts().snapshot_len(), 0);
    }
}
