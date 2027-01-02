// What a request that a local target served or refused only after a repair
// leaves in the registry and hands on for the ledger: nothing, whatever other
// learner the attempt touched. Every case runs beside the same exchange on a
// remote lane and beside a local one that needed no repair, which both learn.
// An `include!`d FRAGMENT of `field_repair_local_tests.rs`, inside its `local`
// module.

mod forgets {
    use super::*;

    use routectl_core::capability::FORCED_TOOL_CHOICE;

    const LANE: &str = "p0#upstream";
    const NAMED_BETA: &str = "zz-named-2099-01-01";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Who {
        LocalRepaired,
        LocalUnrepaired,
        RemoteRepaired,
    }

    const EVERYONE: [Who; 3] = [
        Who::LocalRepaired,
        Who::LocalUnrepaired,
        Who::RemoteRepaired,
    ];

    impl Who {
        fn toml(self) -> String {
            let base_url = if self == Self::RemoteRepaired {
                REMOTE
            } else {
                LOCAL
            };
            at(base_url, ANTHROPIC_API_TOML)
        }

        /// `req` carrying two fields [`refuse_field`] refuses in turn, unless
        /// this case needs no repair.
        fn request(self, mut req: ChatRequest) -> ChatRequest {
            if self != Self::LocalUnrepaired {
                req.temperature = Some(0.5);
                req.top_p = Some(0.5);
            }
            req
        }

        fn repairs(self) -> usize {
            if self == Self::LocalUnrepaired { 0 } else { 2 }
        }
    }

    fn refuse_field(body: &serde_json::Value) -> Option<Error> {
        ["temperature", "top_p"]
            .into_iter()
            .find(|field| body.get(*field).is_some())
            .map(|field| anthropic_rejection(&format!("{field}: Extra inputs are not permitted")))
    }

    fn forced_choice_refused() -> Error {
        anthropic_rejection(crate::capability_matcher::FORCED_TOOL_CHOICE_REJECTION)
    }

    /// A plain Messages turn offering one tool, forced when `forced`.
    fn tool_turn(forced: bool) -> ChatRequest {
        let mut req = anthropic_req(1024, false);
        req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;
        req.reasoning = None;
        req.routectl_internal.ingress_wire = None;
        req.tools = Some(vec![routectl_core::ToolDef::Custom(
            serde_json::from_value(json!({"name": "lookup", "input_schema": {"type": "object"}}))
                .expect("a custom tool"),
        )]);
        if forced {
            req.tool_choice = Some(json!({"type": "any"}));
        }
        req
    }

    /// Send `req` whole or streamed, returning whether it was served.
    async fn send(
        router: &Router,
        req: ChatRequest,
        stream: bool,
    ) -> (bool, crate::router::DispatchMeta) {
        if stream {
            let done = router.stream_with_options(req, RouterOptions::new()).await;
            (done.result.is_ok(), done.meta)
        } else {
            let done = router
                .complete_with_options(req, RouterOptions::new())
                .await;
            (done.result.is_ok(), done.meta)
        }
    }

    /// Every capability a request learned that is not a field verdict.
    fn learned(meta: &crate::router::DispatchMeta) -> Vec<String> {
        meta.learned_capabilities
            .iter()
            .map(|event| event.capability_key.clone())
            .filter(|key| !crate::field_capability::capability_key_is_field_verdict(key))
            .collect()
    }

    fn assert_nothing_rode_out(meta: &crate::router::DispatchMeta, name: &str) {
        assert!(meta.learned_capabilities.is_empty(), "{name}: learned");
        assert!(meta.cleared_capabilities.is_empty(), "{name}: cleared");
        assert!(meta.capability_observations.is_empty(), "{name}: observed");
        assert!(meta.stream_evidence.is_none(), "{name}: stream evidence");
    }

    /// Hold a lapsed negative on the forced choice for the first seat.
    fn plant_lapsed_forced_choice(router: &Router) {
        use crate::learned_capability::{EntryVerdict, ExportedEntry};
        let stamped = std::time::Instant::now();
        router
            .learned_registry()
            .import_entries(vec![ExportedEntry {
                state_key: LANE.into(),
                feature_key: FORCED_TOOL_CHOICE.into(),
                provider_kind: "anthropic-api".into(),
                verdict: EntryVerdict::Negative,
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
            }]);
    }

    /// A forced web search answered without a search is a suspected absence on
    /// a whole reply; a streamed one hands its evidence on for the stream's end.
    #[tokio::test]
    async fn a_reply_after_a_local_repair_is_read_for_no_evidence() {
        for who in EVERYONE {
            for stream in [false, true] {
                let name = format!("{who:?}, stream {stream}");
                let seat = ChainSeat::new(Egress::Anthropic, |body, _| refuse_field(body));
                let router = chain_router(&[(&who.toml(), &seat)], ONE_ATTEMPT);
                let mut req = tool_turn(true);
                req.tools = Some(vec![routectl_core::ToolDef::Other(
                    json!({"type": "web_search_20250305", "name": "web_search"}),
                )]);

                let (served, meta) = send(&router, who.request(req), stream).await;

                assert!(served, "{name}");
                assert_eq!(seat.calls(), who.repairs() + 1, "{name}: premise");
                if who == Who::LocalRepaired {
                    assert_nothing_rode_out(&meta, &name);
                    assert!(router.learned_capability_snapshot().is_empty(), "{name}");
                } else {
                    assert_eq!(meta.stream_evidence.is_some(), stream, "{name}");
                    assert_eq!(meta.capability_observations.len(), usize::from(!stream));
                }
            }
        }
    }

    #[tokio::test]
    async fn a_refusal_after_a_local_repair_teaches_no_capability() {
        for who in EVERYONE {
            for stream in [false, true] {
                let name = format!("{who:?}, stream {stream}");
                let seat = ChainSeat::new(Egress::Anthropic, |body, _| {
                    Some(refuse_field(body).unwrap_or_else(forced_choice_refused))
                });
                let router = chain_router(&[(&who.toml(), &seat)], ONE_ATTEMPT);

                let (served, meta) = send(&router, who.request(tool_turn(true)), stream).await;

                assert!(!served, "{name}: the refusal reaches the client");
                assert_eq!(seat.calls(), who.repairs() + 1, "{name}: premise");
                if who == Who::LocalRepaired {
                    assert_nothing_rode_out(&meta, &name);
                    assert!(router.learned_capability_snapshot().is_empty(), "{name}");
                } else {
                    assert_eq!(learned(&meta), [FORCED_TOOL_CHOICE], "{name}");
                }
            }
        }
    }

    /// A held re-probe is let go with its entry as it was, whether the
    /// repaired request was served or refused for that same capability.
    #[tokio::test]
    async fn a_reprobe_held_through_a_local_repair_settles_nothing() {
        const SERVE: Respond = |body, _| refuse_field(body);
        const REFUSE: Respond =
            |body, _| Some(refuse_field(body).unwrap_or_else(forced_choice_refused));
        for who in EVERYONE {
            for (serves, respond) in [(true, SERVE), (false, REFUSE)] {
                for stream in [false, true] {
                    let name = format!("{who:?}, serves {serves}, stream {stream}");
                    let seat = ChainSeat::new(Egress::Anthropic, respond);
                    let router = chain_router(&[(&who.toml(), &seat)], ONE_ATTEMPT);
                    plant_lapsed_forced_choice(&router);
                    let planted = router.learned_capability_snapshot();
                    assert_eq!(planted.len(), 1, "{name}: premise");

                    let ((served, meta), events) = routectl_testkit::with_capture(Box::pin(send(
                        &router,
                        who.request(tool_turn(true)),
                        stream,
                    )))
                    .await;

                    assert_eq!(served, serves, "{name}");
                    let settled = settled_reprobes(&events);
                    if who == Who::LocalRepaired {
                        assert_eq!(settled, ["other_error"], "{name}: let go");
                        assert_nothing_rode_out(&meta, &name);
                        assert_eq!(router.learned_capability_snapshot(), planted, "{name}");
                        send(&router, tool_turn(true), stream).await;
                        assert_eq!(
                            router.learned_capability_snapshot().len(),
                            usize::from(!serves),
                            "{name}: its slot is free for an unrepaired request",
                        );
                    } else {
                        let outcome = if serves { "success" } else { "same_capability" };
                        assert_eq!(settled, [outcome], "{name}");
                        assert_eq!(
                            meta.cleared_capabilities
                                .iter()
                                .filter(|event| event.capability_key == FORCED_TOOL_CHOICE)
                                .count(),
                            usize::from(serves),
                            "{name}",
                        );
                    }
                }
            }
        }
    }

    /// A beta flag withheld in the same attempt, after the fields: served
    /// without it, and not learned.
    #[tokio::test]
    async fn a_beta_flag_withheld_beside_a_local_repair_is_not_learned() {
        fn beta_refused() -> Error {
            anthropic_rejection(&format!(
                "Unexpected value(s) `{NAMED_BETA}` for the `anthropic-beta` header. Please \
                 consult our documentation at platform.claude.com/docs or try again without the \
                 header."
            ))
        }
        const AFTER_FIELDS: Respond =
            |body, at| refuse_field(body).or_else(|| (at == 2).then(beta_refused));
        const AT_ONCE: Respond = |_, at| (at == 0).then(beta_refused);
        for who in EVERYONE {
            let respond = if who == Who::LocalUnrepaired {
                AT_ONCE
            } else {
                AFTER_FIELDS
            };
            let seat = ChainSeat::new(Egress::Anthropic, respond);
            let router = chain_router(&[(&who.toml(), &seat)], ONE_ATTEMPT);
            let mut req = who.request(tool_turn(false));
            req.anthropic_beta = vec![NAMED_BETA.to_string()];

            let (served, meta) = send(&router, req, false).await;

            assert!(served, "{who:?}");
            assert_eq!(seat.calls(), who.repairs() + 2, "{who:?}: premise");
            if who == Who::LocalRepaired {
                assert_nothing_rode_out(&meta, "beta");
                assert!(router.learned_capability_snapshot().is_empty());
            } else {
                let flag = crate::beta_capability::beta_capability_key(NAMED_BETA);
                assert_eq!(
                    learned(&meta),
                    [flag.expect("a well-formed flag")],
                    "{who:?}"
                );
            }
        }
    }

    /// A local target that fails after its repair teaches nothing, and the
    /// remote target behind it learns as it does alone, whether it serves or
    /// refuses the same capability.
    #[tokio::test]
    async fn the_remote_target_behind_a_repaired_local_one_learns_as_usual() {
        const SERVE: Respond = |body, _| refuse_field(body);
        const REFUSE: Respond =
            |body, _| Some(refuse_field(body).unwrap_or_else(forced_choice_refused));
        for (serves, respond, expected) in [
            (true, SERVE, vec![key("temperature"), key("top_p")]),
            (false, REFUSE, vec![FORCED_TOOL_CHOICE.to_string()]),
        ] {
            let local = ChainSeat::new(Egress::Anthropic, REFUSE);
            let remote = ChainSeat::new(Egress::Anthropic, respond);
            let router = chain_router(
                &[
                    (&Who::LocalRepaired.toml(), &local),
                    (&Who::RemoteRepaired.toml(), &remote),
                ],
                ONE_ATTEMPT,
            );

            let (served, meta) =
                send(&router, Who::RemoteRepaired.request(tool_turn(true)), false).await;

            assert_eq!(served, serves);
            assert_eq!((local.calls(), remote.calls()), (3, 3), "premise");
            let mut rows: Vec<_> = meta
                .learned_capabilities
                .iter()
                .map(|event| (event.state_key.as_str(), event.capability_key.clone()))
                .collect();
            rows.sort();
            let on_remote: Vec<_> = expected
                .into_iter()
                .map(|capability| ("p1#upstream", capability))
                .collect();
            assert_eq!(rows, on_remote, "serves {serves}");
        }
    }

    /// The server's health is judged on a repaired attempt as on any other.
    #[tokio::test]
    async fn a_local_server_failing_after_a_repair_still_opens_its_breaker() {
        let seat = ChainSeat::new(Egress::Anthropic, |body, _| {
            Some(refuse_field(body).unwrap_or_else(unavailable))
        });
        let toml = format!("{}circuit_failures = 1\n", Who::LocalRepaired.toml());
        let router = chain_router(&[(&toml, &seat)], ONE_ATTEMPT);

        let (served, meta) =
            send(&router, Who::LocalRepaired.request(tool_turn(false)), false).await;

        assert!(!served);
        assert_eq!(seat.calls(), 3, "premise: repaired, then failed");
        assert!(router.breaker_reads_open("m0"));
        assert_nothing_rode_out(&meta, "breaker");
    }
}
