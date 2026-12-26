// A client's choice about parallel tool calls on a direct Chat seat: what the
// repair, a later pre-flight and the periodic retest do to the body, count and
// learn, for a choice in the client's own Chat field and for one carried over
// from a Messages or Responses client; and what an operator's value changes.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing the chain seat and readers.

mod one_call {
    use super::*;

    use crate::wire_check_state::FieldRepairOutcome;
    use routectl_core::RequestProvenance as From;
    use routectl_core::wire_check::{IngressDialect, IngressWire};

    const FIELD: &str = "parallel_tool_calls";
    const LANE: &str = "p0#acme-chat-1";
    const CLIENTS: [From; 3] = [
        From::AnthropicIngress,
        From::ResponsesIngress,
        From::OpenaiIngress,
    ];

    fn refusal() -> Error {
        let body = json!({"error": {
            "message": "Unsupported parameter: 'parallel_tool_calls' is not supported with this model.",
            "type": "invalid_request_error",
            "param": FIELD,
            "code": "unsupported_parameter",
        }});
        Error::upstream_full(
            "chain-seat",
            400,
            body.to_string(),
            None,
            Some("invalid_request_error".into()),
            Some("unsupported_parameter".into()),
        )
    }

    fn refuse_field(body: &serde_json::Value, _: usize) -> Option<Error> {
        body.get(FIELD).is_some().then(refusal)
    }

    fn refuse_true(body: &serde_json::Value, _: usize) -> Option<Error> {
        (body.get(FIELD) == Some(&json!(true))).then(refusal)
    }

    /// An error that points at the field without refusing it.
    fn point_at_field(body: &serde_json::Value, _: usize) -> Option<Error> {
        body.get(FIELD).is_some().then(|| {
            let body = json!({"error": {"message": "Invalid request.",
                "type": "invalid_request_error", "param": FIELD}});
            Error::upstream_full(
                "chain-seat",
                400,
                body.to_string(),
                None,
                Some("invalid_request_error".into()),
                None,
            )
        })
    }

    fn unavailable_always(_: &serde_json::Value, _: usize) -> Option<Error> {
        Some(unavailable())
    }

    fn accept(_: &serde_json::Value, _: usize) -> Option<Error> {
        None
    }

    fn refuse_then_unavailable(body: &serde_json::Value, _: usize) -> Option<Error> {
        Some(refuse_field(body, 0).unwrap_or_else(unavailable))
    }

    /// `from`'s request offering one tool, saying `parallel` about several
    /// calls in its own form when it says anything.
    fn request(from: From, parallel: Option<bool>) -> ChatRequest {
        let mut req = req_on(ALIAS);
        req.max_tokens = Some(1024);
        req.reasoning = None;
        req.routectl_internal.anthropic_thinking_display = None;
        req.routectl_internal.provenance = from;
        let tool = json!({"name": "lookup", "input_schema": {"type": "object"}});
        req.tools = Some(vec![routectl_core::ToolDef::Custom(
            serde_json::from_value(tool).expect("a custom tool"),
        )]);
        let mut client = json!({"model": ALIAS, "max_tokens": 1024,
            "messages": [{"role": "user", "content": "hello"}],
            "tools": [{"type": "function", "function": {"name": "lookup",
                "parameters": {"type": "object"}}}],
            "tool_choice": "required"});
        let dialect = match from {
            From::AnthropicIngress => {
                req.tool_choice = Some(json!({"type": "any"}));
                IngressDialect::Anthropic
            }
            From::ResponsesIngress => {
                req.tool_choice = Some(json!("required"));
                IngressDialect::Responses
            }
            _ => {
                req.tool_choice = Some(json!("required"));
                IngressDialect::Chat
            }
        };
        if let Some(parallel) = parallel {
            if from == From::AnthropicIngress {
                req.tool_choice = Some(json!({"type": "any",
                    "disable_parallel_tool_use": !parallel}));
            } else {
                req.provider_extras = Some(json!({ FIELD: parallel }));
            }
            client[FIELD] = json!(parallel);
        }
        req.routectl_internal.ingress_wire = Some(IngressWire {
            dialect,
            client_version: None,
            bytes: serde_json::to_vec(&client).expect("serialize").into(),
        });
        req
    }

    fn chat_router(seat: &Arc<ChainSeat>, extra_provider_toml: &str) -> Router {
        chain_router(
            &[(&format!("{OPENAI_COMPAT_TOML}{extra_provider_toml}"), seat)],
            ONE_ATTEMPT,
        )
    }

    fn chat_seat(respond: Respond) -> Arc<ChainSeat> {
        ChainSeat::new(Egress::OpenAiCompat, respond)
    }

    async fn send(router: &Router, req: ChatRequest) -> crate::router::Dispatched {
        router
            .complete_with_options(req, RouterOptions::new())
            .await
    }

    fn outcomes(router: &Router) -> Vec<FieldRepairOutcome> {
        router
            .wire_check_snapshot()
            .findings
            .iter()
            .filter_map(|finding| finding.field_repair_outcome)
            .collect()
    }

    /// Hold a self-identifying negative on the field for the first seat, of
    /// which `lapsed` says whether its deadline has passed.
    fn plant(router: &Router, lapsed: bool) {
        plant_on(router, LANE, lapsed);
    }

    /// [`plant`] on the lane keyed `lane`.
    fn plant_on(router: &Router, lane: &str, lapsed: bool) {
        use crate::learned_capability::{EntryVerdict, ExportedEntry};
        if !lapsed {
            crate::plant_acting_field_verdict_for_tests(router, lane, FIELD, 1);
            return;
        }
        let stamped = std::time::Instant::now();
        router
            .learned_registry()
            .import_entries(vec![ExportedEntry {
                state_key: lane.into(),
                feature_key: key(FIELD),
                provider_kind: router.provider_kind_for_state_key(lane).to_string(),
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

    /// One refusal is one repair, one charge and one verdict, whichever form
    /// the choice came in, and a dropped "one call" is reported lossy at every
    /// surface while still being learned. A dropped `true` cost nothing.
    #[tokio::test]
    async fn a_refused_choice_is_repaired_and_learned_once_and_only_one_call_counts_as_lost() {
        let mut cases: Vec<_> = CLIENTS.map(|from| (from, false)).to_vec();
        cases.push((From::OpenaiIngress, true));
        for (from, parallel) in cases {
            let name = format!("{from:?} {parallel}");
            let seat = chat_seat(refuse_field);
            let router = chat_router(&seat, "");

            let done = send(&router, request(from, Some(parallel))).await;

            assert!(done.result.is_ok(), "{name}");
            let bodies = seat.bodies();
            let mut repaired = bodies[0].clone();
            let sent = repaired.as_object_mut().expect("an object").remove(FIELD);
            assert_eq!(sent, Some(json!(parallel)), "{name}: premise");
            assert_eq!(bodies[1..], [repaired], "{name}: one retry");
            let [repair] = done.meta.field_repairs.as_slice() else {
                panic!("{name}: one record: {:?}", done.meta.field_repairs);
            };
            let (action, outcome, lost) = if parallel {
                ("field_drop_repair", FieldRepairOutcome::Repaired, 0)
            } else {
                (
                    "field_lossy_drop_repair",
                    FieldRepairOutcome::RepairedLossy,
                    1,
                )
            };
            assert_eq!(
                (repair.field_path, repair.action),
                (FIELD, action),
                "{name}"
            );
            assert!(repair.repair_succeeded && repair.learned, "{name}");
            assert_eq!(verdicts(&done.meta), vec![(key(FIELD), None)], "{name}");
            let counters = router.field_repair_counters();
            assert_eq!(counters.repair_attempted, 1, "{name}");
            assert_eq!(counters.repair_lossy, lost, "{name}");
            assert_eq!(counters.verdicts_learned, 1, "{name}");
            assert_eq!(outcomes(&router), vec![outcome], "{name}");
        }
    }

    /// The repair edits one attempt: the target after it is sent the client's
    /// choice in its own format, and a retry that failed teaches nothing.
    #[tokio::test]
    async fn a_failed_repaired_retry_learns_nothing_and_the_next_target_gets_the_choice() {
        for from in CLIENTS {
            let chat = chat_seat(refuse_then_unavailable);
            let anthropic = ChainSeat::new(Egress::Anthropic, accept);
            let router = chain_router(
                &[
                    (OPENAI_COMPAT_TOML, &chat),
                    (ANTHROPIC_API_TOML, &anthropic),
                ],
                ONE_ATTEMPT,
            );

            let done = send(&router, request(from, Some(false))).await;

            assert!(done.result.is_ok(), "{from:?}: the fallback serves");
            let bodies = chat.bodies();
            assert_eq!(bodies.len(), 2, "{from:?}");
            assert_eq!(bodies[1].get(FIELD), None, "{from:?}: premise: repaired");
            let fallback = &anthropic.bodies()[0];
            assert_eq!(
                fallback["tool_choice"],
                json!({"type": "any", "disable_parallel_tool_use": true}),
                "{from:?}",
            );
            assert_eq!(fallback["tools"].as_array().map(Vec::len), Some(1));
            assert!(verdicts(&done.meta).is_empty(), "{from:?}");
            assert_eq!(router.field_verdicts().snapshot_len(), 0, "{from:?}");
        }
    }

    /// A lapsed verdict is settled only by a body that carried the field: a
    /// success without it leaves the verdict, an accepted field clears it, and
    /// a refused one is repaired and learned again.
    #[tokio::test]
    async fn an_expired_refusal_is_retested_only_by_a_body_that_carries_the_field() {
        let mut toolless = request(From::AnthropicIngress, Some(false));
        toolless.tools = None;
        toolless.tool_choice = Some(json!({"type": "auto", "disable_parallel_tool_use": true}));
        let mut forbidden = request(From::ResponsesIngress, Some(false));
        forbidden.tool_choice = Some(json!("none"));
        let not_sent = [
            ("no setting", request(From::OpenaiIngress, None)),
            ("no callable tool", toolless),
            ("tools forbidden", forbidden),
            (
                "several allowed",
                request(From::AnthropicIngress, Some(true)),
            ),
        ];
        for (name, req) in not_sent {
            let seat = chat_seat(accept);
            let router = chat_router(&seat, "");
            plant(&router, true);

            let done = send(&router, req).await;

            assert!(done.result.is_ok(), "{name}");
            assert_eq!(seat.bodies()[0].get(FIELD), None, "{name}: premise");
            assert!(done.meta.cleared_capabilities.is_empty(), "{name}");
            assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}: kept");
        }
        for from in CLIENTS {
            let seat = chat_seat(accept);
            let router = chat_router(&seat, "");
            plant(&router, true);
            let done = send(&router, request(from, Some(false))).await;
            assert_eq!(
                seat.bodies()[0][FIELD],
                json!(false),
                "{from:?}: sent again"
            );
            assert_eq!(done.meta.cleared_capabilities.len(), 1, "{from:?}: cleared");
            assert_eq!(router.field_verdicts().snapshot_len(), 0, "{from:?}");

            let seat = chat_seat(refuse_field);
            let router = chat_router(&seat, "");
            plant(&router, true);
            let done = send(&router, request(from, Some(false))).await;
            assert!(done.result.is_ok(), "{from:?}");
            assert_eq!(seat.calls(), 2, "{from:?}: refused, then repaired");
            assert_eq!(verdicts(&done.meta), vec![(key(FIELD), None)], "{from:?}");
        }
    }

    /// Only a body that states one call tests the refusal again: another value
    /// neither takes a due retest nor clears the memory, due or lapsed, and
    /// the next one-call request, from any client, does both.
    #[tokio::test]
    async fn only_a_body_that_states_one_call_retests_a_learned_refusal() {
        let mut null = request(From::OpenaiIngress, None);
        null.provider_extras = Some(json!({ FIELD: null }));
        let mut toolless = request(From::OpenaiIngress, Some(false));
        toolless.tools = None;
        toolless.tool_choice = None;
        let mut forbidden = request(From::OpenaiIngress, Some(false));
        forbidden.tool_choice = Some(json!("none"));
        let cases = [
            (
                "several allowed",
                request(From::OpenaiIngress, Some(true)),
                json!(true),
            ),
            ("null", null, json!(null)),
            ("no tools", toolless, json!(false)),
            ("tools forbidden", forbidden, json!(false)),
        ];
        for (value, req, sent) in cases {
            for lapsed in [false, true] {
                for from in CLIENTS {
                    let name = format!("{value}, lapsed {lapsed}, then {from:?}");
                    let seat = chat_seat(accept);
                    let router = chat_router(&seat, "");
                    plant(&router, lapsed);
                    if !lapsed {
                        crate::make_field_canary_due_for_tests(&router, LANE, FIELD);
                    }

                    let other = send(&router, req.clone()).await;

                    assert!(other.result.is_ok(), "{name}");
                    let expected = lapsed.then_some(&sent);
                    assert_eq!(seat.bodies()[0].get(FIELD), expected, "{name}");
                    assert!(other.meta.cleared_capabilities.is_empty(), "{name}");
                    assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}: kept");

                    let one_call = send(&router, request(from, Some(false))).await;

                    assert!(one_call.result.is_ok(), "{name}");
                    assert_eq!(seat.bodies()[1][FIELD], json!(false), "{name}: retested");
                    assert_eq!(one_call.meta.cleared_capabilities.len(), 1, "{name}");
                    assert_eq!(router.field_verdicts().snapshot_len(), 0, "{name}: cleared");
                }
            }
        }
    }

    /// How long past its last refusal the one resident verdict is kept.
    fn remembered_for(router: &Router) -> std::time::Duration {
        let entries = router.learned_capability_snapshot();
        assert_eq!(entries.len(), 1, "one verdict");
        entries[0].expires_at - entries[0].last_seen
    }

    fn acted(meta: &crate::router::DispatchMeta) -> Vec<(Option<&'static str>, &'static str)> {
        meta.field_preflight
            .iter()
            .filter(|record| record.acted)
            .map(|record| (record.field_path, record.reason))
            .collect()
    }

    /// A choice left out before dispatch is reported and counted as lost, a
    /// subset of the pre-flight actions; the reactive counters do not move.
    #[tokio::test]
    async fn a_preflight_drop_counts_the_lost_choice_beside_the_action() {
        let mut cases: Vec<_> = CLIENTS.map(|from| (from, false, true)).to_vec();
        cases.push((From::OpenaiIngress, true, false));
        for (from, parallel, lossy) in cases {
            let name = format!("{from:?} {parallel}");
            let seat = chat_seat(refuse_field);
            let router = chat_router(&seat, "");
            plant(&router, false);

            let done = send(&router, request(from, Some(parallel))).await;

            assert!(done.result.is_ok(), "{name}");
            assert_eq!(seat.calls(), 1, "{name}: no refusal first");
            assert_eq!(seat.bodies()[0].get(FIELD), None, "{name}");
            let action = if lossy {
                "field_preflight_lossy_drop"
            } else {
                "field_preflight_drop"
            };
            assert_eq!(acted(&done.meta), vec![(Some(FIELD), action)], "{name}");
            let counters = router.field_repair_counters();
            assert_eq!(counters.preflight_actions, 1, "{name}");
            assert_eq!(counters.preflight_lossy_drops, u64::from(lossy), "{name}");
            assert_eq!((counters.repair_attempted, counters.repair_lossy), (0, 0));
        }
    }

    /// Mutation check: order the headline by class impact alone -> red (the
    /// line names the sampling drop, planned first).
    #[tokio::test]
    async fn the_preflight_warning_names_the_lost_choice_beside_a_drop_that_lost_nothing() {
        let seat = chat_seat(accept);
        let router = chat_router(&seat, "");
        plant(&router, false);
        crate::plant_acting_field_verdict_for_tests(&router, LANE, "top_p", 1);
        let mut req = request(From::AnthropicIngress, Some(false));
        req.top_p = Some(0.5);

        let (done, events) = routectl_testkit::with_capture(Box::pin(send(&router, req))).await;

        assert_eq!(
            acted(&done.meta),
            vec![
                (Some("top_p"), "field_preflight_drop"),
                (Some(FIELD), "field_preflight_lossy_drop"),
            ],
            "premise: both were dropped, the sampling field first",
        );
        let warned: Vec<_> = events
            .iter()
            .filter(|event| {
                event.message == crate::router::field_preflight::FIELD_PREFLIGHT_WARN_MESSAGE
            })
            .collect();
        assert_eq!(warned.len(), 1);
        assert_eq!(warned[0].field("field_path"), Some(FIELD));
        assert_eq!(
            warned[0].field("action"),
            Some("field_preflight_lossy_drop")
        );
        assert_eq!(warned[0].field("decisions_acted"), Some("2"));
    }

    /// Across a whole retest cycle each one-call request loses its choice once
    /// on the one target and is counted once there, by the pre-flight or by the
    /// retest's repair.
    #[tokio::test]
    async fn a_target_counts_the_dropped_choice_once_across_the_retest_cycle() {
        let seat = chat_seat(refuse_field);
        let router = chat_router(&seat, "");
        plant(&router, false);
        let mut requests = 0;
        let mut repairs = Vec::new();
        while seat.calls() == requests {
            requests += 1;
            assert!(requests < 1000, "no retest was ever sent");

            let done = send(&router, request(From::AnthropicIngress, Some(false))).await;

            assert!(done.result.is_ok());
            let counters = router.field_repair_counters();
            let lost = counters.repair_lossy + counters.preflight_lossy_drops;
            assert_eq!(lost, requests as u64, "request {requests}");
            repairs.extend(done.meta.field_repairs);
        }
        let counters = router.field_repair_counters();
        assert!(requests > 1, "premise: ordinary pre-flights came first");
        assert_eq!(counters.repair_lossy, 1, "the retest's repair");
        let reported: Vec<_> = repairs
            .iter()
            .map(|repair| (repair.action, repair.repair_succeeded, repair.learned))
            .collect();
        assert_eq!(reported, [("field_lossy_drop_repair", true, true)]);
        assert_eq!(outcomes(&router), vec![FieldRepairOutcome::RepairedLossy]);
        assert_eq!(router.field_verdicts().snapshot_len(), 1, "still learned");
        let fresh_seat = chat_seat(refuse_field);
        let fresh = chat_router(&fresh_seat, "");
        assert!(
            send(&fresh, request(From::AnthropicIngress, Some(false)))
                .await
                .result
                .is_ok()
        );
        assert_eq!(
            remembered_for(&router),
            remembered_for(&fresh),
            "a refused retest remembers for the ordinary time, no longer",
        );
    }

    /// What a refused operator value does, per client. `calls` are the values
    /// each upstream body carried, in order.
    #[tokio::test]
    async fn a_refused_operator_value_teaches_nothing_about_the_client() {
        type Values = Vec<Option<bool>>;
        type Case = (
            &'static str,
            Respond,
            From,
            Option<bool>,
            bool,
            Values,
            usize,
        );
        let chat = From::OpenaiIngress;
        let cases: Vec<Case> = vec![
            (
                "messages client",
                refuse_field,
                From::AnthropicIngress,
                Some(false),
                false,
                vec![Some(true)],
                0,
            ),
            (
                "responses client",
                refuse_field,
                From::ResponsesIngress,
                Some(false),
                false,
                vec![Some(true)],
                0,
            ),
            (
                "chat client, same value",
                refuse_field,
                chat,
                Some(true),
                false,
                vec![Some(true)],
                0,
            ),
            (
                "chat client, silent",
                refuse_field,
                chat,
                None,
                true,
                vec![Some(true), None],
                0,
            ),
            (
                "chat client, other value accepted",
                refuse_true,
                chat,
                Some(false),
                true,
                vec![Some(true), Some(false)],
                0,
            ),
            (
                "chat client, other value refused too",
                refuse_field,
                chat,
                Some(false),
                true,
                vec![Some(true), Some(false), None],
                1,
            ),
            (
                "chat client, silent, the error only points at the field",
                point_at_field,
                chat,
                None,
                true,
                vec![Some(true), None],
                0,
            ),
            (
                "chat client, other value, the error only points at the field",
                point_at_field,
                chat,
                Some(false),
                false,
                vec![Some(true), Some(false)],
                0,
            ),
        ];
        for (name, respond, from, client, served, calls, learned) in cases {
            let seat = chat_seat(respond);
            let router = chat_router(&seat, "payload_extras = { parallel_tool_calls = true }\n");

            let done = send(&router, request(from, client)).await;

            assert_eq!(done.result.is_ok(), served, "{name}");
            let sent: Values = seat
                .bodies()
                .iter()
                .map(|body| body.get(FIELD).map(|v| v.as_bool().expect("a boolean")))
                .collect();
            assert_eq!(sent, calls, "{name}");
            assert_eq!(verdicts(&done.meta).len(), learned, "{name}");
            assert_eq!(router.field_verdicts().snapshot_len(), learned, "{name}");
            assert_eq!(done.meta.field_repairs.len(), learned, "{name}");
        }
    }

    /// A learned refusal is about the client's setting, so an operator's value
    /// is still sent.
    #[tokio::test]
    async fn a_learned_refusal_leaves_an_operator_value_on_the_wire() {
        for from in CLIENTS {
            let seat = chat_seat(accept);
            let router = chat_router(&seat, "payload_extras = { parallel_tool_calls = true }\n");
            plant(&router, false);

            let done = send(&router, request(from, Some(false))).await;

            assert!(done.result.is_ok(), "{from:?}");
            assert_eq!(seat.bodies()[0][FIELD], json!(true), "{from:?}");
            assert_eq!(router.field_verdicts().snapshot_len(), 1, "{from:?}");
        }
    }

    /// Two objects under the key merge into one that is part the operator's, so
    /// a learned refusal neither drops it nor is settled by its success, on an
    /// ordinary request or one a retest is due on.
    #[tokio::test]
    async fn a_value_merged_from_client_and_operator_objects_is_not_the_clients() {
        for respond in [accept as Respond, refuse_field] {
            for due in [false, true] {
                let name = format!("due {due}");
                let seat = chat_seat(respond);
                let router = chat_router(
                    &seat,
                    "payload_extras = { parallel_tool_calls = { operator = true } }\n",
                );
                plant(&router, false);
                if due {
                    crate::make_field_canary_due_for_tests(&router, LANE, FIELD);
                }
                let mut req = request(From::OpenaiIngress, None);
                req.provider_extras = Some(json!({ FIELD: {"client": true} }));

                let done = send(&router, req).await;

                let merged = json!({"client": true, "operator": true});
                let sent: Vec<_> = seat
                    .bodies()
                    .iter()
                    .map(|b| b.get(FIELD).cloned())
                    .collect();
                assert_eq!(sent, [Some(merged)], "{name}");
                assert!(done.meta.cleared_capabilities.is_empty(), "{name}");
                assert!(verdicts(&done.meta).is_empty(), "{name}");
                assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}: kept");
            }
        }
    }

    /// An operator's value that is not a boolean is refused like any other of
    /// the operator's: a client of another format gets the error, a Chat client
    /// is retried once with its own request, a refusal learned from a client
    /// neither removes the value nor is settled by it. Whole and streamed.
    #[tokio::test]
    async fn a_refused_non_boolean_operator_value_is_the_operators() {
        fn refuse_non_boolean(body: &serde_json::Value, _: usize) -> Option<Error> {
            body.get(FIELD)
                .filter(|v| !v.is_boolean())
                .map(|_| refusal())
        }
        for (literal, value) in [
            ("\"no\"", json!("no")),
            ("0", json!(0)),
            ("[]", json!([])),
            ("{ a = 1 }", json!({"a": 1})),
        ] {
            for from in CLIENTS {
                for learned in [false, true] {
                    for stream in [false, true] {
                        // Arrange
                        let name = format!("{literal}, {from:?}, {learned}, {stream}");
                        let seat = chat_seat(refuse_non_boolean);
                        let extras = format!("payload_extras = {{ {FIELD} = {literal} }}\n");
                        let router = chat_router(&seat, &extras);
                        if learned {
                            plant(&router, false);
                        }
                        let req = request(from, Some(false));

                        // Act
                        let (served, meta) = if stream {
                            let done = router.stream_with_options(req, RouterOptions::new()).await;
                            (done.result.is_ok(), done.meta)
                        } else {
                            let done = send(&router, req).await;
                            (done.result.is_ok(), done.meta)
                        };

                        // Assert
                        let sent: Vec<_> = seat
                            .bodies()
                            .iter()
                            .map(|b| b.get(FIELD).cloned())
                            .collect();
                        let own = from == From::OpenaiIngress;
                        let mut expected = vec![Some(value.clone())];
                        expected.extend(own.then_some(Some(json!(false))));
                        assert_eq!((served, sent), (own, expected), "{name}");
                        assert!(verdicts(&meta).is_empty(), "{name}");
                        assert!(meta.cleared_capabilities.is_empty(), "{name}");
                        assert_eq!(
                            router.field_verdicts().snapshot_len(),
                            usize::from(learned),
                            "{name}"
                        );
                    }
                }
            }
        }
    }

    /// The loss counters count targets, not requests: a target that left the
    /// choice out and failed, then one that refused it, are one loss each.
    #[tokio::test]
    async fn each_target_that_drops_the_choice_counts_its_own_loss() {
        for from in CLIENTS {
            let first = chat_seat(unavailable_always);
            let second = chat_seat(refuse_field);
            let router = chain_router(
                &[(OPENAI_COMPAT_TOML, &first), (OPENAI_COMPAT_TOML, &second)],
                ONE_ATTEMPT,
            );
            plant(&router, false);

            let done = send(&router, request(from, Some(false))).await;

            assert!(done.result.is_ok(), "{from:?}: the second target serves");
            assert_eq!(first.bodies()[0].get(FIELD), None, "{from:?}: left out");
            assert_eq!((first.calls(), second.calls()), (1, 2), "{from:?}");
            let counters = router.field_repair_counters();
            assert_eq!(
                (counters.preflight_lossy_drops, counters.repair_lossy),
                (1, 1),
                "{from:?}",
            );
        }
    }

    /// The learned key and the operator's override of it never move a target:
    /// `force_supported` sends the field again, `unsupported` does nothing.
    #[tokio::test]
    async fn neither_a_verdict_nor_an_override_on_the_setting_changes_the_order() {
        let force = "force_supported";
        for (name, list, first_value) in [
            ("learned alone", None, None),
            ("forced", Some(force), Some(json!(false))),
            ("unsupported", Some("unsupported"), None),
        ] {
            for from in CLIENTS {
                let first = chat_seat(accept);
                let second = chat_seat(accept);
                let overrides = list.map_or(String::new(), |list| {
                    format!(
                        "\n[capability.overrides.p0]\n{list} = [\"{}\"]\n",
                        key(FIELD)
                    )
                });
                let router = chain_router(
                    &[(OPENAI_COMPAT_TOML, &first), (OPENAI_COMPAT_TOML, &second)],
                    &format!("{ONE_ATTEMPT}{overrides}"),
                );
                plant(&router, false);

                let (done, events) = routectl_testkit::with_capture(Box::pin(send(
                    &router,
                    request(from, Some(false)),
                )))
                .await;

                assert!(done.result.is_ok(), "{name} {from:?}");
                assert_eq!((first.calls(), second.calls()), (1, 0), "{name} {from:?}");
                assert_eq!(first.bodies()[0].get(FIELD), first_value.as_ref(), "{name}");
                assert!(
                    events
                        .iter()
                        .all(|event| event.field("event") != Some("route_away")),
                    "{name} {from:?}: no target was moved",
                );
            }
        }
    }

    include!("field_repair_one_call_member_tests.rs");
}
