// The "none" an OpenAI-format body sends for a client that turned thinking off,
// refused by the upstream: replaced by the lowest level the refusal lists, or
// left out when the setting itself is refused, learned, applied before sending
// to the next request and kept across a restart. Seats run the real egress
// body assembly, so every assertion reads the body an upstream would receive.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, requests and readers.

#[cfg(all(feature = "bedrock", feature = "openai-responses"))]
mod thinking_off {
    use super::*;

    use routectl_core::RequestProvenance;
    use routectl_core::wire_check::IngressDialect;
    use routectl_providers::openai_responses::AuthKind;

    const OFF_PATH: &str = "output_config.effort.none";

    /// One OpenAI-format lane: its name, provider entry and body assembly.
    type Lane = (&'static str, &'static str, Egress);

    const LANES: [Lane; 5] = [
        ("chat", OPENAI_COMPAT_TOML, Egress::OpenAiCompat),
        (
            "chat mantle",
            "format = \"openai-chat\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\n\
             credential = \"literal:k\"\nauth = \"bearer\"\n",
            Egress::OpenAiCompat,
        ),
        (
            "responses",
            "format = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\n\
             credential = \"literal:k\"\nauth = \"bearer\"\n",
            Egress::OpenAiResponses(AuthKind::ApiKey),
        ),
        (
            "responses chatgpt login",
            "format = \"openai-responses\"\nbase_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"literal:k\"\nauth = \"bearer\"\naccount_id_ref = \"literal:a\"\n",
            Egress::OpenAiResponses(AuthKind::ChatgptOauth),
        ),
        (
            "responses mantle",
            "format = \"openai-responses\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\n\
             credential = \"literal:k\"\nauth = \"bearer\"\n",
            Egress::OpenAiResponses(AuthKind::BedrockMantle),
        ),
    ];

    /// What a body says about thinking: the Chat setting or the whole Responses
    /// object.
    fn said(body: &serde_json::Value) -> Option<serde_json::Value> {
        body.get("reasoning_effort")
            .or_else(|| body.get("reasoning"))
            .cloned()
    }

    fn all_said(seat: &ChainSeat) -> Vec<Option<serde_json::Value>> {
        seat.bodies().iter().map(said).collect()
    }

    /// `level` as a lane's body states it, with nothing beside it.
    fn states(egress: Egress, level: &str) -> Option<serde_json::Value> {
        Some(match egress {
            Egress::OpenAiCompat => json!(level),
            _ => json!({ "effort": level }),
        })
    }

    fn effort_of(body: &serde_json::Value) -> Option<String> {
        let said = said(body)?;
        let level = said.get("effort").unwrap_or(&said);
        level.as_str().map(str::to_string)
    }

    fn param_of(body: &serde_json::Value) -> &'static str {
        if body.get("reasoning").is_some() {
            "reasoning.effort"
        } else {
            "reasoning_effort"
        }
    }

    /// An OpenAI refusal as its egress surfaces it.
    fn openai_refusal(message: &str, param: &serde_json::Value, code: Option<&str>) -> Error {
        let envelope = json!({"error": {
            "message": message, "type": "invalid_request_error", "param": param, "code": code}});
        Error::upstream_full(
            "chain-seat",
            400,
            envelope.to_string(),
            None,
            Some("invalid_request_error".into()),
            code.map(str::to_string),
        )
    }

    /// Refuse "none" listing `levels`, in the words each API uses.
    fn levels_refused(body: &serde_json::Value, levels: &str) -> Error {
        let param = param_of(body);
        let head = if param == "reasoning.effort" {
            "Unsupported value: 'none' is not supported with the 'gpt-5.6-terra' model."
        } else {
            "Unsupported value: 'reasoning_effort' does not support 'none' with this model."
        };
        let message = format!("{head} Supported values are: {levels}.");
        openai_refusal(&message, &json!(param), Some("unsupported_value"))
    }

    fn is_off(body: &serde_json::Value) -> bool {
        effort_of(body).as_deref() == Some("none")
    }

    /// The listed levels are out of order: the lowest is picked by rank, not by
    /// place.
    fn names_levels(body: &serde_json::Value, _: usize) -> Option<Error> {
        is_off(body).then(|| levels_refused(body, "'high', 'low', and 'medium'"))
    }

    fn refuses_the_setting(body: &serde_json::Value, _: usize) -> Option<Error> {
        is_off(body).then(|| {
            let param = param_of(body);
            let message =
                format!("Unsupported parameter: '{param}' is not supported with this model.");
            openai_refusal(&message, &json!(param), Some("unsupported_parameter"))
        })
    }

    /// A request with thinking turned off as the ingress of each client format
    /// parses it.
    fn clients() -> [(&'static str, ChatRequest); 3] {
        let base = |reasoning, provenance, dialect, client: serde_json::Value| {
            let mut req = compat_req(&[]);
            req.reasoning = Some(reasoning);
            req.routectl_internal.provenance = provenance;
            req.routectl_internal.ingress_wire = Some(routectl_core::wire_check::IngressWire {
                dialect,
                client_version: None,
                bytes: serde_json::to_vec(&client).expect("serialize").into(),
            });
            req
        };
        let effort = |level: &str| ReasoningConfig {
            effort: Some(level.into()),
            ..Default::default()
        };
        let mut messages = base(
            ReasoningConfig {
                enabled: Some(false),
                ..Default::default()
            },
            RequestProvenance::AnthropicIngress,
            IngressDialect::Anthropic,
            json!({"model": ALIAS, "max_tokens": 1024, "thinking": {"type": "disabled"},
                   "messages": [{"role": "user", "content": "hello"}]}),
        );
        messages.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(
            routectl_core::ThinkingObject::from_client(json!({"type": "disabled"}))
                .expect("an object"),
        );
        [
            (
                "chat",
                base(
                    effort("none"),
                    RequestProvenance::OpenaiIngress,
                    IngressDialect::Chat,
                    json!({"model": ALIAS, "max_tokens": 1024, "reasoning_effort": "none",
                           "messages": [{"role": "user", "content": "hello"}]}),
                ),
            ),
            ("messages", messages),
            (
                "responses",
                base(
                    effort("none"),
                    RequestProvenance::ResponsesIngress,
                    IngressDialect::Responses,
                    json!({"model": ALIAS, "input": "hello", "max_output_tokens": 1024,
                           "reasoning": {"effort": "none"}}),
                ),
            ),
        ]
    }

    fn asking_for(level: &str, mut req: ChatRequest) -> ChatRequest {
        req.reasoning = Some(ReasoningConfig {
            effort: Some(level.into()),
            ..Default::default()
        });
        req
    }

    /// The ledger rows of what `meta` learned, values included.
    fn ledger(
        meta: &crate::router::DispatchMeta,
    ) -> crate::router::bedrock_learn_breadth_tests::Ledger {
        let rows = crate::router::bedrock_learn_breadth_tests::persisted_rows(meta)
            .into_iter()
            .zip(&meta.learned_capabilities)
            .map(|(row, event)| {
                row.with_upstream_token(event.value.as_ref().map(VerdictValue::encode))
            })
            .collect();
        crate::router::bedrock_learn_breadth_tests::Ledger(rows)
    }

    /// The refusal is repaired once, and what it taught answers the next request
    /// and the first one after a restart, whole and streamed, whoever the client.
    ///
    /// Mutation checks: pick the highest listed level in `ranked_edit_value` ->
    /// red on the level rows; answer `Self::Drop` for a refused setting in
    /// `for_rejection` -> red on the setting rows (nothing is learned).
    #[tokio::test]
    async fn a_refused_none_is_repaired_learned_and_kept_across_a_restart() {
        type Refusal = (&'static str, Respond, Option<&'static str>, &'static str);
        let refusals: [Refusal; 2] = [
            ("levels", names_levels, Some("low"), "low"),
            ("setting", refuses_the_setting, None, "omit"),
        ];
        for (lane, toml, egress) in LANES {
            for (refusal, respond, repaired, stored) in refusals {
                for (client, req) in clients() {
                    for walk in [Walk::Complete, Walk::Stream] {
                        // Arrange
                        let label = format!("{client} on {lane}, {refusal}, {walk:?}");
                        let seat = ChainSeat::new(egress, respond);
                        let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);
                        let off = states(egress, "none");
                        let after = repaired.and_then(|level| states(egress, level));

                        // Act
                        let (first, ok) = on_walk(&router, walk, req.clone()).await;
                        acknowledge_meta(&router, &first);
                        let (second, next_ok) = on_walk(&router, walk, req.clone()).await;
                        let fresh = ChainSeat::new(egress, respond);
                        let restarted = chain_router(&[(toml, &fresh)], ONE_ATTEMPT);
                        let _ = restarted.rebuild_learned_from_ledger(&ledger(&first));
                        let (_, last_ok) = on_walk(&restarted, walk, req.clone()).await;

                        // Assert
                        assert!(ok && next_ok && last_ok, "{label}");
                        assert_eq!(
                            all_said(&seat),
                            [off, after.clone(), after.clone()],
                            "{label}"
                        );
                        assert_eq!(all_said(&fresh), [after], "{label}: restarted");
                        assert_eq!(
                            verdicts(&first),
                            [(key(OFF_PATH), Some(VerdictValue::Shape(stored)))],
                            "{label}"
                        );
                        assert_eq!(succeeded(&first), [(OFF_PATH, true, true)], "{label}");
                        assert!(second.field_repairs.is_empty(), "{label}");
                        let outcomes = effort_rejection_outcomes(&router);
                        assert!(
                            !outcomes.is_empty()
                                && outcomes.iter().all(|outcome| {
                                    *outcome
                                        != crate::wire_check_state::FieldRepairOutcome::Unrepaired
                                }),
                            "{label}: the refusal joins its repair: {outcomes:?}"
                        );
                    }
                }
            }
        }
    }

    /// What a refused "none" teaches is about "none" alone: a client that asks
    /// for a level, or says nothing, is sent on as before.
    #[tokio::test]
    async fn a_learned_none_changes_no_request_that_asks_for_thinking() {
        for (lane, toml, egress) in LANES {
            for respond in [names_levels as Respond, refuses_the_setting] {
                // Arrange
                let seat = ChainSeat::new(egress, respond);
                let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);
                let [(_, req), ..] = clients();
                let (first, _) = on_walk(&router, Walk::Complete, req.clone()).await;
                acknowledge_meta(&router, &first);
                let mut silent = req.clone();
                silent.reasoning = None;

                // Act
                let high = asking_for("high", req);
                let (_, high_ok) = on_walk(&router, Walk::Complete, high).await;
                let (_, silent_ok) = on_walk(&router, Walk::Complete, silent).await;

                // Assert
                assert!(high_ok && silent_ok, "{lane}");
                let bodies = seat.bodies();
                assert_eq!(bodies.len(), 4, "{lane}");
                assert_eq!(effort_of(&bodies[2]).as_deref(), Some("high"), "{lane}");
                assert_eq!(said(&bodies[3]), None, "{lane}");
            }
        }
    }

    /// Every wording of a Chat refusal the readers know, and those they must not
    /// take for one.
    #[tokio::test]
    async fn a_chat_refusal_of_none_is_read_in_every_known_wording() {
        const SERDE: &str =
            "unknown variant `none`, expected one of `low`, `medium`, `high` at line 1 column 9";
        const UNRECOGNIZED: &str = "Unrecognized request argument supplied: reasoning_effort";
        const LEVELS: &str =
            "This model does not support effort level 'none'. Supported levels: high, low.";
        let field = || json!("reasoning_effort");
        // (message, error.param, error.code, the level of the retry, or a retry
        // without the setting)
        type Row = (
            &'static str,
            serde_json::Value,
            Option<&'static str>,
            Option<&'static str>,
        );
        let repaired: [Row; 11] = [
            (
                "Invalid value: 'none'. Supported values are: 'medium', 'low', and 'high'.",
                field(),
                Some("invalid_value"),
                Some("low"),
            ),
            (
                "Unsupported value: 'none' is not supported with the 'm' model. Supported values are: 'low', 'minimal', and 'high'.",
                field(),
                Some("unsupported_value"),
                Some("minimal"),
            ),
            (LEVELS, field(), None, Some("low")),
            (LEVELS, json!(null), None, Some("low")),
            (
                "Input should be 'low', 'medium' or 'high'",
                field(),
                None,
                Some("low"),
            ),
            (
                "reasoning_effort: Input should be 'low', 'medium' or 'high'",
                json!(null),
                None,
                Some("low"),
            ),
            (SERDE, field(), None, Some("low")),
            (SERDE, json!(null), None, Some("low")),
            (UNRECOGNIZED, json!(null), None, None),
            (UNRECOGNIZED, field(), None, None),
            (
                "no such thing",
                field(),
                Some("unsupported_parameter"),
                None,
            ),
        ];
        for (message, param, code, level) in repaired {
            // Arrange
            let label = format!("{message} param={param} code={code:?}");
            REFUSAL.set(Some((message, param, code)));
            let seat = ChainSeat::new(Egress::OpenAiCompat, planted);
            let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
            let [(_, req), ..] = clients();

            // Act
            let (_, ok) = on_walk(&router, Walk::Complete, req).await;

            // Assert
            assert!(ok, "{label}");
            assert_eq!(
                all_said(&seat),
                [Some(json!("none")), level.map(|level| json!(level))],
                "{label}"
            );
        }
    }

    /// A wording that refuses a parameter: the text before its name, the text
    /// after it, and the code it is sent with.
    type Wording = (&'static str, &'static str, Option<&'static str>);

    const FIELD_REFUSALS: [Wording; 3] = [
        (
            "Unsupported parameter: '",
            "' is not supported with this model.",
            Some("unsupported_parameter"),
        ),
        ("Unknown parameter: '", "'.", Some("unknown_parameter")),
        ("Unrecognized request argument supplied: ", "", None),
    ];

    /// What `error.param` names beside a refusal of the effort.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Param {
        Effort,
        Null,
        Another,
    }

    thread_local! {
        /// The wording and the `error.param` [`refuses_in_wording`] answers with.
        static WORDING: std::cell::Cell<(Wording, Param)> =
            const { std::cell::Cell::new((FIELD_REFUSALS[0], Param::Effort)) };
    }

    /// Refuse any effort the body states.
    fn refuses_in_wording(body: &serde_json::Value, _: usize) -> Option<Error> {
        effort_of(body)?;
        let ((lead_in, close, code), param) = WORDING.get();
        let named = param_of(body);
        let param = match param {
            Param::Effort => json!(named),
            Param::Null => json!(null),
            Param::Another => json!("top_p"),
        };
        let code = code.filter(|_| param == json!(named));
        Some(openai_refusal(
            &format!("{lead_in}{named}{close}"),
            &param,
            code,
        ))
    }

    /// Each wording that refuses the effort does the same to a "none" and to a
    /// level, on every lane and for every client. A "none" is left out and the
    /// refusal remembered; without an `error.param` a Responses lane reads no
    /// field, so nothing is remembered there. Where `error.param` names another
    /// member, and for a level, the refusal reaches the client.
    ///
    /// Mutation check: drop any one template from `unsupported_parameter` ->
    /// red on that wording.
    #[tokio::test]
    async fn a_refused_effort_is_answered_alike_in_every_wording() {
        for (lane, toml, egress) in LANES {
            let is_chat = matches!(egress, Egress::OpenAiCompat);
            for wording in FIELD_REFUSALS {
                for param in [Param::Effort, Param::Null, Param::Another] {
                    for (client, mut off) in clients() {
                        if client == "responses" {
                            off.provider_extras =
                                Some(json!({"reasoning": {"summary": "concise"}}));
                        }
                        let high = asking_for("high", off.clone());
                        for (level, req) in [("none", off), ("high", high)] {
                            // Arrange
                            let label =
                                format!("{level} of {client} on {lane}, {}, {param:?}", wording.0);
                            WORDING.set((wording, param));
                            let seat = ChainSeat::new(egress, refuses_in_wording);
                            let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);

                            // Act
                            let (first, ok) = on_walk(&router, Walk::Complete, req.clone()).await;
                            acknowledge_meta(&router, &first);
                            let (_, next_ok) = on_walk(&router, Walk::Complete, req).await;

                            // Assert
                            let is_answered = level == "none" && param != Param::Another;
                            let is_learned = is_answered && (is_chat || param == Param::Effort);
                            assert_eq!([ok, next_ok], [is_answered; 2], "{label}");
                            let sent: Vec<_> = seat.bodies().iter().map(effort_of).collect();
                            let stated = Some(level.to_string());
                            let expected = match (is_answered, is_learned) {
                                (false, _) => vec![stated.clone(), stated],
                                (true, true) => vec![stated, None, None],
                                (true, false) => vec![stated.clone(), None, stated, None],
                            };
                            assert_eq!(sent, expected, "{label}");
                            if level == "none" {
                                assert_eq!(all_said(&seat)[0], states(egress, "none"), "{label}");
                            }
                            let learned = if is_learned {
                                vec![(key(OFF_PATH), Some(VerdictValue::Shape("omit")))]
                            } else {
                                vec![]
                            };
                            assert_eq!(verdicts(&first), learned, "{label}");
                        }
                    }
                }
            }
        }
    }

    thread_local! {
        /// What [`planted`] refuses "none" with.
        static REFUSAL: std::cell::RefCell<Option<(&'static str, serde_json::Value, Option<&'static str>)>> =
            const { std::cell::RefCell::new(None) };
    }

    fn planted(body: &serde_json::Value, _: usize) -> Option<Error> {
        is_off(body).then(|| {
            REFUSAL.with_borrow(|planted| {
                let (message, param, code) = planted.as_ref().expect("a planted refusal");
                openai_refusal(message, param, *code)
            })
        })
    }

    /// A refused level is not one of the rows a Chat lane repairs: the refusal
    /// reaches the client, though it lists other levels.
    #[tokio::test]
    async fn a_refused_level_on_a_chat_lane_still_reaches_the_client() {
        fn refuse_high(body: &serde_json::Value, _: usize) -> Option<Error> {
            (effort_of(body).as_deref() == Some("high")).then(|| {
                openai_refusal(
                    "Unsupported value: 'high' is not supported with the 'm' model. Supported values are: 'none', 'low', and 'medium'.",
                    &json!("reasoning_effort"),
                    Some("unsupported_value"),
                )
            })
        }
        for (lane, toml, egress) in &LANES[..2] {
            let seat = ChainSeat::new(*egress, refuse_high);
            let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);
            let [(_, req), ..] = clients();

            let (meta, ok) = on_walk(&router, Walk::Complete, asking_for("high", req)).await;

            assert!(!ok, "{lane}");
            assert_eq!(all_said(&seat), [Some(json!("high"))], "{lane}");
            assert!(meta.field_repairs.is_empty(), "{lane}");
            assert!(meta.learned_capabilities.is_empty(), "{lane}");
        }
    }

    /// "none" turns thinking off, so it never stands in for a refused level,
    /// though the refusal lists it.
    #[tokio::test]
    async fn none_never_replaces_a_refused_level() {
        fn refuse_low(body: &serde_json::Value, _: usize) -> Option<Error> {
            (effort_of(body).as_deref() == Some("low")).then(|| {
                openai_refusal(
                    "Unsupported value: 'low' is not supported with the 'm' model. Supported values are: 'none'.",
                    &json!("reasoning.effort"),
                    Some("unsupported_value"),
                )
            })
        }
        let (lane, toml, egress) = LANES[2];
        let seat = ChainSeat::new(egress, refuse_low);
        let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);
        let [(_, req), ..] = clients();

        let (_, ok) = on_walk(&router, Walk::Complete, asking_for("low", req)).await;

        assert!(!ok, "{lane}");
        assert_eq!(seat.calls(), 1, "{lane}");
    }

    /// Learning switched off, and a server on this machine: each request is
    /// repaired and none is remembered.
    #[tokio::test]
    async fn a_refused_none_is_repaired_again_where_nothing_is_learned() {
        const LOCAL: &str = "format = \"openai-chat\"\nbase_url = \"http://localhost:18080/v1\"\n\
                             credential = \"literal:k\"\nauth = \"bearer\"\n";
        for (name, toml, settings) in [
            ("learning off", OPENAI_COMPAT_TOML, learning_toml(false)),
            ("local", LOCAL, ONE_ATTEMPT.to_string()),
        ] {
            for (respond, level) in [
                (names_levels as Respond, Some(json!("low"))),
                (refuses_the_setting, None),
            ] {
                let seat = ChainSeat::new(Egress::OpenAiCompat, respond);
                let router = chain_router(&[(toml, &seat)], &settings);
                let [(_, req), ..] = clients();

                for request in 1..=2 {
                    let (meta, ok) = on_walk(&router, Walk::Complete, req.clone()).await;

                    assert!(ok, "{name}, request {request}");
                    let one = [Some(json!("none")), level.clone()];
                    assert_eq!(all_said(&seat), vec![one; request].concat(), "{name}");
                    assert_eq!(succeeded(&meta), [(OFF_PATH, true, false)], "{name}");
                    assert_taught_nothing(&router, &meta, name);
                }
            }
        }
    }

    /// The first target answers with the repair and, once it has taught, before
    /// it is sent: the refusal moves no request to the next target.
    #[tokio::test]
    async fn a_learned_none_keeps_its_target_first_in_a_chain() {
        for (lane, toml, egress) in LANES {
            for respond in [names_levels as Respond, refuses_the_setting] {
                // Arrange
                let first = ChainSeat::new(egress, respond);
                let next = ChainSeat::new(egress, |_, _| None);
                let router = chain_router(&[(toml, &first), (toml, &next)], ONE_ATTEMPT);
                let [_, (_, req), _] = clients();

                // Act
                let (meta, ok) = on_walk(&router, Walk::Complete, req.clone()).await;
                acknowledge_meta(&router, &meta);
                let (_, next_ok) = on_walk(&router, Walk::Complete, req).await;

                // Assert
                assert!(ok && next_ok, "{lane}");
                assert_eq!((first.calls(), next.calls()), (3, 0), "{lane}");
                let shown = router.shown_refusal_for_tests(
                    &meta.learned_capabilities[0].state_key,
                    &key(OFF_PATH),
                );
                let edit = if respond(&json!({"reasoning_effort": "none"}), 0)
                    .is_some_and(|err| err.to_string().contains("Supported values"))
                {
                    "changed"
                } else {
                    "removed"
                };
                assert!(format!("{shown:?}").contains(edit), "{lane}: {shown:?}");
            }
        }
    }

    /// A target after one that repaired is sent the client's own request.
    #[tokio::test]
    async fn the_target_after_a_failed_repair_is_sent_none() {
        fn refuse_then_fail(body: &serde_json::Value, at: usize) -> Option<Error> {
            names_levels(body, at).or_else(|| Some(unavailable()))
        }
        let first = ChainSeat::new(Egress::OpenAiCompat, refuse_then_fail);
        let next = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
        let seats = [(OPENAI_COMPAT_TOML, &first), (OPENAI_COMPAT_TOML, &next)];
        let router = chain_router(&seats, ONE_ATTEMPT);
        let [(_, req), ..] = clients();

        let (meta, ok) = on_walk(&router, Walk::Complete, req).await;

        assert!(ok);
        assert_eq!(all_said(&first), [Some(json!("none")), Some(json!("low"))]);
        assert_eq!(all_said(&next), [Some(json!("none"))]);
        assert!(
            meta.learned_capabilities.is_empty(),
            "the retry proved nothing"
        );
    }

    /// A Responses client's own summary goes out beside neither its "none" nor
    /// the level that replaces it, and not alone when the setting is refused.
    #[tokio::test]
    async fn a_responses_clients_summary_is_sent_with_no_attempt_of_its_none() {
        for (respond, after) in [
            (names_levels as Respond, Some(json!({"effort": "low"}))),
            (refuses_the_setting, None),
        ] {
            let (lane, toml, egress) = LANES[2];
            let seat = ChainSeat::new(egress, respond);
            let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);
            let [.., (_, mut req)] = clients();
            req.provider_extras = Some(json!({"reasoning": {"summary": "concise"}}));

            let (_, ok) = on_walk(&router, Walk::Complete, req).await;

            assert!(ok, "{lane}");
            assert_eq!(all_said(&seat), [states(egress, "none"), after], "{lane}");
        }
    }

    fn refuses_in_unknown_words(body: &serde_json::Value, _: usize) -> Option<Error> {
        is_off(body).then(|| openai_refusal("no such thing", &json!(null), None))
    }

    /// The wire check compares a retry with what a client of the same format sent,
    /// so each repair says what it changed there.
    #[tokio::test]
    async fn a_repaired_none_leaves_no_unexplained_difference() {
        let [chat, _, responses] = clients();
        for ((lane, toml, egress), (_, req)) in [(LANES[0], chat), (LANES[2], responses)] {
            for respond in [
                names_levels as Respond,
                refuses_the_setting,
                refuses_in_unknown_words,
            ] {
                let seat = ChainSeat::new(egress, respond);
                let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);

                let (_, ok) = on_walk(&router, Walk::Complete, req.clone()).await;

                assert!(ok, "{lane}");
                assert_eq!(seat.calls(), 2, "{lane}");
                let unexplained: Vec<_> = router
                    .wire_check_snapshot()
                    .findings
                    .into_iter()
                    .filter(|finding| finding.class.is_some())
                    .filter(|finding| finding.path.as_str().contains("reasoning"))
                    .collect();
                assert!(unexplained.is_empty(), "{lane}: {unexplained:?}");
            }
        }
    }

    /// With learning off and on a server of this machine an unreadable refusal is
    /// answered as anywhere else: one more call on each turn, nothing kept.
    #[tokio::test]
    async fn an_unreadable_refusal_is_repaired_where_nothing_is_learned() {
        const LOCAL: &str = "format = \"openai-chat\"\nbase_url = \"http://localhost:18080/v1\"\n\
                             credential = \"literal:k\"\nauth = \"bearer\"\n";
        for (name, toml, settings) in [
            ("learning off", OPENAI_COMPAT_TOML, learning_toml(false)),
            ("local", LOCAL, ONE_ATTEMPT.to_string()),
        ] {
            let seat = ChainSeat::new(Egress::OpenAiCompat, refuses_in_unknown_words);
            let router = chain_router(&[(toml, &seat)], &settings);
            let [(_, req), ..] = clients();

            for request in 1..=2 {
                let (meta, ok) = on_walk(&router, Walk::Complete, req.clone()).await;

                assert!(ok, "{name}, request {request}");
                let one = [Some(json!("none")), None];
                assert_eq!(all_said(&seat), vec![one; request].concat(), "{name}");
                assert_taught_nothing(&router, &meta, name);
            }
        }
    }

    /// A lapsed refusal tested again and answered by leaving "none" out was not
    /// disproved: the entry stays for the next turn to test.
    #[tokio::test]
    async fn an_unreadable_refusal_neither_clears_nor_renews_a_lapsed_verdict() {
        fn first_levels_then_unknown(body: &serde_json::Value, at: usize) -> Option<Error> {
            if at == 0 {
                names_levels(body, at)
            } else {
                refuses_in_unknown_words(body, at)
            }
        }
        for walk in [Walk::Complete, Walk::Stream] {
            // Arrange
            let seat = ChainSeat::new(Egress::OpenAiCompat, first_levels_then_unknown);
            let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
            let [(_, req), ..] = clients();
            let (learned, _) = on_walk(&router, walk, req.clone()).await;
            acknowledge_meta(&router, &learned);
            let event = &learned.learned_capabilities[0];
            assert!(
                router.learned_registry().expire_keyed(
                    &event.state_key,
                    &event.capability_key,
                    &event.provider_kind,
                    std::time::Instant::now(),
                ),
                "{walk:?}: premise: lapsed"
            );

            // Act
            let (meta, ok) = on_walk(&router, walk, req).await;

            // Assert
            assert!(ok, "{walk:?}");
            assert_eq!(
                all_said(&seat)[2..],
                [Some(json!("none")), None],
                "{walk:?}"
            );
            assert!(meta.learned_capabilities.is_empty(), "{walk:?}");
            assert!(meta.cleared_capabilities.is_empty(), "{walk:?}");
            assert_eq!(router.learned_registry().snapshot().len(), 1, "{walk:?}");
        }
    }

    /// The retry draws the allowance every repair of the request shares: with
    /// one left it is made, with none left the refusal reaches the client.
    #[tokio::test]
    async fn an_unreadable_refusal_is_answered_from_the_shared_allowance() {
        const KEYS: [&str; 4] = [
            "temperature",
            "top_p",
            "presence_penalty",
            "frequency_penalty",
        ];
        fn refuse_keys_then_none(body: &serde_json::Value, at: usize) -> Option<Error> {
            refuse_first_of(&KEYS, body).or_else(|| refuses_in_unknown_words(body, at))
        }
        fn refuse_member_too(body: &serde_json::Value, at: usize) -> Option<Error> {
            refuse_first_of(&KEYS, body)
                .or_else(|| {
                    body.get("zz_member").map(|_| {
                        openai_refusal(
                            "Unsupported parameter: 'zz_member' is not supported with this model.",
                            &json!("zz_member"),
                            Some("unsupported_parameter"),
                        )
                    })
                })
                .or_else(|| refuses_in_unknown_words(body, at))
        }
        for (name, respond, with_member, is_served) in [
            ("one left", refuse_keys_then_none as Respond, false, true),
            ("none left", refuse_member_too, true, false),
        ] {
            // Arrange
            let seat = ChainSeat::new(Egress::OpenAiCompat, respond);
            let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
            let mut req = compat_req(&KEYS);
            req.reasoning = Some(ReasoningConfig {
                effort: Some("none".into()),
                ..Default::default()
            });
            let mut client = json!({"model": ALIAS, "max_tokens": 1024,
                "reasoning_effort": "none",
                "messages": [{"role": "user", "content": "hello"}]});
            for key in KEYS {
                client[key] = json!(0.5);
            }
            if with_member {
                req.provider_extras = Some(json!({"zz_member": true}));
                client["zz_member"] = json!(true);
            }
            req.routectl_internal.ingress_wire = Some(routectl_core::wire_check::IngressWire {
                dialect: IngressDialect::Chat,
                client_version: None,
                bytes: serde_json::to_vec(&client).expect("serialize").into(),
            });

            // Act
            let (_, ok) = on_walk(&router, Walk::Complete, req).await;

            // Assert
            assert_eq!(ok, is_served, "{name}");
            assert_eq!(seat.calls(), 6, "{name}");
            assert_eq!(router.repairs_per_request(), one_request_in(5), "{name}");
        }
    }

    /// The operator's own Chat setting is what goes out, so a refusal of "none"
    /// never arises.
    #[tokio::test]
    async fn a_config_level_wins_over_a_clients_none() {
        let seat = ChainSeat::new(Egress::OpenAiCompat, names_levels);
        let toml =
            format!("{OPENAI_COMPAT_TOML}payload_extras = {{ reasoning_effort = \"high\" }}\n");
        let router = chain_router(&[(&toml, &seat)], ONE_ATTEMPT);
        let [(_, req), ..] = clients();

        let (meta, ok) = on_walk(&router, Walk::Complete, req).await;

        assert!(ok);
        assert_eq!(all_said(&seat), [Some(json!("high"))]);
        assert!(meta.field_repairs.is_empty());
    }
}
