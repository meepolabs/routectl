// An output limit below the provider's minimum: the refusal names the minimum
// and the request is sent again at it, on the direct Chat and Responses lanes
// and on Bedrock Converse. Nothing is learned from it, so the next request goes
// out at the client's own value again. Read off the bodies an upstream would
// receive.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

mod low_limit {
    use super::*;

    use crate::wire_check_state::{CheckOutcome, FieldRepairOutcome};
    use routectl_core::wire_check::{
        DeclaredEdit, EditKind, EditSite, IngressDialect, IngressWire,
    };
    #[cfg(feature = "openai-responses")]
    use routectl_providers::openai_responses::AuthKind;

    const MINIMUM: u32 = 16;
    const MAX_COMPLETION_TOKENS: &str = "max_completion_tokens";
    const MAX_OUTPUT_TOKENS: &str = "max_output_tokens";
    #[cfg(feature = "bedrock")]
    const CONVERSE_TOML: &str = "format = \"bedrock-converse\"\n\
        cloud = { name = \"aws\", region = \"us-east-1\" }\n\
        credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
    #[cfg(feature = "openai-responses")]
    const RESPONSES_TOML: &str = "format = \"openai-responses\"\n\
        base_url = \"https://api.openai.com/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n";

    // -------------------------------------------------------------------
    // Refusals, as the public reports quote them
    // -------------------------------------------------------------------

    fn message(field: &str, minimum: &str, sent: &str) -> String {
        format!(
            "Invalid '{field}': integer below minimum value. Expected a value >= {minimum}, \
             but got {sent} instead."
        )
    }

    /// The OpenAI envelope carrying `message`, as the egress surfaces it.
    fn openai_refusal(message: &str, param: Option<&str>) -> Error {
        const TYPE: &str = "invalid_request_error";
        const CODE: &str = "integer_below_min_value";
        let body = json!({"error": {
            "message": message, "type": TYPE, "param": param, "code": CODE,
        }});
        Error::upstream_full(
            "chain-seat",
            400,
            body.to_string(),
            None,
            Some(TYPE.to_string()),
            Some(CODE.to_string()),
        )
    }

    fn bedrock_refusal(message: &str) -> Error {
        Error::upstream_full(
            "chain-seat",
            400,
            json!({ "message": message }).to_string(),
            None,
            Some("ValidationException".to_string()),
            None,
        )
    }

    /// The name `body` spells its output limit by, and the limit.
    fn limit_in(body: &serde_json::Value) -> Option<(&'static str, u32)> {
        let value = |limit: &serde_json::Value| {
            u32::try_from(limit.as_u64().expect("a limit")).expect("u32")
        };
        [MAX_TOKENS_PATH, MAX_COMPLETION_TOKENS, MAX_OUTPUT_TOKENS]
            .into_iter()
            .find_map(|name| body.get(name).map(|limit| (name, value(limit))))
            .or_else(|| {
                let limit = body.get("inferenceConfig")?.get("maxTokens")?;
                Some(("inferenceConfig.maxTokens", value(limit)))
            })
    }

    fn limits(seat: &ChainSeat) -> Vec<u32> {
        seat.bodies()
            .iter()
            .map(|body| limit_in(body).expect("a limit").1)
            .collect()
    }

    /// The refusal of `body`'s limit by a lane whose minimum is `minimum`:
    /// Converse and Responses name `max_output_tokens`, Chat the field sent.
    fn refusal_naming(body: &serde_json::Value, minimum: u32, sent: &str) -> Error {
        let (name, _) = limit_in(body).expect("a limit");
        let minimum = minimum.to_string();
        if name == "inferenceConfig.maxTokens" {
            return bedrock_refusal(&format!(
                "The model returned the following errors: {}",
                message(MAX_OUTPUT_TOKENS, &minimum, sent),
            ));
        }
        openai_refusal(&message(name, &minimum, sent), Some(name))
    }

    /// Refuse a limit below `minimum`, naming it.
    fn below(body: &serde_json::Value, minimum: u32) -> Option<Error> {
        let (_, sent) = limit_in(body)?;
        (sent < minimum).then(|| refusal_naming(body, minimum, &sent.to_string()))
    }

    fn below_minimum(body: &serde_json::Value, _: usize) -> Option<Error> {
        below(body, MINIMUM)
    }

    // -------------------------------------------------------------------
    // Requests and lanes
    // -------------------------------------------------------------------

    /// A client's request in `dialect` naming its limit `name`, parsed as the
    /// ingress parses it.
    fn client_req(dialect: IngressDialect, name: &str, limit: u32) -> ChatRequest {
        let mut req = compat_req(&[]);
        req.max_tokens = Some(limit);
        let mut client = json!({"model": ALIAS});
        client[name] = json!(limit);
        if dialect == IngressDialect::Responses {
            client["input"] = json!([{"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": "hello"}]}]);
            client["stream"] = json!(false);
        } else {
            client["messages"] = json!([{"role": "user", "content": "hello"}]);
        }
        req.routectl_internal.ingress_wire = Some(IngressWire {
            dialect,
            client_version: None,
            bytes: serde_json::to_vec(&client).expect("serialize").into(),
        });
        if name == MAX_COMPLETION_TOKENS {
            for path in ["/max_completion_tokens", "/max_tokens"] {
                req.routectl_internal.declared_edits.push(
                    DeclaredEdit::new(EditSite::LegacyFieldFold, path, EditKind::Relocate)
                        .expect("a matchable pattern"),
                );
            }
        }
        req
    }

    fn chat_req(limit: u32) -> ChatRequest {
        client_req(IngressDialect::Chat, MAX_TOKENS_PATH, limit)
    }

    #[derive(Clone, Copy)]
    struct Lane {
        name: &'static str,
        toml: &'static str,
        egress: Egress,
        /// The client dialect the lane forwards unchanged, and that dialect's
        /// own name for the limit; Converse has none.
        native: Option<(IngressDialect, &'static str)>,
    }

    fn lanes() -> Vec<Lane> {
        vec![
            Lane {
                name: "chat",
                toml: OPENAI_COMPAT_TOML,
                egress: Egress::OpenAiCompat,
                native: Some((IngressDialect::Chat, MAX_TOKENS_PATH)),
            },
            Lane {
                name: "chat, modern shape",
                toml: OPENAI_COMPAT_TOML,
                egress: Egress::OpenAiCompatModern,
                native: Some((IngressDialect::Chat, MAX_COMPLETION_TOKENS)),
            },
            #[cfg(feature = "openai-responses")]
            Lane {
                name: "responses",
                toml: RESPONSES_TOML,
                egress: Egress::OpenAiResponses(AuthKind::ApiKey),
                native: Some((IngressDialect::Responses, MAX_OUTPUT_TOKENS)),
            },
            #[cfg(feature = "bedrock")]
            Lane {
                name: "converse",
                toml: CONVERSE_TOML,
                egress: Egress::BedrockConverse,
                native: None,
            },
        ]
    }

    const WALKS: [bool; 2] = [false, true];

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

    fn assert_nothing_known(router: &Router, meta: &crate::router::DispatchMeta, name: &str) {
        assert!(meta.learned_capabilities.is_empty(), "{name}: learned");
        assert!(meta.cleared_capabilities.is_empty(), "{name}: cleared");
        assert!(router.learned_capability_snapshot().is_empty(), "{name}");
    }

    fn actions(meta: &crate::router::DispatchMeta) -> Vec<(&'static str, bool, bool)> {
        meta.field_repairs
            .iter()
            .map(|record| {
                assert_eq!(record.field_path, MAX_TOKENS_PATH);
                (record.action, record.repair_succeeded, record.learned)
            })
            .collect()
    }

    const RAISED: (&str, bool, bool) = ("field_rewrite_higher_repair", true, false);

    // -------------------------------------------------------------------
    // The raise
    // -------------------------------------------------------------------

    /// Every request with a limit below the minimum is answered at the
    /// minimum, and the next one goes out at the client's own value again:
    /// for the lane's own client and for a Messages client, a limit of zero
    /// included.
    #[tokio::test]
    async fn a_limit_below_the_minimum_is_raised_on_every_request_and_learned_on_none() {
        for lane in lanes() {
            let messages = (IngressDialect::Anthropic, MAX_TOKENS_PATH);
            for (dialect, field) in lane.native.into_iter().chain([messages]) {
                for limit in [0, 1, MINIMUM - 1] {
                    for streamed in WALKS {
                        let name = format!("{} {dialect:?} {limit} {streamed}", lane.name);
                        let seat = ChainSeat::new(lane.egress, below_minimum);
                        let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);

                        for request in 1..=2 {
                            let req = client_req(dialect, field, limit);
                            let (served, meta) = send(&router, streamed, req).await;

                            assert!(served, "{name}");
                            assert_eq!(limits(&seat), [limit, MINIMUM].repeat(request), "{name}");
                            assert_eq!(actions(&meta), [RAISED], "{name}");
                            assert_nothing_known(&router, &meta, &name);
                        }
                        let counters = router.field_repair_counters();
                        assert_eq!(counters.repair_lossy, 2, "{name}: counted as lossy");
                    }
                }
            }
        }
    }

    /// The raise is a declared edit wherever the client's and the sent name
    /// meet: the repaired body checks clean, and the refusal's finding says it
    /// was repaired at a loss.
    ///
    /// Mutation check: declare the Chat edit at `/max_tokens` alone -> red on
    /// the rows whose client named `max_completion_tokens`.
    #[tokio::test]
    async fn a_raised_limit_checks_clean_under_every_pair_of_names() {
        let rows = lanes().into_iter().flat_map(|lane| match lane.native {
            Some((IngressDialect::Chat, _)) => [MAX_TOKENS_PATH, MAX_COMPLETION_TOKENS]
                .map(|field| (lane, IngressDialect::Chat, field))
                .to_vec(),
            Some((dialect, field)) => vec![(lane, dialect, field)],
            None => Vec::new(),
        });
        for (lane, dialect, field) in rows {
            let name = format!("{} from {field}", lane.name);
            let seat = ChainSeat::new(lane.egress, below_minimum);
            let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);

            let (served, _) = send(&router, false, client_req(dialect, field, 1)).await;

            assert!(served, "{name}");
            let snapshot = router.wire_check_snapshot();
            assert_eq!(
                snapshot.loss,
                [],
                "{name}: no undeclared difference: {:?}",
                snapshot.findings
            );
            assert!(
                snapshot
                    .checks
                    .iter()
                    .any(|check| check.outcome == CheckOutcome::Clean),
                "{name}: premise: the repaired body was compared",
            );
            let outcomes: Vec<_> = snapshot
                .findings
                .iter()
                .filter_map(|finding| finding.field_repair_outcome)
                .collect();
            assert_eq!(outcomes, [FieldRepairOutcome::RepairedLossy], "{name}");
        }
    }

    /// A seat whose served body reaches the wire check without any output limit,
    /// as one an egress lost on the way would.
    struct LosesTheLimit(Arc<ChainSeat>);

    #[async_trait::async_trait]
    impl Provider for LosesTheLimit {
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
            let members = body.as_object_mut().expect("an object");
            for name in [MAX_TOKENS_PATH, MAX_COMPLETION_TOKENS] {
                members.remove(name);
            }
            tap.expect("a tap")
                .deposit(serde_json::to_vec(&body).expect("serialize").into());
            Ok(served)
        }
        async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            Err(Error::normalize_response("chain-seat", "unused"))
        }
    }

    /// A Chat limit that arrives under neither name is reported as lost,
    /// whichever name the client used, whichever the body shape writes, and
    /// whether the limit was raised after a refusal or lowered before sending.
    /// The same request with its limit in place is the control.
    #[tokio::test]
    async fn a_changed_chat_limit_that_never_arrives_is_reported_as_lost() {
        for egress in [Egress::OpenAiCompat, Egress::OpenAiCompatModern] {
            for field in [MAX_TOKENS_PATH, MAX_COMPLETION_TOKENS] {
                for (limit, is_lowered) in [(1, false), (100_000, true)] {
                    for is_lost in [true, false] {
                        let upstream = upstream_of(egress);
                        let name = format!("{upstream} from {field} at {limit}, lost {is_lost}");
                        let seat = ChainSeat::new(egress, below_minimum);
                        let provider: Arc<dyn Provider> = if is_lost {
                            Arc::new(LosesTheLimit(Arc::clone(&seat)))
                        } else {
                            Arc::clone(&seat) as Arc<dyn Provider>
                        };
                        let router = router_over(OPENAI_COMPAT_TOML, provider, upstream);
                        if is_lowered {
                            plant_ceiling(&router, &format!("p0#{upstream}"), 8_000);
                        }

                        let req = client_req(IngressDialect::Chat, field, limit);
                        let (served, _) = send(&router, false, req).await;

                        assert!(served, "{name}");
                        let sent = limits(&seat);
                        let changed = if is_lowered { 8_000 } else { MINIMUM };
                        assert_eq!(sent.last(), Some(&changed), "{name}: premise");
                        let missing: Vec<String> = router
                            .wire_check_snapshot()
                            .findings
                            .iter()
                            .filter(|finding| finding.field_repair_outcome.is_none())
                            .map(|finding| finding.path.as_str().to_string())
                            .collect();
                        let expected: Vec<String> =
                            is_lost.then(|| format!("/{field}")).into_iter().collect();
                        assert_eq!(missing, expected, "{name}");
                    }
                }
            }
        }
    }

    /// Hold a confirmed upper limit for `lane`, as a learned one would be.
    fn plant_ceiling(router: &Router, lane: &str, ceiling: u32) {
        crate::plant_acting_field_verdict_for_tests(router, lane, MAX_TOKENS_PATH, 1);
        let field = crate::field_verdict::FieldVerdictKey::new(
            &crate::StateKey::parse(lane).expect("a lane"),
            MAX_TOKENS_PATH,
            "openai-compat",
        )
        .expect("a key");
        let incarnation = router.learned_registry().resident_incarnation_for_tests(
            lane,
            field.capability_key(),
            field.provider_kind(),
        );
        router.field_verdicts().seed_value_from_rebuild(
            &field,
            incarnation,
            Some(VerdictValue::Ceiling(ceiling)),
        );
    }

    /// A second refusal naming a higher minimum raises again.
    #[tokio::test]
    async fn a_raised_limit_refused_again_is_raised_again() {
        for lane in lanes() {
            let seat = ChainSeat::new(lane.egress, |body, position| {
                below(body, if position == 0 { MINIMUM } else { 32 })
            });
            let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);
            let (dialect, field) = lane
                .native
                .unwrap_or((IngressDialect::Anthropic, MAX_TOKENS_PATH));

            let (served, meta) = send(&router, false, client_req(dialect, field, 1)).await;

            assert!(served, "{}", lane.name);
            assert_eq!(limits(&seat), [1, MINIMUM, 32], "{}", lane.name);
            assert_eq!(actions(&meta), [RAISED, RAISED], "{}", lane.name);
        }
    }

    /// The refusal may name the limit by any of its three names, with or
    /// without `error.param`, whatever the body calls it.
    #[tokio::test]
    async fn the_minimum_is_read_under_any_name_of_the_limit() {
        let responds: [(&str, Respond); 4] = [
            ("another name", |body, _| {
                (limit_in(body)?.1 < MINIMUM)
                    .then(|| openai_refusal(&message(MAX_OUTPUT_TOKENS, "16", "1"), None))
            }),
            ("another name and param", |body, _| {
                (limit_in(body)?.1 < MINIMUM).then(|| {
                    openai_refusal(
                        &message(MAX_OUTPUT_TOKENS, "16", "1"),
                        Some(MAX_OUTPUT_TOKENS),
                    )
                })
            }),
            ("two names", |body, _| {
                (limit_in(body)?.1 < MINIMUM).then(|| {
                    openai_refusal(
                        &message(MAX_COMPLETION_TOKENS, "16", "1"),
                        Some(MAX_TOKENS_PATH),
                    )
                })
            }),
            ("the plain name", |body, _| {
                (limit_in(body)?.1 < MINIMUM)
                    .then(|| openai_refusal(&message(MAX_TOKENS_PATH, "16", "1"), None))
            }),
        ];
        for lane in lanes().into_iter().filter(|lane| lane.native.is_some()) {
            for (answer, respond) in responds {
                let name = format!("{} {answer}", lane.name);
                let seat = ChainSeat::new(lane.egress, respond);
                let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);

                let (served, _) = send(&router, false, chat_req(1)).await;

                assert!(served, "{name}");
                assert_eq!(limits(&seat), [1, MINIMUM], "{name}");
            }
        }
    }

    // -------------------------------------------------------------------
    // Refusals that raise nothing
    // -------------------------------------------------------------------

    /// A refusal that names no usable minimum for the limit sent reaches the
    /// client after one call.
    ///
    /// Mutation checks: drop the `answers_another_body` check in `next_edit` ->
    /// red on "another number sent"; skip the `error.param` check in
    /// `output_minimum` -> red on "another param".
    #[tokio::test]
    async fn a_refusal_with_no_usable_minimum_raises_nothing() {
        let rows: [(&str, u32, Respond); 10] = [
            ("another number sent", 1, |body, _| {
                Some(refusal_naming(body, MINIMUM, "5"))
            }),
            ("a negative number sent", 1, |body, _| {
                Some(refusal_naming(body, MINIMUM, "-1"))
            }),
            ("an unreadable number sent", 1, |body, _| {
                Some(refusal_naming(body, MINIMUM, "one"))
            }),
            ("zero for a one", 1, |body, _| {
                Some(refusal_naming(body, MINIMUM, "0"))
            }),
            ("one for a zero", 0, |body, _| {
                Some(refusal_naming(body, MINIMUM, "1"))
            }),
            ("a minimum equal to the limit", 16, |body, _| {
                Some(refusal_naming(body, 16, "16"))
            }),
            ("a minimum below the limit", 32, |body, _| {
                Some(refusal_naming(body, 16, "32"))
            }),
            ("a minimum above the default maximum", 1, |body, _| {
                Some(refusal_naming(body, 64_001, "1"))
            }),
            ("another param", 1, |_, _| {
                Some(openai_refusal(
                    &message(MAX_TOKENS_PATH, "16", "1"),
                    Some("temperature"),
                ))
            }),
            ("text after the form", 1, |_, _| {
                Some(openai_refusal(
                    &format!("{} (tid: 1)", message(MAX_TOKENS_PATH, "16", "1")),
                    Some(MAX_TOKENS_PATH),
                ))
            }),
        ];
        for lane in lanes() {
            for (answer, limit, respond) in rows {
                for streamed in WALKS {
                    let name = format!("{} {answer} {streamed}", lane.name);
                    let seat = ChainSeat::new(lane.egress, respond);
                    let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);

                    let (served, meta) = send(&router, streamed, chat_req(limit)).await;

                    assert!(!served, "{name}");
                    assert_eq!(limits(&seat), [limit], "{name}: one call");
                    assert!(meta.field_repairs.is_empty(), "{name}");
                    assert_nothing_known(&router, &meta, &name);
                }
            }
        }
    }

    /// A `param` that is there but is no name says the refusal is about
    /// something this form does not cover. A null or missing one says nothing.
    #[tokio::test]
    async fn a_param_that_is_no_string_makes_the_form_unusable() {
        fn with_param(body: &serde_json::Value, param: Option<serde_json::Value>) -> Option<Error> {
            let (name, sent) = limit_in(body)?;
            let mut error = json!({
                "message": message(name, "16", &sent.to_string()),
                "type": "invalid_request_error",
            });
            if let Some(param) = param {
                error["param"] = param;
            }
            let body = json!({ "error": error });
            (sent < MINIMUM).then(|| Error::upstream("chain-seat", 400, body.to_string()))
        }
        let rows: [(&str, Respond, bool); 6] = [
            ("missing", |b, _| with_param(b, None), true),
            ("null", |b, _| with_param(b, Some(json!(null))), true),
            (
                "a list",
                |b, _| with_param(b, Some(json!(["max_tokens"]))),
                false,
            ),
            (
                "an object",
                |b, _| with_param(b, Some(json!({"name": "max_tokens"}))),
                false,
            ),
            ("a number", |b, _| with_param(b, Some(json!(5))), false),
            (
                "an empty name",
                |b, _| with_param(b, Some(json!(""))),
                false,
            ),
        ];
        for lane in lanes().into_iter().filter(|lane| lane.native.is_some()) {
            for (param, respond, is_raised) in rows {
                let name = format!("{} {param}", lane.name);
                let seat = ChainSeat::new(lane.egress, respond);
                let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);

                let (served, _) = send(&router, false, chat_req(1)).await;

                assert_eq!(served, is_raised, "{name}");
                assert_eq!(seat.calls(), 1 + usize::from(is_raised), "{name}");
            }
        }
    }

    /// A limit is raised only where the body that went out is known to carry
    /// it: with no client body or no recorded one, nothing is known.
    #[tokio::test]
    async fn a_limit_no_record_shows_is_not_raised() {
        for lane in lanes() {
            for (row, has_ingress, deposits) in [
                ("no client body", false, usize::MAX),
                ("no recorded body", true, 0),
            ] {
                for streamed in WALKS {
                    let name = format!("{} {row} {streamed}", lane.name);
                    let seat = ChainSeat::depositing(lane.egress, below_minimum, deposits);
                    let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);
                    let mut req = chat_req(1);
                    if !has_ingress {
                        req.routectl_internal.ingress_wire = None;
                    }

                    let (served, meta) = send(&router, streamed, req).await;

                    assert!(!served, "{name}");
                    assert_eq!(limits(&seat), [1], "{name}");
                    assert!(meta.field_repairs.is_empty(), "{name}");
                }
            }
        }
    }

    /// A router over `seat`, and a Chat request for it, whose body carries
    /// `other` as `max_output_tokens` beside `limit`: the operator's extra or the
    /// client's own member.
    fn with_second_limit(
        seat: &Arc<ChainSeat>,
        limit: u32,
        other: &serde_json::Value,
        is_operators: bool,
    ) -> (Router, ChatRequest) {
        let extra = if is_operators {
            format!("payload_extras = {{ max_output_tokens = {other} }}\n")
        } else {
            String::new()
        };
        let toml = format!("{OPENAI_COMPAT_TOML}{extra}");
        let router = chain_router(&[(&toml, seat)], ONE_ATTEMPT);
        let mut req = chat_req(limit);
        if !is_operators {
            req.provider_extras = Some(json!({"max_output_tokens": other}));
            let client = json!({
                "model": ALIAS,
                "max_tokens": limit,
                "max_output_tokens": other,
                "messages": [{"role": "user", "content": "hello"}],
            });
            if let Some(wire) = req.routectl_internal.ingress_wire.as_mut() {
                wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
            }
        }
        (router, req)
    }

    /// A Chat body can carry a second limit under a name routectl does not
    /// write there. A refusal using that name and repeating that member's number
    /// is about that setting: the operator's is undone, a client's stays, and the
    /// real limit is raised only once it is refused itself.
    #[tokio::test]
    async fn a_refusal_of_a_second_limit_name_is_laid_to_that_name() {
        fn reads(body: &serde_json::Value, names: &[&str]) -> Option<Error> {
            names.iter().find_map(|name| {
                let sent = body.get(*name)?.as_i64()?;
                (sent < i64::from(MINIMUM))
                    .then(|| openai_refusal(&message(name, "16", &sent.to_string()), Some(name)))
            })
        }
        let second: Respond = |body, _| reads(body, &[MAX_OUTPUT_TOKENS]);
        let both: Respond = |body, _| reads(body, &[MAX_OUTPUT_TOKENS, MAX_TOKENS_PATH]);
        type Sent = (u32, Option<i64>);
        /// Name, client limit, second limit, whether the operator set it.
        type Row = (&'static str, u32, i64, bool, Respond, bool, &'static [Sent]);
        let rows: [Row; 5] = [
            (
                "the operator's alone",
                4096,
                8,
                true,
                second,
                true,
                &[(4096, Some(8)), (4096, None)],
            ),
            (
                "the operator's, negative",
                4096,
                -5,
                true,
                second,
                true,
                &[(4096, Some(-5)), (4096, None)],
            ),
            (
                "equal values",
                1,
                1,
                true,
                second,
                true,
                &[(1, Some(1)), (1, None)],
            ),
            (
                "both too low",
                1,
                1,
                true,
                both,
                true,
                &[(1, Some(1)), (1, None), (16, None)],
            ),
            (
                "the client's own",
                5,
                5,
                false,
                second,
                false,
                &[(5, Some(5))],
            ),
        ];
        for (name, limit, other, is_operators, respond, serves, sent) in rows {
            for streamed in WALKS {
                let seat = ChainSeat::new(Egress::OpenAiCompat, respond);
                let (router, req) = with_second_limit(&seat, limit, &json!(other), is_operators);

                let (served, _) = send(&router, streamed, req).await;

                assert_eq!(served, serves, "{name} {streamed}");
                let pairs: Vec<Sent> = seat
                    .bodies()
                    .iter()
                    .map(|body| {
                        let (_, limit) = limit_in(body).expect("the limit");
                        let other = body.get(MAX_OUTPUT_TOKENS);
                        (limit, other.map(|other| other.as_i64().expect("a number")))
                    })
                    .collect();
                assert_eq!(pairs, sent, "{name} {streamed}");
            }
        }
    }

    /// The second limit is compared as a number: `5`, `5.0` and `5e0` are one,
    /// whichever the body holds and the refusal repeats, whatever the real limit
    /// is.
    #[tokio::test]
    async fn a_second_limit_is_the_number_repeated_however_either_is_written() {
        fn repeat(body: &serde_json::Value, echo: &str) -> Option<Error> {
            body.get(MAX_OUTPUT_TOKENS)
                .map(|_| openai_refusal(&message(MAX_OUTPUT_TOKENS, "16", echo), None))
        }
        let past_u64 = serde_json::from_str("18446744073709551616").expect("a number");
        let rows: [(serde_json::Value, Respond); 7] = [
            (json!(1e20), |body, _| repeat(body, "1e20")),
            (past_u64, |body, _| repeat(body, "18446744073709551616")),
            (json!(5.5), |body, _| repeat(body, "5.5")),
            (json!(-5), |body, _| repeat(body, "-5")),
            (json!(5.0), |body, _| repeat(body, "5")),
            (json!(5), |body, _| repeat(body, "5.0")),
            (json!(5), |body, _| repeat(body, "5e0")),
        ];
        for (other, refuse) in rows {
            for limit in [3, 5] {
                for is_operators in [true, false] {
                    for streamed in WALKS {
                        let name = format!("{other} {limit} {is_operators} {streamed}");
                        let seat = ChainSeat::new(Egress::OpenAiCompat, refuse);
                        let (router, req) = with_second_limit(&seat, limit, &other, is_operators);

                        let (served, meta) = send(&router, streamed, req).await;

                        assert_eq!(served, is_operators, "{name}");
                        let others: Vec<_> = seat
                            .bodies()
                            .iter()
                            .map(|body| body.get(MAX_OUTPUT_TOKENS).cloned())
                            .collect();
                        let mut expected = vec![Some(other.clone())];
                        expected.extend(is_operators.then_some(None));
                        assert_eq!(others, expected, "{name}");
                        assert!(limits(&seat).iter().all(|sent| *sent == limit), "{name}");
                        assert!(meta.field_repairs.is_empty(), "{name}");
                    }
                }
            }
        }
    }

    /// A refusal that uses the second limit's name but repeats another number
    /// is about the limit routectl wrote: that is raised, and the second
    /// setting stays as whoever set it left it.
    #[tokio::test]
    async fn a_refusal_repeating_another_number_than_the_second_limit_raises_the_real_one() {
        let refuse: Respond = |body, _| {
            let (_, sent) = limit_in(body)?;
            (sent < MINIMUM).then(|| {
                let message = message(MAX_OUTPUT_TOKENS, "16", &sent.to_string());
                openai_refusal(&message, Some(MAX_OUTPUT_TOKENS))
            })
        };
        let rows = [
            ("the client's", json!(4096), false),
            ("the client's null", json!(null), false),
            ("the operator's", json!(4096), true),
            ("the client's float", json!(1.5), false),
            ("the operator's float", json!(1.5), true),
        ];
        for (name, other, is_operators) in rows {
            for streamed in WALKS {
                let seat = ChainSeat::new(Egress::OpenAiCompat, refuse);
                let (router, req) = with_second_limit(&seat, 1, &other, is_operators);

                let (served, meta) = send(&router, streamed, req).await;

                assert!(served, "{name} {streamed}");
                assert_eq!(limits(&seat), [1, MINIMUM], "{name} {streamed}");
                for body in seat.bodies() {
                    assert_eq!(body.get(MAX_OUTPUT_TOKENS), Some(&other), "{name}");
                }
                assert_eq!(actions(&meta), [RAISED], "{name} {streamed}");
            }
        }
    }

    /// A refusal whose `error.param` names another setting the request carries is
    /// about that setting, whatever its message says: the limit stays.
    #[tokio::test]
    async fn a_param_naming_another_setting_leaves_the_limit_alone() {
        let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
            body.get("temperature")
                .map(|_| openai_refusal(&message(MAX_TOKENS_PATH, "16", "1"), Some("temperature")))
        });
        let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
        let mut req = compat_req(&["temperature"]);
        req.max_tokens = Some(1);

        let (served, meta) = send(&router, false, req).await;

        assert!(served);
        assert_eq!(limits(&seat), [1, 1]);
        assert_eq!(succeeded(&meta), [("temperature", true, false)]);
    }

    /// The raise stops at the model's configured output limit, or at 64,000
    /// when none is set.
    #[tokio::test]
    async fn a_raise_never_passes_the_models_output_limit() {
        // (name, configured, minimum named, raised)
        let rows: [(&str, Option<u32>, Respond, Option<u32>); 4] = [
            (
                "default, at the maximum",
                None,
                |body, _| below(body, 64_000),
                Some(64_000),
            ),
            (
                "default, above it",
                None,
                |body, _| below(body, 64_001),
                None,
            ),
            (
                "configured, at the maximum",
                Some(2_000),
                |body, _| below(body, 2_000),
                Some(2_000),
            ),
            (
                "configured, above it",
                Some(2_000),
                |body, _| below(body, 2_001),
                None,
            ),
        ];
        for lane in lanes() {
            for (row, configured, respond, raised) in rows {
                let name = format!("{} {row}", lane.name);
                let seat = ChainSeat::new(lane.egress, respond);
                let mut router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);
                router.install_resolved_models(BTreeMap::from([(
                    "m0".to_string(),
                    Arc::new(
                        ResolvedModel::new(
                            "m0",
                            "p0",
                            Arc::clone(&seat) as Arc<dyn Provider>,
                            upstream_of(lane.egress),
                        )
                        .with_max_output_tokens(configured.unwrap_or(0)),
                    ),
                )]));

                let (served, meta) = send(&router, false, chat_req(1)).await;

                assert_eq!(served, raised.is_some(), "{name}");
                let sent: Vec<u32> = std::iter::once(1).chain(raised).collect();
                assert_eq!(limits(&seat), sent, "{name}");
                assert_nothing_known(&router, &meta, &name);
            }
        }
    }

    /// The form is read on the direct Chat, the direct Responses and the
    /// Converse lane alone, and a login that never sends a limit is not
    /// repaired for one.
    #[cfg(all(feature = "bedrock", feature = "openai-responses"))]
    #[tokio::test]
    async fn no_other_lane_raises_a_limit() {
        const MANTLE_CHAT: &str = "format = \"openai-chat\"\n\
            cloud = { name = \"aws\", region = \"us-west-2\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        const MANTLE_RESPONSES: &str = "format = \"openai-responses\"\n\
            cloud = { name = \"aws\", region = \"us-east-1\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        const LOGIN: &str = "format = \"openai-responses\"\n\
            base_url = \"https://chatgpt.com/backend-api/codex\"\n\
            credential = \"literal:k\"\nauth = \"bearer\"\naccount_id_ref = \"literal:a\"\n";
        const INVOKE: &str = "format = \"bedrock-invoke\"\n\
            cloud = { name = \"aws\", region = \"us-east-1\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        let openai: Respond = |_, _| {
            Some(openai_refusal(
                &message(MAX_OUTPUT_TOKENS, "16", "1"),
                Some(MAX_OUTPUT_TOKENS),
            ))
        };
        let rows: [(&str, &str, Egress, Respond); 5] = [
            ("mantle chat", MANTLE_CHAT, Egress::OpenAiCompat, openai),
            (
                "mantle responses",
                MANTLE_RESPONSES,
                Egress::OpenAiResponses(AuthKind::BedrockMantle),
                openai,
            ),
            (
                "chatgpt login",
                LOGIN,
                Egress::OpenAiResponses(AuthKind::ChatgptOauth),
                openai,
            ),
            ("invoke", INVOKE, Egress::Anthropic, |_, _| {
                Some(bedrock_refusal(&message(MAX_OUTPUT_TOKENS, "16", "1")))
            }),
            ("messages", ANTHROPIC_API_TOML, Egress::Anthropic, |_, _| {
                Some(anthropic_rejection(&message(MAX_TOKENS_PATH, "16", "1")))
            }),
        ];
        for (name, toml, egress, respond) in rows {
            for streamed in WALKS {
                for has_ingress in [true, false] {
                    let seat = ChainSeat::new(egress, respond);
                    let router = chain_router(&[(toml, &seat)], ONE_ATTEMPT);
                    let mut req = chat_req(1);
                    if !has_ingress {
                        req.routectl_internal.ingress_wire = None;
                    }

                    let (served, meta) = send(&router, streamed, req).await;

                    assert!(!served, "{name} {has_ingress}");
                    assert_eq!(seat.calls(), 1, "{name} {has_ingress}");
                    assert!(meta.field_repairs.is_empty(), "{name} {has_ingress}");
                }
            }
        }
    }

    // -------------------------------------------------------------------
    // Beside other repairs and what was learned
    // -------------------------------------------------------------------

    /// A field repaired before the limit refusal is proven by it only when
    /// the refusal answers the body that was sent.
    ///
    /// Mutation check: read an unreadable echo as none in
    /// `answers_another_body` -> red on "a negative number".
    #[tokio::test]
    async fn only_a_refusal_of_the_limit_sent_proves_the_field_repaired_before_it() {
        let rows: [(&str, Respond, bool); 5] = [
            ("the limit sent", below_minimum, true),
            (
                "another number",
                |body, _| Some(refusal_naming(body, MINIMUM, "5")),
                false,
            ),
            (
                "a negative number",
                |body, _| Some(refusal_naming(body, MINIMUM, "-1")),
                false,
            ),
            (
                "a minimum equal to the limit",
                |body, _| Some(refusal_naming(body, 1, "1")),
                false,
            ),
            (
                "another param",
                |_, _| {
                    Some(openai_refusal(
                        &message(MAX_TOKENS_PATH, "16", "1"),
                        Some("top_p"),
                    ))
                },
                false,
            ),
        ];
        for (name, limit_answer, proves) in rows {
            let seat = ChainSeat::new(Egress::OpenAiCompat, limit_answer);
            let first = TemperatureFirst(seat);
            let router = router_over(OPENAI_COMPAT_TOML, Arc::new(first), UNPROFILED_MODEL);
            let mut req = compat_req(&["temperature"]);
            req.max_tokens = Some(1);

            let (served, meta) = send(&router, false, req).await;

            assert_eq!(served, proves, "{name}");
            let learned: Vec<_> = verdicts(&meta).into_iter().map(|(key, _)| key).collect();
            let expected: Vec<String> = proves.then(|| key("temperature")).into_iter().collect();
            assert_eq!(learned, expected, "{name}");
            assert_eq!(
                succeeded(&meta)[0],
                ("temperature", proves, proves),
                "{name}"
            );
            assert_eq!(meta.field_repairs.len(), 1 + usize::from(proves), "{name}");
        }
    }

    /// A seat that refuses a `temperature`, then answers as the seat inside.
    struct TemperatureFirst(Arc<ChainSeat>);

    impl TemperatureFirst {
        fn refused(&self, req: &ChatRequest) -> Result<Option<Error>> {
            let body = self.0.body_of(req)?;
            if body.get("temperature").is_none() {
                return Ok(None);
            }
            if let Some(tap) = req.routectl_internal.wire_tap.as_ref() {
                tap.deposit(serde_json::to_vec(&body).expect("serialize").into());
            }
            Ok(Some(compat_rejection("temperature")))
        }
    }

    #[async_trait::async_trait]
    impl Provider for TemperatureFirst {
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
            match self.refused(&req)? {
                Some(refusal) => Err(refusal),
                None => self.0.complete(req).await,
            }
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            match self.refused(&req)? {
                Some(refusal) => Err(refusal),
                None => self.0.stream(req).await,
            }
        }
    }

    fn upstream_of(egress: Egress) -> &'static str {
        match egress {
            Egress::Anthropic => "upstream",
            Egress::OpenAiCompat => UNPROFILED_MODEL,
            Egress::OpenAiCompatModern => "gpt-5.6-terra",
            #[cfg(feature = "openai-responses")]
            Egress::OpenAiResponses(_) => "gpt-5.6-terra",
            #[cfg(feature = "bedrock")]
            Egress::BedrockConverse => CONVERSE_MODEL,
        }
    }

    /// A router whose one model is `provider`, configured by `toml`.
    fn router_over(toml: &str, provider: Arc<dyn Provider>, upstream: &str) -> Router {
        let placeholder = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
        let mut router = chain_router(&[(toml, &placeholder)], ONE_ATTEMPT);
        router.install_resolved_models(BTreeMap::from([(
            "m0".to_string(),
            Arc::new(ResolvedModel::new("m0", "p0", provider, upstream)),
        )]));
        router
    }

    /// A client member that happens to be named like the limit is a field of its
    /// own: removing it does not keep the limit from being raised, and the
    /// refusal of the limit proves the removal.
    ///
    /// Mutation check: fold a member's name in `FieldIdentity::of_member` ->
    /// red (the limit is not raised).
    #[tokio::test]
    async fn a_client_member_named_like_the_limit_is_another_field() {
        let seat = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
            if body.get(MAX_OUTPUT_TOKENS).is_some() {
                return Some(openai_refusal(
                    "Unsupported parameter: 'max_output_tokens' is not supported with this model.",
                    Some(MAX_OUTPUT_TOKENS),
                ));
            }
            below(body, MINIMUM).or_else(|| Some(unavailable()))
        });
        let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);
        let mut req = chat_req(1);
        req.provider_extras = Some(json!({"max_output_tokens": 5}));
        let client = json!({
            "model": ALIAS,
            "max_tokens": 1,
            "max_output_tokens": 5,
            "messages": [{"role": "user", "content": "hello"}],
        });
        if let Some(wire) = req.routectl_internal.ingress_wire.as_mut() {
            wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
        }

        let (_, meta) = send(&router, false, req).await;

        assert_eq!(limits(&seat), [1, 1, MINIMUM]);
        assert_eq!(
            succeeded(&meta),
            [
                ("carried_member", true, true),
                (MAX_TOKENS_PATH, false, false),
            ],
        );
    }

    /// After a raise, a refusal of the limit under its other name is of the
    /// same setting: it proves nothing about the raise. A Chat client's is also
    /// laid to the declared edit; a Messages client's has none to be laid to.
    ///
    /// Mutation check: keep the limit's names apart in `FieldIdentity::folded`
    /// -> red on the Messages client (the repair reads as succeeded).
    #[tokio::test]
    async fn a_refusal_under_the_limits_other_name_does_not_prove_the_raise() {
        for dialect in [IngressDialect::Chat, IngressDialect::Anthropic] {
            let seat = ChainSeat::new(Egress::OpenAiCompatModern, |body, _| {
                below(body, MINIMUM).or_else(|| {
                    Some(openai_refusal(
                        "The limit cannot be used here.",
                        Some(MAX_COMPLETION_TOKENS),
                    ))
                })
            });
            let router = chain_router(&[(OPENAI_COMPAT_TOML, &seat)], ONE_ATTEMPT);

            let req = client_req(dialect, MAX_TOKENS_PATH, 1);
            let (served, meta) = send(&router, false, req).await;

            assert!(!served, "{dialect:?}");
            assert_eq!(limits(&seat), [1, MINIMUM], "{dialect:?}");
            assert_eq!(
                succeeded(&meta),
                [(MAX_TOKENS_PATH, false, false)],
                "{dialect:?}"
            );
            assert_eq!(step_exits(&router), (0, 1), "{dialect:?}");
        }
    }

    /// A raise to a limit a lane could learn is still not learned, and the
    /// request after it is sent as the client asked.
    #[tokio::test]
    async fn a_raise_to_a_learnable_size_teaches_nothing() {
        for lane in lanes() {
            let seat = ChainSeat::new(lane.egress, |body, _| below(body, 8_000));
            let router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);
            for request in 1..=2 {
                let (served, meta) = send(&router, false, chat_req(5_000)).await;

                assert!(served, "{}", lane.name);
                assert_eq!(
                    limits(&seat),
                    [5_000, 8_000].repeat(request),
                    "{}",
                    lane.name
                );
                assert_eq!(actions(&meta), [RAISED], "{}", lane.name);
                assert_nothing_known(&router, &meta, lane.name);
            }
        }
    }

    /// The fallback is sent the client's own limit. Two tokens, not one: an
    /// availability check never leaves its run of seats.
    #[tokio::test]
    async fn the_fallback_gets_the_clients_own_limit_after_a_raise() {
        let first = ChainSeat::new(Egress::OpenAiCompat, |body, _| {
            below(body, MINIMUM).or_else(|| Some(unavailable()))
        });
        let second = ChainSeat::new(Egress::OpenAiCompat, |_, _| None);
        let router = chain_router(
            &[(OPENAI_COMPAT_TOML, &first), (OPENAI_COMPAT_TOML, &second)],
            ONE_ATTEMPT,
        );

        let (served, meta) = send(&router, false, chat_req(2)).await;

        assert!(served);
        assert_eq!(limits(&first), [2, MINIMUM]);
        assert_eq!(limits(&second), [2]);
        assert_eq!(succeeded(&meta), [(MAX_TOKENS_PATH, false, false)]);
    }

    #[cfg(feature = "bedrock")]
    mod converse {
        use super::*;

        const CLIENT: u32 = 100_000;

        fn above(body: &serde_json::Value, limit: u32) -> Option<Error> {
            let (_, sent) = limit_in(body)?;
            (sent > limit).then(|| {
                bedrock_refusal(&format!(
                    "The maximum tokens you requested exceeds the model limit of {limit}. Try \
                     again with a maximum tokens value that is lower than {limit}."
                ))
            })
        }

        fn converse_router(seat: &Arc<ChainSeat>) -> Router {
            chain_router(&[(CONVERSE_TOML, seat)], ONE_ATTEMPT)
        }

        /// A maximum and a minimum that exclude each other stop at the first
        /// value already sent, though the two refusals have different forms:
        /// whether the repeat would be the lowered value or the raised one.
        ///
        /// Mutation checks: leave a raise out of the sent-value comparison in
        /// `is_unsent` -> red on "the client's own value again"; leave a
        /// ceiling out -> red on "the lowered value again".
        #[tokio::test]
        async fn a_maximum_and_a_minimum_that_exclude_each_other_stop_at_the_repeat() {
            let rows: [(&str, u32, &[u32]); 2] = [
                ("the lowered value again", CLIENT, &[CLIENT, 16_000, 32_000]),
                ("the client's own value again", 32_000, &[32_000, 16_000]),
            ];
            for (name, client, sent) in rows {
                for streamed in WALKS {
                    let seat = ChainSeat::new(Egress::BedrockConverse, |body, _| {
                        above(body, 16_000).or_else(|| below(body, 32_000))
                    });
                    let router = converse_router(&seat);

                    let (served, meta) = send(&router, streamed, chat_req(client)).await;

                    assert!(!served, "{name}");
                    assert_eq!(limits(&seat), sent, "{name}");
                    assert_nothing_known(&router, &meta, name);
                }
            }
        }

        /// A limit lowered and then raised in one request is not learned at
        /// either value.
        ///
        /// Two checks hold this. Mutation check: let `proven_value` skip a raise
        /// and `install_step` keep the slot after one -> red (16,000 is
        /// learned); either alone stays green.
        #[tokio::test]
        async fn a_raise_keeps_the_lowered_limit_before_it_from_being_learned() {
            for streamed in WALKS {
                let seat =
                    ChainSeat::new(Egress::BedrockConverse, |body, position| match position {
                        0 => above(body, 16_000),
                        1 => below(body, 32_000),
                        _ => None,
                    });
                let router = converse_router(&seat);

                let (served, meta) = send(&router, streamed, chat_req(CLIENT)).await;

                assert!(served);
                assert_eq!(limits(&seat), [CLIENT, 16_000, 32_000]);
                assert_eq!(
                    actions(&meta),
                    [("field_ceiling_repair", true, false), RAISED],
                );
                assert_nothing_known(&router, &meta, "raised");
            }
        }

        /// Only the latest step on the limit counts: one lowered again after a
        /// raise is learned at the last value, the one the upstream took.
        #[tokio::test]
        async fn a_limit_lowered_again_after_a_raise_is_learned_at_the_last_value() {
            let seat = ChainSeat::new(Egress::BedrockConverse, |body, position| match position {
                0 => above(body, 16_000),
                1 => below(body, 32_000),
                2 => above(body, 24_000),
                _ => None,
            });
            let router = converse_router(&seat);

            let (served, meta) = send(&router, false, chat_req(CLIENT)).await;

            assert!(served);
            assert_eq!(limits(&seat), [CLIENT, 16_000, 32_000, 24_000]);
            assert_eq!(
                verdicts(&meta),
                [(key(MAX_TOKENS_PATH), Some(VerdictValue::Ceiling(24_000)))]
            );
        }

        /// A learned upper limit outlives a raise on its lane.
        #[tokio::test]
        async fn a_learned_upper_limit_stays_after_a_raise() {
            let seat = ChainSeat::new(Egress::BedrockConverse, |body, _| {
                above(body, 16_000).or_else(|| below(body, 5_000))
            });
            let router = converse_router(&seat);
            let (served, taught) = send(&router, false, chat_req(CLIENT)).await;
            assert!(served && taught.learned_capabilities.len() == 1, "premise");
            acknowledge_meta(&router, &taught);

            let (served, raised) = send(&router, false, chat_req(1)).await;
            assert!(served);
            assert!(raised.learned_capabilities.is_empty());
            assert!(raised.cleared_capabilities.is_empty());
            let (served, _) = send(&router, false, chat_req(CLIENT)).await;

            assert!(served);
            assert_eq!(limits(&seat), [CLIENT, 16_000, 1, 5_000, 16_000]);
        }
    }

    // -------------------------------------------------------------------
    // The availability check
    // -------------------------------------------------------------------

    /// A seat whose stream breaks with an overload after its first content.
    struct BreaksLate(Arc<ChainSeat>);

    #[async_trait::async_trait]
    impl Provider for BreaksLate {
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
            self.0.complete(req).await?;
            Err(overloaded())
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            let opened = self.0.stream(req).await?;
            Ok(opened.chain(stream::iter([Err(overloaded())])).boxed())
        }
    }

    fn overloaded() -> Error {
        Error::upstream(
            "chain-seat",
            529,
            r#"{"error":{"type":"overloaded_error","message":"busy"}}"#,
        )
    }

    /// A one-token request is an availability check by what the client asked,
    /// so raising it changes nothing: it is reported as one, is not retried on
    /// an overload, and does not open the breaker, whole or streamed. A
    /// two-token request, raised the same way, is the control.
    ///
    /// Mutation checks: read the attempt's request in `is_probe_request` at
    /// the stream wrap -> red on the streamed check.
    #[tokio::test]
    async fn a_raised_availability_check_is_still_one() {
        for (limit, is_check) in [(1, true), (2, false)] {
            for streamed in WALKS {
                let name = format!("limit {limit} streamed {streamed}");
                let seat = ChainSeat::new(Egress::OpenAiCompat, below_minimum);
                let toml = format!("{OPENAI_COMPAT_TOML}circuit_failures = 1\n");
                let provider = Arc::new(BreaksLate(Arc::clone(&seat)));
                let router = router_over(&toml, provider, UNPROFILED_MODEL);
                let kept = routectl_core::RequestObservation::new();
                let mut req = chat_req(limit);
                req.routectl_internal.observation = Some(kept.clone());

                if streamed {
                    let opened = router.stream_with_options(req, RouterOptions::new()).await;
                    let frames: Vec<_> = opened.result.expect("opens").collect().await;
                    assert!(frames.last().is_some_and(Result::is_err), "{name}: premise");
                } else {
                    let (served, _) = send(&router, false, req).await;
                    assert!(!served, "{name}: premise");
                }

                assert_eq!(limits(&seat), [limit, MINIMUM], "{name}: raised once");
                assert_eq!(kept.snapshot().probe, is_check, "{name}");
                let _ = send(&router, false, chat_req(1)).await;
                let was_dialed = seat.calls() > 2;
                assert_eq!(
                    was_dialed, is_check,
                    "{name}: only a check spares the breaker"
                );
            }
        }
    }
}
