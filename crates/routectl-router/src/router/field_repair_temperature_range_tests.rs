// A temperature outside the range the provider names: the request is sent again
// at the nearest allowed value, on the direct Chat lane alone. Nothing is
// learned from it, so the next request goes out with the client's own value.
// Read off the bodies an upstream would receive.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

mod temperature_range {
    use super::*;

    use crate::wire_check_state::{CheckOutcome, FieldRepairOutcome};
    use routectl_core::wire_check::{IngressDialect, IngressWire};

    const FIELD: &str = "temperature";
    const LANE: &str = "p0#acme-chat-1";
    const REQUEST_ID: &str = "00000000-0000-0000-0000-000000000000";
    const DEEPSEEK: &str = include_str!(
        "../../tests/fixtures/rejections/openai-compat/temperature-out-of-range-deepseek.json"
    );
    const OPENROUTER: &str = include_str!(
        "../../tests/fixtures/rejections/openai-compat/temperature-out-of-range-openrouter.json"
    );
    const CLAMPED: (&str, &str, bool, bool) = (FIELD, "field_rewrite_repair", true, false);
    const WALKS: [bool; 2] = [false, true];

    // -------------------------------------------------------------------
    // Refusals, as captured
    // -------------------------------------------------------------------

    /// The captured refusal exactly as the upstream returned it.
    fn captured(fixture: &str) -> Error {
        let fixture: serde_json::Value = serde_json::from_str(fixture).expect("JSON");
        refusal(fixture["body"].as_str().expect("a body"))
    }

    fn refusal(body: &str) -> Error {
        let parsed: serde_json::Value = serde_json::from_str(body).expect("JSON");
        let kind = parsed.pointer("/error/type").and_then(|v| v.as_str());
        Error::upstream_full(
            "chain-seat",
            400,
            body.to_string(),
            None,
            kind.map(str::to_string),
            None,
        )
    }

    fn openai(message: &str) -> Error {
        refusal(&json!({"error": {"message": message, "param": null}}).to_string())
    }

    /// `message` in an envelope whose `error.param` is `param`.
    fn with_param(message: &str, param: &serde_json::Value) -> Error {
        refusal(&json!({"error": {"message": message, "param": param}}).to_string())
    }

    fn range_message(low: &str, high: &str) -> String {
        format!(
            "Invalid temperature value, the valid range of temperature is [{low}, {high}] \
             (request_id: {REQUEST_ID})"
        )
    }

    fn at_most_message(high: &str, received: &str) -> String {
        format!("Expected temperature to be at most {high}, received {received}")
    }

    fn sent(body: &serde_json::Value) -> Option<f64> {
        body.get(FIELD).and_then(serde_json::Value::as_f64)
    }

    /// Refuse a temperature outside `[low, high]`, naming the range.
    fn outside(body: &serde_json::Value, low: &str, high: &str) -> Option<Error> {
        let bound = |text: &str| text.parse::<f64>().expect("a number");
        sent(body)
            .is_some_and(|sent| sent < bound(low) || sent > bound(high))
            .then(|| openai(&range_message(low, high)))
    }

    /// Refuse a temperature above `high`, naming it and the value sent.
    fn above(body: &serde_json::Value, high: &str) -> Option<Error> {
        let sent = sent(body)?;
        (sent > high.parse::<f64>().expect("a number"))
            .then(|| openai(&at_most_message(high, &sent.to_string())))
    }

    /// Refuse every body carrying a temperature with `message`.
    fn always(body: &serde_json::Value, message: &str) -> Option<Error> {
        sent(body).map(|_| openai(message))
    }

    // -------------------------------------------------------------------
    // Requests and walks
    // -------------------------------------------------------------------

    /// A client's request in `dialect` with `temperature` and whatever `keys`
    /// add, as the ingress parses it.
    fn client_req(dialect: IngressDialect, temperature: f64, keys: &[&str]) -> ChatRequest {
        let mut req = compat_req(keys);
        req.temperature = Some(temperature);
        let wire = req
            .routectl_internal
            .ingress_wire
            .as_ref()
            .expect("a client body");
        let mut client: serde_json::Value = serde_json::from_slice(&wire.bytes).expect("JSON");
        client[FIELD] = json!(temperature);
        req.routectl_internal.ingress_wire = Some(IngressWire {
            dialect,
            client_version: None,
            bytes: serde_json::to_vec(&client).expect("serialize").into(),
        });
        req
    }

    fn chat_req(temperature: f64) -> ChatRequest {
        client_req(IngressDialect::Chat, temperature, &[])
    }

    async fn send(
        router: &Router,
        streamed: bool,
        req: ChatRequest,
    ) -> (bool, crate::router::DispatchMeta) {
        if streamed {
            let opened = router.stream_with_options(req, RouterOptions::new()).await;
            return (opened.result.is_ok(), opened.meta);
        }
        let done = router
            .complete_with_options(req, RouterOptions::new())
            .await;
        (done.result.is_ok(), done.meta)
    }

    fn compat_router(respond: Respond) -> (Arc<ChainSeat>, Router) {
        let seat = ChainSeat::new(Egress::OpenAiCompat, respond);
        let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
        (seat, router)
    }

    fn temperatures(seat: &ChainSeat) -> Vec<Option<f64>> {
        seat.bodies().iter().map(sent).collect()
    }

    fn records(
        meta: &crate::router::DispatchMeta,
    ) -> Vec<(&'static str, &'static str, bool, bool)> {
        meta.field_repairs
            .iter()
            .map(|r| (r.field_path, r.action, r.repair_succeeded, r.learned))
            .collect()
    }

    fn assert_nothing_known(router: &Router, meta: &crate::router::DispatchMeta, name: &str) {
        assert!(meta.learned_capabilities.is_empty(), "{name}: learned");
        assert!(meta.cleared_capabilities.is_empty(), "{name}: cleared");
        assert!(router.learned_capability_snapshot().is_empty(), "{name}");
    }

    // -------------------------------------------------------------------
    // The nearest allowed value
    // -------------------------------------------------------------------

    /// Every request with a value outside the range is answered at the nearest
    /// allowed one, for both forms, both directions, whole and streamed, and
    /// the next one goes out with the client's own value again.
    #[tokio::test]
    async fn a_temperature_out_of_range_is_moved_on_every_request_and_learned_on_none() {
        let rows: [(&str, f64, Respond, f64); 8] = [
            (
                "captured range",
                5.0,
                |body, _| outside(body, "0", "2").map(|_| captured(DEEPSEEK)),
                2.0,
            ),
            (
                "captured upper bound",
                5.0,
                |body, _| above(body, "2").map(|_| captured(OPENROUTER)),
                2.0,
            ),
            (
                "just above",
                2.000_000_1,
                |body, _| outside(body, "0", "2.0"),
                2.0,
            ),
            (
                "a fraction as the upper bound",
                1.9,
                |body, _| outside(body, "0", "1.8"),
                1.8,
            ),
            ("below", 0.25, |body, _| outside(body, "0.5", "1.5"), 0.5),
            ("negative", -1.0, |body, _| outside(body, "0", "2"), 0.0),
            (
                "one allowed value",
                0.5,
                |body, _| outside(body, "1", "1"),
                1.0,
            ),
            (
                "a fraction in the other form",
                1.75,
                |body, _| above(body, "1.5"),
                1.5,
            ),
        ];
        for (name, value, respond, nearest) in rows {
            for dialect in [IngressDialect::Chat, IngressDialect::Anthropic] {
                for streamed in WALKS {
                    let name = format!("{name} {dialect:?} {streamed}");
                    let (seat, router) = compat_router(respond);

                    for request in 1..=2 {
                        let req = client_req(dialect, value, &[]);
                        let (served, meta) = send(&router, streamed, req).await;

                        assert!(served, "{name}");
                        assert_eq!(
                            temperatures(&seat),
                            [Some(value), Some(nearest)].repeat(request),
                            "{name}"
                        );
                        assert_eq!(records(&meta), [CLAMPED], "{name}");
                        assert_nothing_known(&router, &meta, &name);
                    }
                    let counters = router.field_repair_counters();
                    assert_eq!(counters.repair_lossy, 2, "{name}: counted as lossy");
                    assert_eq!(counters.verdicts_learned, 0, "{name}");
                }
            }
        }
    }

    /// The echoed value is compared as a number: `5`, `5.0` and `5.00` are the
    /// value 5 that went out.
    #[tokio::test]
    async fn the_value_received_is_compared_as_a_number() {
        let responds: [Respond; 3] = [
            |body, _| above(body, "2").map(|_| openai(&at_most_message("2", "5"))),
            |body, _| above(body, "2").map(|_| openai(&at_most_message("2", "5.0"))),
            |body, _| above(body, "2.0").map(|_| openai(&at_most_message("2.0", "5.00"))),
        ];
        for respond in responds {
            let (seat, router) = compat_router(respond);

            let (served, _) = send(&router, false, chat_req(5.0)).await;

            assert!(served);
            assert_eq!(temperatures(&seat), [Some(5.0), Some(2.0)]);
        }
    }

    /// The retry is the refused body with another temperature and nothing
    /// else, written as the short decimal the refusal named.
    #[tokio::test]
    async fn the_retry_changes_the_temperature_and_nothing_else() {
        let (seat, router) = compat_router(|body, _| outside(body, "0", "1.7"));

        let (served, _) = send(
            &router,
            false,
            client_req(IngressDialect::Chat, 5.0, &["top_p", "presence_penalty"]),
        )
        .await;

        assert!(served);
        let [refused, retried] = <[_; 2]>::try_from(seat.bodies()).expect("two calls");
        assert_eq!(retried[FIELD].to_string(), "1.7");
        let mut expected = refused;
        expected[FIELD] = json!(1.7);
        assert_eq!(retried, expected);
    }

    /// The WARN names the ordinary rewrite, not learned.
    #[tokio::test]
    async fn the_warning_reports_a_rewrite_that_is_not_learned() {
        let (_seat, router) = compat_router(|body, _| outside(body, "0", "2"));

        let ((served, _), events) =
            routectl_testkit::with_capture(Box::pin(send(&router, false, chat_req(5.0)))).await;

        assert!(served);
        let warned: Vec<_> = events
            .iter()
            .filter(|event| event.message == "envelope_field_repaired")
            .map(|event| {
                (
                    event.level,
                    ["action", "field_path", "repair_succeeded", "learned"]
                        .map(|name| event.field(name).unwrap_or("absent")),
                )
            })
            .collect();
        assert_eq!(
            warned,
            [(
                tracing::Level::WARN,
                ["field_rewrite_repair", FIELD, "true", "false"]
            )]
        );
    }

    // -------------------------------------------------------------------
    // The wire check
    // -------------------------------------------------------------------

    /// The change is declared: the repaired body checks clean, and the
    /// refusal's finding says it was repaired at a loss.
    #[tokio::test]
    async fn a_moved_temperature_checks_clean_and_is_reported_as_a_loss() {
        let (_seat, router) = compat_router(|body, _| outside(body, "0", "2"));

        let (served, _) = send(&router, false, chat_req(5.0)).await;

        assert!(served);
        let snapshot = router.wire_check_snapshot();
        assert_eq!(snapshot.loss, [], "{:?}", snapshot.findings);
        assert!(
            snapshot
                .checks
                .iter()
                .any(|check| check.outcome == CheckOutcome::Clean),
            "premise: the repaired body was compared",
        );
        assert_eq!(
            rejection_outcomes(&router),
            [FieldRepairOutcome::RepairedLossy]
        );
    }

    /// A seat whose served body reaches the wire check without a temperature,
    /// as one an egress lost on the way would.
    struct LosesTheTemperature(Arc<ChainSeat>);

    #[async_trait::async_trait]
    impl Provider for LosesTheTemperature {
        fn id(&self) -> &'static str {
            "chain-seat"
        }
        fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
            Ok(json!({}))
        }
        fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
            Err(Error::normalize_response("chain-seat", "unused"))
        }
        async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
            let tap = req.routectl_internal.wire_tap.clone();
            let served = self.0.complete(req).await?;
            let mut body = self.0.bodies().pop().expect("a body");
            body.as_object_mut().expect("an object").remove(FIELD);
            tap.expect("a tap")
                .deposit(serde_json::to_vec(&body).expect("serialize").into());
            Ok(served)
        }
        async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            Err(Error::normalize_response("chain-seat", "unused"))
        }
    }

    fn router_over(provider: Arc<dyn Provider>, extras: Option<serde_json::Value>) -> Router {
        let placeholder = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
        let mut router = chain_router(&[(OPENAI_COMPAT_TOML, &placeholder)], ONE_ATTEMPT);
        let mut model = ResolvedModel::new("m0", "p0", provider, UNPROFILED_MODEL);
        if let Some(extras) = extras {
            model = model.with_payload_extras(extras);
        }
        router.install_resolved_models(BTreeMap::from([("m0".to_string(), Arc::new(model))]));
        router
    }

    #[tokio::test]
    async fn a_moved_temperature_that_never_arrives_is_reported_as_lost() {
        let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| outside(body, "0", "2"));
        let router = router_over(Arc::new(LosesTheTemperature(Arc::clone(&seat))), None);

        let (served, _) = send(&router, false, chat_req(5.0)).await;

        assert!(served);
        assert_eq!(temperatures(&seat), [Some(5.0), Some(2.0)], "premise");
        let missing: Vec<String> = router
            .wire_check_snapshot()
            .findings
            .iter()
            .filter(|finding| finding.field_repair_outcome.is_none())
            .map(|finding| finding.path.as_str().to_string())
            .collect();
        assert_eq!(missing, ["/temperature"]);
    }

    // -------------------------------------------------------------------
    // Refusals that change nothing
    // -------------------------------------------------------------------

    /// Send one request and assert the refusal reached the client after one
    /// call, with no repair drawn.
    async fn assert_left_alone(name: &str, respond: Respond, value: f64) {
        for streamed in WALKS {
            let name = format!("{name} {streamed}");
            let (seat, router) = compat_router(respond);

            let (served, meta) = send(&router, streamed, chat_req(value)).await;

            assert!(!served, "{name}");
            assert_eq!(temperatures(&seat), [Some(value)], "{name}");
            assert!(meta.field_repairs.is_empty(), "{name}");
            assert_eq!(router.field_repair_counters().repair_attempted, 0, "{name}");
            assert_nothing_known(&router, &meta, &name);
        }
    }

    /// A form that is not whole, or whose numbers are not short plain decimals
    /// within 0 to 2 in order, is not one of the two known forms, and with no
    /// `error.param` it names no setting at all.
    #[tokio::test]
    async fn a_message_that_names_no_usable_range_changes_nothing() {
        let rows: [(&str, Respond); 29] = [
            ("no request id", |b, _| {
                always(
                    b,
                    "Invalid temperature value, the valid range of temperature is [0, 2]",
                )
            }),
            ("an empty request id", |b, _| {
                always(b, &range_message("0", "2").replace(REQUEST_ID, ""))
            }),
            ("prose in the request id", |b, _| {
                always(b, &range_message("0", "2").replace(REQUEST_ID, "a b"))
            }),
            ("a bracket in the request id", |b, _| {
                always(b, &range_message("0", "2").replace(REQUEST_ID, "a)(b"))
            }),
            ("a request id that is too long", |b, _| {
                always(
                    b,
                    &range_message("0", "2").replace(REQUEST_ID, &"a".repeat(65)),
                )
            }),
            ("text before", |b, _| {
                always(b, &format!("Error: {}", range_message("0", "2")))
            }),
            ("text after", |b, _| {
                always(b, &format!("{} (tid: 1)", range_message("0", "2")))
            }),
            ("bounds out of order", |b, _| {
                always(b, &range_message("2", "0"))
            }),
            ("a signed bound", |b, _| {
                always(b, &range_message("-1", "2"))
            }),
            ("a plus sign", |b, _| always(b, &range_message("0", "+2"))),
            ("an exponent", |b, _| always(b, &range_message("0", "2e0"))),
            ("a leading zero", |b, _| {
                always(b, &range_message("0", "02"))
            }),
            ("a bare point", |b, _| always(b, &range_message("0", "2."))),
            ("no whole part", |b, _| always(b, &range_message(".5", "2"))),
            ("two points", |b, _| always(b, &range_message("0", "1.0.0"))),
            ("a long decimal", |b, _| {
                always(b, &range_message("0", "1.70000004"))
            }),
            ("four decimals", |b, _| {
                always(b, &range_message("0", "0.0500"))
            }),
            ("past the highest bound", |b, _| {
                always(b, &range_message("0", "2.1"))
            }),
            ("a wide range", |b, _| always(b, &range_message("0", "4"))),
            ("no number", |b, _| always(b, &range_message("0", ""))),
            ("other digits", |b, _| {
                always(b, &range_message("0", "\u{0662}"))
            }),
            ("not a number", |b, _| always(b, &range_message("0", "NaN"))),
            ("an open range", |b, _| {
                always(b, &range_message("0", "2").replace("2]", "2)"))
            }),
            ("at most, past the highest bound", |b, _| {
                always(b, &at_most_message("3", "5"))
            }),
            ("at most, signed", |b, _| {
                always(b, &at_most_message("-1", "5"))
            }),
            ("at most, no value received", |b, _| {
                always(b, "Expected temperature to be at most 2")
            }),
            ("at most, text after", |b, _| {
                always(b, &format!("{}.", at_most_message("2", "5")))
            }),
            ("at most, an exponent received", |b, _| {
                always(b, &at_most_message("2", "5e0"))
            }),
            ("at least", |b, _| {
                always(b, "Expected temperature to be at least 0, received 5")
            }),
        ];
        for (name, respond) in rows {
            assert_left_alone(name, respond, 5.0).await;
        }
    }

    /// A message close to a known form, whose text or numbers are not the ones
    /// read, goes through the ordinary classifier like any other refusal: with
    /// `error.param` naming the temperature, the refused value is left out for this
    /// request and an earlier repair is proven; with nothing naming a field, it
    /// changes and proves nothing.
    #[tokio::test]
    async fn a_near_miss_of_a_known_form_is_read_like_any_other_refusal() {
        const NEAR_MISSES: [&str; 9] = [
            "Expected temperature to be at most 2, received 5 (tid: 1)",
            "Expected temperature to be at most 2, received -5",
            "Expected temperature to be at most 2, received 5e0",
            "Expected temperature to be at most 3, received 5",
            "Expected temperature to be at most 1.0000, received 5",
            "Invalid temperature value, the valid range of temperature is [0, 2] \
             (request_id: a-1) (tid: 1)",
            "Invalid temperature value, the valid range of temperature is [0, 4] (request_id: a-1)",
            "Invalid temperature value, the valid range of temperature is [2, 0] (request_id: a-1)",
            "Invalid temperature value, the valid range of temperature is [0, 1.0000] \
             (request_id: a-1)",
        ];
        fn refuse<const MISS: usize, const NAMES_IT: bool>(
            body: &serde_json::Value,
            _: usize,
        ) -> Option<Error> {
            let param = if NAMES_IT { json!(FIELD) } else { json!(null) };
            refuse_first_of(&["top_p"], body)
                .or_else(|| sent(body).map(|_| with_param(NEAR_MISSES[MISS], &param)))
        }
        const RESPONDS: [[Respond; 2]; 9] = [
            [refuse::<0, false>, refuse::<0, true>],
            [refuse::<1, false>, refuse::<1, true>],
            [refuse::<2, false>, refuse::<2, true>],
            [refuse::<3, false>, refuse::<3, true>],
            [refuse::<4, false>, refuse::<4, true>],
            [refuse::<5, false>, refuse::<5, true>],
            [refuse::<6, false>, refuse::<6, true>],
            [refuse::<7, false>, refuse::<7, true>],
            [refuse::<8, false>, refuse::<8, true>],
        ];
        const DROPPED: (&str, &str, bool, bool) = (FIELD, "field_lossy_drop_repair", true, false);
        for (message, responds) in NEAR_MISSES.into_iter().zip(RESPONDS) {
            for (names_it, respond) in [false, true].into_iter().zip(responds) {
                for earlier in [&[][..], &["top_p"][..]] {
                    for streamed in WALKS {
                        let name = format!("{message} {names_it} {earlier:?} {streamed}");
                        let (seat, router) = compat_router(respond);

                        let req = client_req(IngressDialect::Chat, 5.0, earlier);
                        let (served, meta) = send(&router, streamed, req).await;

                        assert_eq!(served, names_it, "{name}");
                        let mut values = vec![Some(5.0); 1 + earlier.len()];
                        values.extend(names_it.then_some(None));
                        assert_eq!(temperatures(&seat), values, "{name}");
                        let moved: Vec<_> = records(&meta)
                            .into_iter()
                            .filter(|(field, ..)| *field == FIELD)
                            .collect();
                        let expected: Vec<_> = names_it.then_some(DROPPED).into_iter().collect();
                        assert_eq!(moved, expected, "{name}");
                        let learned: Vec<_> = verdicts(&meta).into_iter().map(|(k, _)| k).collect();
                        let proven: Vec<_> = earlier
                            .iter()
                            .filter(|_| names_it)
                            .map(|field| key(field))
                            .collect();
                        assert_eq!(learned, proven, "{name}");
                    }
                }
            }
        }
    }

    /// A range that allows the value sent, or that repeats another value than
    /// the one sent, contradicts the request it answers.
    #[tokio::test]
    async fn a_refusal_that_contradicts_the_value_sent_changes_nothing() {
        let rows: [(&str, f64, Respond); 8] = [
            ("inside, naming the param", 1.0, |b, _| {
                sent(b).map(|_| with_param(&range_message("0", "2"), &json!(FIELD)))
            }),
            ("another value received, naming the param", 5.0, |b, _| {
                sent(b).map(|_| with_param(&at_most_message("2", "3"), &json!(FIELD)))
            }),
            ("inside", 1.0, |b, _| always(b, &range_message("0", "2"))),
            ("the upper bound", 2.0, |b, _| {
                always(b, &range_message("0", "2"))
            }),
            ("the lower bound", 0.5, |b, _| {
                always(b, &range_message("0.5", "2"))
            }),
            ("another value received", 5.0, |b, _| {
                always(b, &at_most_message("2", "3"))
            }),
            ("at most, the bound itself", 2.0, |b, _| {
                always(b, &at_most_message("2", "2"))
            }),
            ("at most, below it", 1.0, |b, _| {
                always(b, &at_most_message("2", "1"))
            }),
        ];
        for (name, value, respond) in rows {
            assert_left_alone(name, respond, value).await;
        }
    }

    /// `error.param` may be silent or say `temperature`. Naming anything else,
    /// the refusal is read as before: by that name alone.
    #[tokio::test]
    async fn a_refusal_whose_param_is_another_setting_moves_no_temperature() {
        fn naming(body: &serde_json::Value, param: serde_json::Value) -> Option<Error> {
            outside(body, "0", "2").map(|_| with_param(&range_message("0", "2"), &param))
        }
        let rows: [(&str, Respond, bool); 5] = [
            ("temperature", |b, _| naming(b, json!("temperature")), true),
            ("null", |b, _| naming(b, json!(null)), true),
            ("another name", |b, _| naming(b, json!("seed")), false),
            ("a list", |b, _| naming(b, json!(["temperature"])), false),
            ("a number", |b, _| naming(b, json!(1)), false),
        ];
        for (name, respond, moves) in rows {
            let (seat, router) = compat_router(respond);

            let (served, _) = send(&router, false, chat_req(5.0)).await;

            assert_eq!(served, moves, "{name}");
            let expected: &[Option<f64>] = if moves {
                &[Some(5.0), Some(2.0)]
            } else {
                &[Some(5.0)]
            };
            assert_eq!(temperatures(&seat), expected, "{name}");
        }
    }

    /// A temperature is moved only when the body that went out is known to
    /// carry it: not when the body shape leaves it out, and not when no body
    /// was recorded.
    #[tokio::test]
    async fn a_temperature_the_sent_body_is_not_known_to_carry_is_not_moved() {
        let refuse: Respond = |_, _| Some(openai(&range_message("0", "2")));
        let mut without_ingress = chat_req(5.0);
        without_ingress.routectl_internal.ingress_wire = None;
        let rows = [
            (
                "left out",
                Egress::OpenAiCompatModern,
                chat_req(5.0),
                usize::MAX,
            ),
            (
                "no client body",
                Egress::OpenAiCompat,
                without_ingress,
                usize::MAX,
            ),
            ("no recorded body", Egress::OpenAiCompat, chat_req(5.0), 0),
        ];
        for (name, egress, req, deposits) in rows {
            for streamed in WALKS {
                let seat = ChainSeat::depositing(egress, refuse, deposits);
                let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);

                let (served, meta) = send(&router, streamed, req.clone()).await;

                assert!(!served, "{name} {streamed}");
                assert_eq!(seat.calls(), 1, "{name} {streamed}");
                assert!(meta.field_repairs.is_empty(), "{name} {streamed}");
            }
        }
    }

    /// An operator's `payload_extras` cannot set a temperature on this lane, so
    /// the value refused is always the client's: with one it is moved, and
    /// without one no temperature goes out.
    #[tokio::test]
    async fn an_operators_temperature_never_reaches_the_body() {
        let rows = [
            (Some(5.0), vec![Some(5.0), Some(2.0)]),
            (Some(1.0), vec![Some(1.0)]),
            (None, vec![None]),
        ];
        for (client, expected) in rows {
            let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| outside(body, "0", "2"));
            let router = router_over(
                Arc::clone(&seat) as Arc<dyn Provider>,
                Some(json!({"temperature": 7.0, "zz_operator": true})),
            );

            let req = client.map_or_else(|| compat_req(&[]), chat_req);
            let (served, _) = send(&router, false, req).await;

            assert!(served, "{client:?}");
            assert_eq!(temperatures(&seat), expected, "{client:?}");
            assert_eq!(
                seat.bodies()[0]["zz_operator"],
                true,
                "{client:?}: premise: the extras are merged"
            );
        }
    }

    /// No thinking clamp rewrites a temperature on this lane: a Messages
    /// client's value beside active thinking goes out as sent and is the one
    /// that is moved.
    #[tokio::test]
    async fn a_temperature_beside_active_thinking_is_the_clients_own() {
        let (seat, router) = compat_router(|body, _| outside(body, "0", "2"));
        let mut req = client_req(IngressDialect::Anthropic, 5.0, &[]);
        req.reasoning = Some(ReasoningConfig {
            effort: None,
            max_tokens: Some(1024),
            exclude: None,
            enabled: Some(true),
        });
        req.routectl_internal.anthropic_thinking =
            native_thinking(json!({"type": "enabled", "budget_tokens": 1024}));

        let (served, _) = send(&router, false, req).await;

        assert!(served);
        assert_eq!(temperatures(&seat), [Some(5.0), Some(2.0)]);
    }

    /// No capture shows a range named for another setting, so none is moved.
    #[tokio::test]
    async fn no_other_setting_is_moved_into_a_range() {
        let rows: [(&str, Respond); 6] = [
            ("top_p", |_, _| {
                Some(openai(&range_message("0", "2").replace(FIELD, "top_p")))
            }),
            ("presence_penalty", |_, _| {
                Some(openai(
                    &range_message("0", "2").replace(FIELD, "presence_penalty"),
                ))
            }),
            ("frequency_penalty", |_, _| {
                Some(openai(
                    &range_message("0", "2").replace(FIELD, "frequency_penalty"),
                ))
            }),
            ("top_p", |_, _| {
                Some(openai(&at_most_message("0", "0.5").replace(FIELD, "top_p")))
            }),
            ("presence_penalty", |_, _| {
                Some(openai(
                    &at_most_message("0", "0.5").replace(FIELD, "presence_penalty"),
                ))
            }),
            ("frequency_penalty", |_, _| {
                Some(openai(
                    &at_most_message("0", "0.5").replace(FIELD, "frequency_penalty"),
                ))
            }),
        ];
        for (key, respond) in rows {
            let (seat, router) = compat_router(respond);

            let (served, meta) = send(&router, false, compat_req(&[key])).await;

            assert!(!served, "{key}");
            assert_eq!(seat.calls(), 1, "{key}");
            assert!(meta.field_repairs.is_empty(), "{key}");
        }
    }

    /// The forms are read on the direct Chat lane alone, and the refusal
    /// captured on the Mantle Chat lane, which names one value and no range,
    /// moves nothing there.
    #[cfg(all(feature = "bedrock", feature = "openai-responses"))]
    #[tokio::test]
    async fn no_other_lane_moves_a_temperature() {
        const MANTLE_CHAT: &str = "format = \"openai-chat\"\n\
            cloud = { name = \"aws\", region = \"us-west-2\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        const CONVERSE: &str = "format = \"bedrock-converse\"\n\
            cloud = { name = \"aws\", region = \"us-east-1\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        const INVOKE: &str = "format = \"bedrock-invoke\"\n\
            cloud = { name = \"aws\", region = \"us-east-1\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        const RESPONSES: &str = "format = \"openai-responses\"\n\
            base_url = \"https://api.openai.com/v1\"\n\
            credential = \"literal:k\"\nauth = \"bearer\"\n";
        const ONLY_THE_DEFAULT: &str = include_str!(
            "../../tests/fixtures/rejections/openai-compat/unsupported-value-temperature-mantle.json"
        );
        let responses =
            Egress::OpenAiResponses(routectl_providers::openai_responses::AuthKind::ApiKey);
        let range: Respond = |_, _| Some(openai(&range_message("0", "0.25")));
        let at_most: Respond = |_, _| Some(openai(&at_most_message("0.25", "0.5")));
        let bedrock: Respond = |_, _| {
            Some(Error::upstream(
                "chain-seat",
                400,
                json!({ "message": range_message("0", "0.25") }).to_string(),
            ))
        };
        let rows: [(&str, &str, Egress, Respond); 9] = [
            ("mantle chat", MANTLE_CHAT, Egress::OpenAiCompat, range),
            ("mantle chat", MANTLE_CHAT, Egress::OpenAiCompat, at_most),
            (
                "mantle chat, the default alone",
                MANTLE_CHAT,
                Egress::OpenAiCompat,
                |_, _| {
                    let fixture: serde_json::Value =
                        serde_json::from_str(ONLY_THE_DEFAULT).expect("JSON");
                    Some(Error::upstream_full(
                        "chain-seat",
                        400,
                        fixture["body"].as_str().expect("a body").to_string(),
                        None,
                        Some("invalid_request_error".to_string()),
                        Some("unsupported_value".to_string()),
                    ))
                },
            ),
            ("responses", RESPONSES, responses, range),
            ("responses", RESPONSES, responses, at_most),
            ("messages", ANTHROPIC_API_TOML, Egress::Anthropic, |_, _| {
                Some(anthropic_rejection(&range_message("0", "0.25")))
            }),
            ("messages", ANTHROPIC_API_TOML, Egress::Anthropic, |_, _| {
                Some(anthropic_rejection(&at_most_message("0.25", "0.5")))
            }),
            ("invoke", INVOKE, Egress::Anthropic, bedrock),
            ("converse", CONVERSE, Egress::BedrockConverse, bedrock),
        ];
        for (name, toml, egress, respond) in rows {
            for streamed in WALKS {
                let seat = ChainSeat::new(egress, respond);
                let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);

                let (served, meta) = send(&router, streamed, chat_req(0.5)).await;

                assert!(!served, "{name} {streamed}");
                assert_eq!(seat.calls(), 1, "{name} {streamed}");
                assert!(meta.field_repairs.is_empty(), "{name} {streamed}");
            }
        }
    }

    // -------------------------------------------------------------------
    // Refused again
    // -------------------------------------------------------------------

    /// A second range moves the value again; a range the value already meets,
    /// a value this target was sent before, and a sixth repair do not.
    #[tokio::test]
    async fn a_moved_temperature_refused_again_is_moved_only_to_a_value_not_sent() {
        /// Name, answers, served, values sent.
        type Row = (&'static str, Respond, bool, &'static [f64]);
        let rows: [Row; 6] = [
            (
                "a narrower range",
                |body, position| outside(body, "0", if position == 0 { "2" } else { "1" }),
                true,
                &[5.0, 2.0, 1.0],
            ),
            (
                "the other form",
                |body, position| {
                    if position == 0 {
                        outside(body, "0", "2")
                    } else {
                        above(body, "1")
                    }
                },
                true,
                &[5.0, 2.0, 1.0],
            ),
            (
                "the same range",
                |body, _| always(body, &range_message("0", "2")),
                false,
                &[5.0, 2.0],
            ),
            (
                "the same refusal of the value replaced",
                |body, _| always(body, &at_most_message("2", "5")),
                false,
                &[5.0, 2.0],
            ),
            (
                "a value sent before",
                |body, position| match position {
                    0 | 2 => always(body, &range_message("2", "2")),
                    _ => always(body, &range_message("0", "1")),
                },
                false,
                &[5.0, 2.0, 1.0],
            ),
            (
                "one repair too many",
                |body, position| {
                    let high = ["2", "1.8", "1.6", "1.4", "1.2", "1"][position];
                    always(body, &range_message("0", high))
                },
                false,
                &[5.0, 2.0, 1.8, 1.6, 1.4, 1.2],
            ),
        ];
        for (name, respond, serves, expected) in rows {
            for streamed in WALKS {
                let name = format!("{name} {streamed}");
                let (seat, router) = compat_router(respond);

                let (served, meta) = send(&router, streamed, chat_req(5.0)).await;

                assert_eq!(served, serves, "{name}");
                let expected: Vec<_> = expected.iter().copied().map(Some).collect();
                assert_eq!(temperatures(&seat), expected, "{name}");
                assert_nothing_known(&router, &meta, &name);
            }
        }
    }

    /// A stream is repaired only while the client has seen nothing of it.
    #[tokio::test]
    async fn a_stream_refused_after_its_first_content_is_not_sent_again() {
        struct FailsLate(std::sync::atomic::AtomicUsize);

        #[async_trait::async_trait]
        impl Provider for FailsLate {
            fn id(&self) -> &'static str {
                "chain-seat"
            }
            fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
                Ok(json!({}))
            }
            fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
                Err(Error::normalize_response("chain-seat", "unused"))
            }
            async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
                Err(Error::normalize_response("chain-seat", "unused"))
            }
            async fn stream(
                &self,
                req: ChatRequest,
            ) -> Result<BoxStream<'static, Result<ChatChunk>>> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some(tap) = req.routectl_internal.wire_tap.as_ref() {
                    let body = json!({"temperature": req.temperature});
                    tap.deposit(serde_json::to_vec(&body).expect("serialize").into());
                }
                let refused = Err(openai(&range_message("0", "2")));
                Ok(stream::iter(vec![Ok(content_chunk()), refused]).boxed())
            }
        }
        let provider = Arc::new(FailsLate(std::sync::atomic::AtomicUsize::new(0)));
        let router = router_over(Arc::clone(&provider) as Arc<dyn Provider>, None);

        let opened = router
            .stream_with_options(chat_req(5.0), RouterOptions::new())
            .await;

        let items: Vec<_> = opened.result.expect("opens").collect().await;
        assert!(items.first().is_some_and(Result::is_ok), "the content");
        assert!(items.iter().any(Result::is_err), "then the refusal");
        assert_eq!(provider.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    // -------------------------------------------------------------------
    // Beside the drop of an unsupported temperature
    // -------------------------------------------------------------------

    /// A temperature refused outright after it was moved is removed and that
    /// is learned; one already removed is not brought back by a range.
    #[tokio::test]
    async fn a_temperature_refused_outright_is_removed_after_a_move_and_stays_removed() {
        for streamed in WALKS {
            let (seat, router) = compat_router(|body, _| {
                outside(body, "0", "2").or_else(|| refuse_first_of(&[FIELD], body))
            });

            let (served, meta) = send(&router, streamed, chat_req(5.0)).await;

            assert!(served, "{streamed}");
            assert_eq!(
                temperatures(&seat),
                [Some(5.0), Some(2.0), None],
                "{streamed}"
            );
            assert_eq!(
                succeeded(&meta),
                [(FIELD, true, false), (FIELD, true, true)],
                "{streamed}"
            );
            assert_eq!(verdicts(&meta), [(key(FIELD), None)], "{streamed}");
            assert_eq!(router.wire_check_snapshot().loss, [], "{streamed}");

            let (seat, router) = compat_router(|body, _| {
                refuse_first_of(&[FIELD], body).or_else(|| Some(openai(&range_message("0", "2"))))
            });

            let (served, meta) = send(&router, streamed, chat_req(5.0)).await;

            assert!(!served, "{streamed}");
            assert_eq!(temperatures(&seat), [Some(5.0), None], "{streamed}");
            assert_nothing_known(&router, &meta, "a removed temperature");
        }
    }

    /// A range refusal proves the repair made before it only when it answers
    /// the body that was sent.
    #[tokio::test]
    async fn only_a_refusal_of_the_value_sent_proves_the_field_repaired_before_it() {
        let rows: [(&str, Respond, bool); 4] = [
            (
                "another value, naming the param",
                |body, _| {
                    refuse_first_of(&["top_p"], body).or_else(|| {
                        sent(body).map(|_| with_param(&at_most_message("2", "3"), &json!(FIELD)))
                    })
                },
                false,
            ),
            (
                "the value sent",
                |body, _| {
                    refuse_first_of(&["top_p"], body)
                        .or_else(|| always(body, &at_most_message("2", "5")))
                },
                true,
            ),
            (
                "another value",
                |body, _| {
                    refuse_first_of(&["top_p"], body)
                        .or_else(|| always(body, &at_most_message("2", "3")))
                },
                false,
            ),
            (
                "an unusable range",
                |body, _| {
                    refuse_first_of(&["top_p"], body)
                        .or_else(|| always(body, &range_message("0", "3")))
                },
                false,
            ),
        ];
        for (name, respond, proves) in rows {
            let (_seat, router) = compat_router(respond);

            let req = client_req(IngressDialect::Chat, 5.0, &["top_p"]);
            let (served, meta) = send(&router, false, req).await;

            assert!(!served, "{name}");
            let learned: Vec<_> = verdicts(&meta).into_iter().map(|(key, _)| key).collect();
            let expected: Vec<_> = proves.then(|| key("top_p")).into_iter().collect();
            assert_eq!(learned, expected, "{name}");
        }
    }

    /// A lapsed drop of the temperature stays as it was when a request is
    /// served at a moved value. Served as sent, the same request clears it.
    #[tokio::test]
    async fn a_move_neither_clears_nor_renews_a_lapsed_drop() {
        for (value, is_moved) in [(5.0, true), (1.0, false)] {
            for streamed in WALKS {
                let name = format!("{value} {streamed}");
                let (seat, router) = compat_router(|body, _| outside(body, "0", "2"));
                crate::plant_acting_field_verdict_for_tests(&router, LANE, FIELD, 1);
                assert!(
                    router.learned_registry().expire_keyed(
                        LANE,
                        &key(FIELD),
                        "openai-compat",
                        std::time::Instant::now(),
                    ),
                    "{name}: premise: lapsed"
                );

                let (served, meta) = send(&router, streamed, chat_req(value)).await;

                assert!(served, "{name}");
                assert_eq!(seat.calls(), 1 + usize::from(is_moved), "{name}");
                assert!(meta.learned_capabilities.is_empty(), "{name}");
                assert_eq!(meta.cleared_capabilities.is_empty(), is_moved, "{name}");
                assert_eq!(
                    router.field_verdicts().snapshot_len(),
                    usize::from(is_moved),
                    "{name}: remembered"
                );
            }
        }
    }

    /// A lapsed drop refused outright again after the move is learned again.
    #[tokio::test]
    async fn a_lapsed_drop_is_learned_again_when_the_moved_value_is_refused_outright() {
        let (seat, router) = compat_router(|body, _| {
            outside(body, "0", "2").or_else(|| refuse_first_of(&[FIELD], body))
        });
        crate::plant_acting_field_verdict_for_tests(&router, LANE, FIELD, 1);
        assert!(router.learned_registry().expire_keyed(
            LANE,
            &key(FIELD),
            "openai-compat",
            std::time::Instant::now(),
        ));

        let (served, meta) = send(&router, false, chat_req(5.0)).await;

        assert!(served);
        assert_eq!(temperatures(&seat), [Some(5.0), Some(2.0), None]);
        assert_eq!(verdicts(&meta), [(key(FIELD), None)]);
        assert!(meta.cleared_capabilities.is_empty());
        let event = &meta.learned_capabilities[0];
        assert!(
            router.acknowledge_durable_field_confirmation(
                &event.state_key,
                &event.capability_key,
                &event.provider_kind,
                event.persistence_generation,
                event.incarnation,
                event.observations,
            ),
            "premise: the durable write acknowledges the confirmation",
        );
        let (_, next) = send(&router, false, chat_req(5.0)).await;
        assert!(next.field_repairs.is_empty(), "the drop acts again");
        assert_eq!(seat.calls(), 4);
        assert_eq!(temperatures(&seat).last(), Some(&None));
    }

    /// While a learned drop is tested again, a range refusal of the restored
    /// temperature says nothing about the drop: the request is served without
    /// the field, and the drop stays as it was. A refusal that contradicts the
    /// value sent changes nothing there either.
    #[tokio::test]
    async fn a_range_refusal_of_a_retested_temperature_leaves_the_learned_drop() {
        let rows: [(&str, Respond, &[Option<f64>], bool); 2] = [
            (
                "a usable range",
                |body, _| outside(body, "0", "2"),
                &[Some(5.0), None],
                true,
            ),
            (
                "a contradiction",
                |body, _| always(body, &at_most_message("2", "3")),
                &[Some(5.0)],
                false,
            ),
        ];
        for (name, respond, expected, serves) in rows {
            let (seat, router) = compat_router(respond);
            crate::plant_acting_field_verdict_for_tests(&router, LANE, FIELD, 1);
            crate::make_field_canary_due_for_tests(&router, LANE, FIELD);

            let (served, meta) = send(&router, false, chat_req(5.0)).await;

            assert_eq!(served, serves, "{name}");
            assert_eq!(temperatures(&seat), expected, "{name}");
            assert!(meta.learned_capabilities.is_empty(), "{name}");
            assert!(meta.cleared_capabilities.is_empty(), "{name}");
            assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}");

            let (_, next) = send(&router, false, chat_req(5.0)).await;
            assert!(
                next.field_preflight
                    .iter()
                    .any(|record| record.acted && record.field_path == Some(FIELD)),
                "{name}: the drop still acts"
            );
        }
    }

    #[tokio::test]
    async fn the_fallback_gets_the_clients_own_temperature_after_a_move() {
        for streamed in WALKS {
            let first = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
                outside(body, "0", "2").or_else(|| Some(unavailable()))
            });
            let second = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
            let router = chain_router(
                &[(OPENAI_COMPAT_TOML, &first), (OPENAI_COMPAT_TOML, &second)],
                ONE_ATTEMPT,
            );

            let (served, meta) = send(&router, streamed, chat_req(5.0)).await;

            assert!(served, "{streamed}");
            assert_eq!(temperatures(&first), [Some(5.0), Some(2.0)], "{streamed}");
            assert_eq!(temperatures(&second), [Some(5.0)], "{streamed}");
            assert_eq!(succeeded(&meta), [(FIELD, false, false)], "{streamed}");
        }
    }
}
