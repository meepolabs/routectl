// A thinking budget below the provider's minimum: the refusal names the
// minimum and the request is sent again at it, on the direct Messages lane and
// on Bedrock Invoke and Converse. Nothing is learned from it, so the next
// request goes out with the client's own budget again. Read off the bodies an
// upstream would receive.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

mod low_budget {
    use super::*;

    use crate::wire_check_state::{CheckOutcome, FieldRepairOutcome};
    use routectl_core::wire_check::{IngressDialect, IngressWire};

    const MINIMUM: u32 = 1024;
    const BUDGET_PATH: &str = "thinking.enabled.budget_tokens";
    const CLIENT_LIMIT: u32 = 8_000;
    const RAISED: (&str, &str, bool, bool) =
        (BUDGET_PATH, "field_rewrite_higher_repair", true, false);
    const MANTLE_TOML: &str = "format = \"anthropic-messages\"\n\
        cloud = { name = \"aws\", region = \"us-west-2\" }\n\
        credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";

    // -------------------------------------------------------------------
    // Refusals, as the public reports quote them
    // -------------------------------------------------------------------

    fn message(minimum: u32) -> String {
        format!("{BUDGET_PATH}: Input should be greater than or equal to {minimum}")
    }

    #[cfg(feature = "bedrock")]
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

    /// The object of `body` that holds the Anthropic members.
    fn members(body: &serde_json::Value) -> &serde_json::Value {
        body.get("additionalModelRequestFields").unwrap_or(body)
    }

    fn budget_of(body: &serde_json::Value) -> serde_json::Value {
        members(body)["thinking"]["budget_tokens"].clone()
    }

    fn budgets(seat: &ChainSeat) -> Vec<serde_json::Value> {
        seat.bodies().iter().map(budget_of).collect()
    }

    fn limit_of(body: &serde_json::Value) -> Option<u64> {
        sent_max_tokens(body).or_else(|| body["inferenceConfig"]["maxTokens"].as_u64())
    }

    fn is_below(body: &serde_json::Value, minimum: u32) -> bool {
        budget_of(body)
            .as_u64()
            .is_some_and(|sent| sent < u64::from(minimum))
    }

    /// Refuse an Anthropic body whose budget is below `minimum`, naming it.
    fn below(body: &serde_json::Value, minimum: u32) -> Option<Error> {
        is_below(body, minimum).then(|| anthropic_rejection(&message(minimum)))
    }

    #[cfg(feature = "bedrock")]
    /// The model's refusal behind the prefix Converse puts before it.
    fn prefixed(minimum: u32) -> Error {
        bedrock_refusal(&format!(
            "The model returned the following errors: {}",
            message(minimum)
        ))
    }

    // -------------------------------------------------------------------
    // Requests and lanes
    // -------------------------------------------------------------------

    /// A Messages client's request with `thinking` and `limit`, as the ingress
    /// parses it.
    fn thinking_client(limit: Option<u32>, thinking: serde_json::Value) -> ChatRequest {
        let mut client = json!({
            "model": ALIAS,
            "messages": [{"role": "user", "content": "hello"}],
            "thinking": thinking,
        });
        if let Some(limit) = limit {
            client["max_tokens"] = json!(limit);
        }
        let mut req = req_on(ALIAS);
        req.max_tokens = limit;
        req.provider_extras = None;
        req.reasoning = Some(ReasoningConfig {
            effort: None,
            max_tokens: thinking["budget_tokens"]
                .as_u64()
                .and_then(|budget| u32::try_from(budget).ok()),
            exclude: None,
            enabled: Some(true),
        });
        req.routectl_internal.anthropic_thinking_display =
            thinking["display"].as_str().map(str::to_string);
        req.routectl_internal.anthropic_thinking = native_thinking(thinking);
        req.routectl_internal.ingress_wire = Some(IngressWire {
            dialect: IngressDialect::Anthropic,
            client_version: None,
            bytes: serde_json::to_vec(&client).expect("serialize").into(),
        });
        req
    }

    fn enabled(budget: serde_json::Value) -> serde_json::Value {
        json!({"type": "enabled", "budget_tokens": budget})
    }

    fn budget_req(budget: u32) -> ChatRequest {
        thinking_client(Some(CLIENT_LIMIT), enabled(json!(budget)))
    }

    /// A low budget beside a forced tool, which leaves thinking out of the body.
    fn forced_tool_req() -> ChatRequest {
        let mut req = budget_req(200);
        let tool = json!({"name": "lookup", "input_schema": {"type": "object"}});
        req.tools = Some(vec![serde_json::from_value(tool).expect("a tool")]);
        req.tool_choice = Some(json!({"type": "any"}));
        req
    }

    #[derive(Clone, Copy)]
    struct Lane {
        name: &'static str,
        toml: &'static str,
        egress: Egress,
        below_minimum: Respond,
        always: Respond,
        /// Whether the lane forwards the client's body in its own shape.
        is_native: bool,
    }

    fn lanes() -> Vec<Lane> {
        vec![
            Lane {
                name: "messages",
                toml: ANTHROPIC_API_TOML,
                egress: Egress::Anthropic,
                below_minimum: |body, _| below(body, MINIMUM),
                always: |_, _| Some(anthropic_rejection(&message(MINIMUM))),
                is_native: true,
            },
            #[cfg(feature = "bedrock")]
            Lane {
                name: "invoke",
                toml: "format = \"bedrock-invoke\"\n\
                    cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                    credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
                egress: Egress::Anthropic,
                below_minimum: |body, _| {
                    is_below(body, MINIMUM).then(|| bedrock_refusal(&message(MINIMUM)))
                },
                always: |_, _| Some(bedrock_refusal(&message(MINIMUM))),
                is_native: true,
            },
            #[cfg(feature = "bedrock")]
            Lane {
                name: "converse",
                toml: "format = \"bedrock-converse\"\n\
                    cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                    credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
                egress: Egress::BedrockConverse,
                below_minimum: |body, _| is_below(body, MINIMUM).then(|| prefixed(MINIMUM)),
                always: |_, _| Some(prefixed(MINIMUM)),
                is_native: false,
            },
        ]
    }

    #[derive(Clone, Copy, Debug)]
    enum Surface {
        Whole,
        Stream,
        Count,
    }

    const SURFACES: [Surface; 3] = [Surface::Whole, Surface::Stream, Surface::Count];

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

    fn records(
        meta: &crate::router::DispatchMeta,
    ) -> Vec<(&'static str, &'static str, bool, bool)> {
        meta.field_repairs
            .iter()
            .map(|repair| {
                (
                    repair.field_path,
                    repair.action,
                    repair.repair_succeeded,
                    repair.learned,
                )
            })
            .collect()
    }

    fn assert_nothing_known(router: &Router, meta: &crate::router::DispatchMeta, name: &str) {
        assert!(meta.learned_capabilities.is_empty(), "{name}: learned");
        assert!(meta.cleared_capabilities.is_empty(), "{name}: cleared");
        assert!(router.learned_capability_snapshot().is_empty(), "{name}");
    }

    /// A router over one seat on `lane`. A token count needs a model id known
    /// to be a Claude one on a Bedrock lane.
    fn lane_router(lane: &Lane, seat: &Arc<ChainSeat>) -> Router {
        let mut router = chain_router(&[(lane.toml, seat)], ONE_ATTEMPT);
        router.install_resolved_models(BTreeMap::from([(
            "m0".to_string(),
            Arc::new(ResolvedModel::new(
                "m0",
                "p0",
                Arc::clone(seat) as Arc<dyn Provider>,
                "us.anthropic.zz-budget",
            )),
        )]));
        router
    }

    fn messages_router(respond: Respond) -> (Arc<ChainSeat>, Router) {
        let seat = ChainSeat::new(Egress::Anthropic, respond);
        let router = anthropic_router(&seat, ONE_ATTEMPT);
        (seat, router)
    }

    // -------------------------------------------------------------------
    // The raise
    // -------------------------------------------------------------------

    /// Every request with a budget below the minimum is answered at the
    /// minimum, whole, streamed and counted, and the next one goes out with
    /// the client's own budget again. A budget of zero is a whole number that
    /// is too low like any other.
    #[tokio::test]
    async fn a_budget_below_the_minimum_is_raised_on_every_request_and_learned_on_none() {
        for lane in lanes() {
            for budget in [0, 200, MINIMUM - 1] {
                for surface in SURFACES {
                    let name = format!("{} {budget} {surface:?}", lane.name);
                    let seat = ChainSeat::new(lane.egress, lane.below_minimum);
                    let router = lane_router(&lane, &seat);

                    for request in 1..=2 {
                        let (served, meta) = send(&router, surface, budget_req(budget)).await;

                        assert!(served, "{name}");
                        assert_eq!(budgets(&seat), [budget, MINIMUM].repeat(request), "{name}");
                        assert_eq!(records(&meta), [RAISED], "{name}");
                        assert_nothing_known(&router, &meta, &name);
                    }
                    let counters = router.field_repair_counters();
                    assert_eq!(counters.repair_lossy, 2, "{name}: counted as lossy");
                }
            }
        }
    }

    /// The retry is the refused body with another budget and nothing else: the
    /// rest of the client's thinking object, its display and its messages stay
    /// as sent.
    #[tokio::test]
    async fn a_raise_changes_the_budget_and_nothing_else() {
        for lane in lanes() {
            let seat = ChainSeat::new(lane.egress, lane.below_minimum);
            let router = lane_router(&lane, &seat);
            let thinking = json!({"type": "enabled", "budget_tokens": 200,
                "display": "summarized", "zz_later_member": {"kept": true}});

            let (served, _) = send(
                &router,
                Surface::Whole,
                thinking_client(Some(CLIENT_LIMIT), thinking),
            )
            .await;

            assert!(served, "{}", lane.name);
            let [refused, retried] = <[_; 2]>::try_from(seat.bodies()).expect("two calls");
            let mut expected = refused;
            let pointer = if lane.is_native {
                "/thinking/budget_tokens"
            } else {
                "/additionalModelRequestFields/thinking/budget_tokens"
            };
            *expected.pointer_mut(pointer).expect("a budget") = json!(MINIMUM);
            assert_eq!(retried, expected, "{}", lane.name);
            assert_eq!(members(&retried)["thinking"]["display"], "summarized");
        }
    }

    /// The raise is a declared edit: the repaired body checks clean, and the
    /// refusal's finding says it was repaired at a loss.
    #[tokio::test]
    async fn a_raised_budget_checks_clean_and_is_reported_as_a_loss() {
        for lane in lanes().into_iter().filter(|lane| lane.is_native) {
            let seat = ChainSeat::new(lane.egress, lane.below_minimum);
            let router = lane_router(&lane, &seat);

            let (served, _) = send(&router, Surface::Whole, budget_req(200)).await;

            assert!(served, "{}", lane.name);
            let snapshot = router.wire_check_snapshot();
            assert_eq!(
                snapshot.loss,
                [],
                "{}: no undeclared difference: {:?}",
                lane.name,
                snapshot.findings
            );
            assert!(
                snapshot
                    .checks
                    .iter()
                    .any(|check| check.outcome == CheckOutcome::Clean),
                "{}: premise: the repaired body was compared",
                lane.name,
            );
            assert_eq!(
                rejection_outcomes(&router),
                [FieldRepairOutcome::RepairedLossy],
                "{}",
                lane.name
            );
        }
    }

    /// The minimum is applied only below the output limit that goes out,
    /// whoever set that limit and however high the minimum is.
    #[tokio::test]
    async fn a_budget_is_raised_only_below_the_limit_sent() {
        /// Name, client limit, configured limit, minimum named, raised.
        type Row = (&'static str, Option<u32>, u32, Respond, Option<u32>);
        let rows: [Row; 10] = [
            ("limit 500", Some(500), 0, |b, _| below(b, 1024), None),
            ("limit 1024", Some(1024), 0, |b, _| below(b, 1024), None),
            (
                "limit 1025",
                Some(1025),
                0,
                |b, _| below(b, 1024),
                Some(1024),
            ),
            (
                "the default fill",
                None,
                0,
                |b, _| below(b, 1024),
                Some(1024),
            ),
            (
                "a configured fill at the minimum",
                None,
                1024,
                |b, _| below(b, 1024),
                None,
            ),
            (
                "a configured fill above it",
                None,
                1025,
                |b, _| below(b, 1024),
                Some(1024),
            ),
            (
                "a client limit beside a configured one",
                Some(500),
                8_000,
                |b, _| below(b, 1024),
                None,
            ),
            (
                "a high minimum that fits",
                Some(16_000),
                0,
                |b, _| below(b, 8_000),
                Some(8_000),
            ),
            (
                "a high minimum at the limit",
                Some(16_000),
                0,
                |b, _| below(b, 16_000),
                None,
            ),
            (
                "a high minimum above the limit",
                Some(16_000),
                0,
                |b, _| below(b, 16_001),
                None,
            ),
        ];
        for (name, limit, configured, respond, raised) in rows {
            for surface in SURFACES {
                let name = format!("{name} {surface:?}");
                let (seat, mut router) = messages_router(respond);
                router.install_resolved_models(BTreeMap::from([(
                    "m0".to_string(),
                    Arc::new(
                        ResolvedModel::new(
                            "m0",
                            "p0",
                            Arc::clone(&seat) as Arc<dyn Provider>,
                            "upstream",
                        )
                        .with_max_output_tokens(configured),
                    ),
                )]));
                let req = thinking_client(limit, enabled(json!(200)));

                let (served, meta) = send(&router, surface, req).await;

                assert_eq!(served, raised.is_some(), "{name}");
                let sent: Vec<u32> = std::iter::once(200).chain(raised).collect();
                assert_eq!(budgets(&seat), sent, "{name}");
                let limits: Vec<_> = seat.bodies().iter().map(limit_of).collect();
                assert!(
                    limits.iter().all(|sent| *sent == limits[0]),
                    "{name}: no limit is changed: {limits:?}"
                );
                assert_eq!(meta.field_repairs.len(), sent.len() - 1, "{name}");
                assert_nothing_known(&router, &meta, &name);
            }
        }
    }

    /// Converse sends the limit routectl fills beside legacy thinking, and that
    /// is the one the budget has to stay below.
    #[cfg(feature = "bedrock")]
    #[tokio::test]
    async fn a_budget_is_raised_below_the_limit_converse_fills() {
        for (configured, raised) in [(0, true), (1024, false), (1025, true)] {
            let lane = lanes().pop().expect("the converse lane");
            let seat = ChainSeat::new(lane.egress, lane.below_minimum);
            let mut router = chain_router(&[(lane.toml, &seat)], ONE_ATTEMPT);
            router.install_resolved_models(BTreeMap::from([(
                "m0".to_string(),
                Arc::new(
                    ResolvedModel::new(
                        "m0",
                        "p0",
                        Arc::clone(&seat) as Arc<dyn Provider>,
                        CONVERSE_MODEL,
                    )
                    .with_max_output_tokens(configured),
                ),
            )]));
            let req = thinking_client(None, enabled(json!(200)));

            let (served, _) = send(&router, Surface::Whole, req).await;

            assert_eq!(served, raised, "{configured}");
            assert_eq!(seat.calls(), 1 + usize::from(raised), "{configured}");
            assert!(limit_of(&seat.bodies()[0]).is_some(), "premise: filled");
        }
    }

    // -------------------------------------------------------------------
    // Refusals that raise nothing
    // -------------------------------------------------------------------

    /// Only a budget that is a whole number below the minimum is too low. Any
    /// other one is the provider's to refuse.
    #[tokio::test]
    async fn a_budget_that_is_no_whole_number_below_the_minimum_stays_the_providers_error() {
        let rows = [
            ("missing", json!({"type": "enabled"})),
            (
                "of another type",
                json!({"type": "adaptive", "budget_tokens": 200}),
            ),
            ("null", enabled(json!(null))),
            ("a string", enabled(json!("200"))),
            ("negative", enabled(json!(-1))),
            ("a fraction", enabled(json!(200.5))),
            ("a float", enabled(json!(200.0))),
            ("the minimum itself", enabled(json!(1024))),
            ("above the minimum", enabled(json!(2048))),
            ("past u32", enabled(json!(5_000_000_000_u64))),
        ];
        for (name, thinking) in rows {
            for surface in SURFACES {
                let name = format!("{name} {surface:?}");
                let (seat, router) =
                    messages_router(|_, _| Some(anthropic_rejection(&message(MINIMUM))));
                let req = thinking_client(Some(CLIENT_LIMIT), thinking.clone());

                let (served, meta) = send(&router, surface, req).await;

                assert!(!served, "{name}");
                assert_eq!(seat.calls(), 1, "{name}");
                assert!(meta.field_repairs.is_empty(), "{name}");
                assert_eq!(router.field_repair_counters().repair_attempted, 0, "{name}");
                assert_nothing_known(&router, &meta, &name);
            }
        }
    }

    /// The form naming `minimum`, spelled as given, for a budget too low.
    fn not_the_form(body: &serde_json::Value, minimum: &str) -> Option<Error> {
        is_below(body, MINIMUM).then(|| {
            anthropic_rejection(&format!(
                "{BUDGET_PATH}: Input should be greater than or equal to {minimum}"
            ))
        })
    }

    /// Text around the form, or a number that is not a plain one, names no
    /// minimum.
    #[tokio::test]
    async fn a_message_that_is_not_the_whole_form_raises_nothing() {
        let rows: [(&str, Respond); 9] = [
            ("a trailing space", |body, _| not_the_form(body, "1024 ")),
            ("a leading zero", |body, _| not_the_form(body, "01024")),
            ("a fraction", |body, _| not_the_form(body, "1024.0")),
            ("past u32", |body, _| not_the_form(body, "4294967296")),
            ("a relay's suffix", |body, _| {
                is_below(body, MINIMUM)
                    .then(|| anthropic_rejection(&format!("{} (tid: 1)", message(MINIMUM))))
            }),
            ("a signed number", |body, _| not_the_form(body, "+1024")),
            ("another comparison", |body, _| {
                is_below(body, MINIMUM).then(|| {
                    anthropic_rejection(
                        "thinking.enabled.budget_tokens: Input should be greater than 1024",
                    )
                })
            }),
            ("prose", |body, _| {
                is_below(body, MINIMUM).then(|| {
                    anthropic_rejection(
                        "thinking.type.enabled requires thinking.budget_tokens to be at \
                         least 1024",
                    )
                })
            }),
            ("the field refused outright", |body, _| {
                is_below(body, MINIMUM).then(|| {
                    anthropic_rejection(
                        "thinking.enabled.budget_tokens: Extra inputs are not permitted",
                    )
                })
            }),
        ];
        for (name, respond) in rows {
            let (seat, router) = messages_router(respond);

            let (served, meta) = send(&router, Surface::Whole, budget_req(200)).await;

            assert!(!served, "{name}");
            assert_eq!(budgets(&seat), [200], "{name}");
            assert_nothing_known(&router, &meta, name);
        }
    }

    /// No report shows the form on the Mantle Messages lane, so it raises
    /// nothing there.
    #[tokio::test]
    async fn the_mantle_messages_lane_raises_no_budget() {
        for surface in [Surface::Whole, Surface::Stream] {
            let seat = ChainSeat::new(Egress::Anthropic, |body, _| below(body, MINIMUM));
            let router = chain_router(&[(MANTLE_TOML, &seat)], ONE_ATTEMPT);

            let (served, meta) = send(&router, surface, budget_req(200)).await;

            assert!(!served, "{surface:?}");
            assert_eq!(budgets(&seat), [200], "{surface:?}");
            assert!(meta.field_repairs.is_empty(), "{surface:?}");
        }
    }

    /// A budget is raised only when the body that went out is known to carry
    /// it: not when the egress left the thinking out beside a forced tool, and
    /// not when no body was recorded.
    #[tokio::test]
    async fn a_budget_the_sent_body_is_not_known_to_carry_is_not_raised() {
        let refuse: Respond = |_, _| Some(anthropic_rejection(&message(MINIMUM)));
        let forced = forced_tool_req();
        let mut without_ingress = budget_req(200);
        without_ingress.routectl_internal.ingress_wire = None;
        let rows = [
            ("thinking left out", forced, usize::MAX),
            ("no client body", without_ingress, usize::MAX),
            ("no recorded body", budget_req(200), 0),
        ];
        for (name, req, deposits) in rows {
            for surface in SURFACES {
                let seat = ChainSeat::depositing(Egress::Anthropic, refuse, deposits);
                let router = anthropic_router(&seat, ONE_ATTEMPT);

                let (served, meta) = send(&router, surface, req.clone()).await;

                assert!(!served, "{name} {surface:?}");
                assert_eq!(seat.calls(), 1, "{name} {surface:?}");
                assert!(meta.field_repairs.is_empty(), "{name} {surface:?}");
            }
        }
    }

    /// A `type` member at the root of the body, or of Converse's field bag, names
    /// no thinking: a client member it happens to point at is no budget.
    #[tokio::test]
    async fn a_type_member_at_the_root_names_no_thinking_budget() {
        let stray = json!({"type": "thinking", "enabled": {"budget_tokens": 5}});
        for lane in lanes() {
            for surface in SURFACES {
                let name = format!("{} {surface:?}", lane.name);
                let seat = ChainSeat::new(lane.egress, lane.always);
                let router = lane_router(&lane, &seat);
                let mut req = forced_tool_req();
                req.provider_extras = Some(stray.clone());

                let (served, meta) = send(&router, surface, req).await;

                assert!(!served, "{name}");
                let body = seat.bodies().remove(0);
                let sent = members(&body);
                assert_eq!(sent["type"], stray["type"], "{name}: premise");
                assert_eq!(sent["enabled"], stray["enabled"], "{name}: premise");
                assert!(sent.get("thinking").is_none(), "{name}: premise");
                assert_eq!(seat.calls(), 1, "{name}");
                assert!(meta.field_repairs.is_empty(), "{name}");
            }
        }
    }

    /// A budget routectl translated from another dialect is already at the
    /// known minimum, and a refusal naming a higher one is left as it is.
    #[tokio::test]
    async fn a_translated_budget_is_not_raised() {
        let (seat, router) = messages_router(|body, _| below(body, 2048));
        let mut req = compat_req(&[]);
        req.max_tokens = Some(CLIENT_LIMIT);
        req.reasoning = Some(ReasoningConfig {
            effort: None,
            max_tokens: Some(200),
            exclude: None,
            enabled: None,
        });
        req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::NotCaptured;

        let (served, meta) = send(&router, Surface::Whole, req).await;

        assert!(!served);
        assert_eq!(budgets(&seat), [1024]);
        assert!(meta.field_repairs.is_empty());
    }

    // -------------------------------------------------------------------
    // Beside other repairs
    // -------------------------------------------------------------------

    /// A higher minimum raises again; the same one, sent already, does not.
    #[tokio::test]
    async fn a_raised_budget_refused_again_is_raised_only_to_a_new_minimum() {
        let rows: [(&str, Respond, bool, &[u32]); 2] = [
            (
                "a higher minimum",
                |body, position| below(body, if position == 0 { 1024 } else { 2048 }),
                true,
                &[200, 1024, 2048],
            ),
            (
                "the same minimum",
                |_, _| Some(anthropic_rejection(&message(1024))),
                false,
                &[200, 1024],
            ),
        ];
        for (name, respond, serves, sent) in rows {
            let (seat, router) = messages_router(respond);

            let (served, meta) = send(&router, Surface::Whole, budget_req(200)).await;

            assert_eq!(served, serves, "{name}");
            assert_eq!(budgets(&seat), sent, "{name}");
            assert_nothing_known(&router, &meta, name);
        }
    }

    /// The captured limit refusal, spelled for the limit `body` sent.
    fn above(body: &serde_json::Value, limit: u32) -> Option<Error> {
        let sent = limit_of(body)?;
        (sent > u64::from(limit)).then(|| {
            anthropic_rejection(&format!(
                "max_tokens: {sent} > {limit}, which is the maximum allowed number of output \
                 tokens for claude-haiku-5-5"
            ))
        })
    }

    /// A lowered output limit and a raised budget in one request, in either
    /// order. The pair is sent only while the budget stays below the limit:
    /// routectl never lowers the limit onto a budget it raised itself, and
    /// never raises a budget past a limit it lowered. A budget that is the
    /// client's own is the provider's to judge.
    #[tokio::test]
    async fn a_lowered_limit_and_a_raised_budget_never_cross() {
        type Pair = (u64, u32);
        const SENT: u64 = CLIENT_LIMIT as u64;
        let rows: [(&str, u32, Respond, bool, &[Pair]); 8] = [
            (
                "budget first, room left",
                200,
                |body, _| below(body, 1024).or_else(|| above(body, 2_000)),
                true,
                &[(SENT, 200), (SENT, 1024), (2_000, 1024)],
            ),
            (
                "budget first, limit equal to it",
                200,
                |body, _| below(body, 1024).or_else(|| above(body, 1024)),
                false,
                &[(SENT, 200), (SENT, 1024)],
            ),
            (
                "budget first, limit below it",
                200,
                |body, _| below(body, 1024).or_else(|| above(body, 1_000)),
                false,
                &[(SENT, 200), (SENT, 1024)],
            ),
            (
                "high budget first, limit equal to it",
                200,
                |body, _| below(body, 6_000).or_else(|| above(body, 6_000)),
                false,
                &[(SENT, 200), (SENT, 6_000)],
            ),
            (
                "high budget first, limit below it",
                200,
                |body, _| below(body, 6_000).or_else(|| above(body, 5_999)),
                false,
                &[(SENT, 200), (SENT, 6_000)],
            ),
            (
                "limit first, room left",
                200,
                |body, _| above(body, 2_000).or_else(|| below(body, 1024)),
                true,
                &[(SENT, 200), (2_000, 200), (2_000, 1024)],
            ),
            (
                "limit first, no room",
                200,
                |body, _| above(body, 1_000).or_else(|| below(body, 1024)),
                false,
                &[(SENT, 200), (1_000, 200)],
            ),
            (
                "the client's own budget",
                4_000,
                |body, _| above(body, 2_000),
                true,
                &[(SENT, 4_000), (2_000, 4_000)],
            ),
        ];
        for (name, budget, respond, serves, sent) in rows {
            for surface in [Surface::Whole, Surface::Stream] {
                let (seat, router) = messages_router(respond);

                let (served, meta) = send(&router, surface, budget_req(budget)).await;

                assert_eq!(served, serves, "{name} {surface:?}");
                let pairs: Vec<Pair> = seat
                    .bodies()
                    .iter()
                    .map(|body| {
                        let budget = budget_of(body).as_u64().expect("a budget");
                        let limit = limit_of(body).expect("a limit");
                        (limit, u32::try_from(budget).expect("u32"))
                    })
                    .collect();
                assert_eq!(pairs, sent, "{name} {surface:?}");
                assert_nothing_known(&router, &meta, name);
            }
        }
    }

    /// The budget a rewrite to enabled thinking writes is raised like the
    /// client's, and only the rewrite is learned.
    #[tokio::test]
    async fn a_budget_a_thinking_type_repair_wrote_is_raised_beside_it() {
        let (seat, router) = messages_router(|body, _| {
            if thinking_type(body) == Some("adaptive") {
                return Some(anthropic_rejection(
                    "adaptive thinking is not supported on this model",
                ));
            }
            below(body, 2048)
        });
        let req = effort_req("low", Some(json!({"type": "adaptive"})));

        let (served, meta) = send(&router, Surface::Whole, req).await;

        assert!(served);
        assert_eq!(budgets(&seat), [json!(null), json!(1024), json!(2048)]);
        assert_eq!(
            succeeded(&meta),
            [
                ("thinking.type.adaptive", true, true),
                (BUDGET_PATH, true, false),
            ]
        );
        assert_eq!(router.wire_check_snapshot().loss, []);
    }

    /// Enabled thinking refused after a raise becomes adaptive, which takes no
    /// budget; that refusal proves the raise and leaves nothing undeclared.
    #[tokio::test]
    async fn a_thinking_type_refused_after_a_raise_drops_the_budget() {
        let (seat, router) = messages_router(|body, _| {
            below(body, MINIMUM).or_else(|| {
                (thinking_type(body) == Some("enabled")).then(|| {
                    anthropic_rejection(
                        "\"thinking.type.enabled\" is not supported for this model. Use \
                         \"thinking.type.adaptive\" and \"output_config.effort\" to control \
                         thinking behavior.",
                    )
                })
            })
        });

        let (served, meta) = send(&router, Surface::Whole, budget_req(200)).await;

        assert!(served);
        assert_eq!(budgets(&seat), [json!(200), json!(1024), json!(null)]);
        assert_eq!(
            succeeded(&meta),
            [
                (BUDGET_PATH, true, false),
                ("thinking.type.enabled", true, true),
            ]
        );
        assert_eq!(router.wire_check_snapshot().loss, []);
    }

    #[tokio::test]
    async fn the_fallback_gets_the_clients_own_budget_after_a_raise() {
        let first = ChainSeat::new(Egress::Anthropic, |body, _| {
            below(body, MINIMUM).or_else(|| Some(unavailable()))
        });
        let second = ChainSeat::new(Egress::Anthropic, |_, _| None);
        let router = chain_router(
            &[(ANTHROPIC_API_TOML, &first), (ANTHROPIC_API_TOML, &second)],
            ONE_ATTEMPT,
        );

        let (served, meta) = send(&router, Surface::Whole, budget_req(200)).await;

        assert!(served);
        assert_eq!(budgets(&first), [200, 1024]);
        assert_eq!(budgets(&second), [200]);
        assert_eq!(succeeded(&meta), [(BUDGET_PATH, false, false)]);
    }

    /// A minimum with no room below the output limit is the provider's refusal
    /// as it stands: the client gets its status and message after one call, and
    /// a fallback on another endpoint gets the client's own budget and limit. A
    /// token count takes no fallback after a refusal.
    #[tokio::test]
    async fn a_minimum_with_no_room_leaves_the_refusal_and_the_fallback_untouched() {
        const LIMIT: u32 = 16_000;
        const OTHER_ENDPOINT: &str = "format = \"anthropic-messages\"\n\
            base_url = \"https://other.example.test\"\n\
            credential = \"literal:k\"\nauth = \"x-api-key\"\n";
        async fn failure_of(router: &Router, surface: Surface, req: ChatRequest) -> Option<Error> {
            match surface {
                Surface::Whole => {
                    let done = router
                        .complete_with_options(req, RouterOptions::new())
                        .await;
                    done.result.err()
                }
                Surface::Stream => {
                    let opened = router.stream_with_options(req, RouterOptions::new()).await;
                    opened.result.err()
                }
                Surface::Count => router.count_tokens_with_meta(req).await.result.err(),
            }
        }
        let rows: [(&str, u32, Respond); 2] = [
            ("at the limit", LIMIT, |b, _| below(b, 16_000)),
            ("above the limit", LIMIT + 1, |b, _| below(b, 16_001)),
        ];
        for (name, minimum, respond) in rows {
            for surface in SURFACES {
                let name = format!("{name} {surface:?}");
                let req = thinking_client(Some(LIMIT), enabled(json!(200)));

                let (alone, router) = messages_router(respond);
                let refused = failure_of(&router, surface, req.clone()).await;

                let refused = refused.unwrap_or_else(|| panic!("{name}: refused"));
                let facts = crate::router::class_observe::upstream_facts(&refused);
                assert_eq!(facts.status, Some(400), "{name}");
                assert_eq!(
                    refused.parsed_body().and_then(|body| body.error_message()),
                    Some(message(minimum).as_str()),
                    "{name}: the provider's own message"
                );
                assert_eq!(alone.calls(), 1, "{name}");

                let first = ChainSeat::new(Egress::Anthropic, respond);
                let second = ChainSeat::new(Egress::Anthropic, |_, _| None);
                let router = chain_router(
                    &[(ANTHROPIC_API_TOML, &first), (OTHER_ENDPOINT, &second)],
                    ONE_ATTEMPT,
                );
                let (served, meta) = send(&router, surface, req).await;

                assert_eq!(first.calls(), 1, "{name}");
                if matches!(surface, Surface::Count) {
                    assert!(!served, "{name}");
                    assert_eq!(second.calls(), 0, "{name}");
                } else {
                    assert!(served, "{name}: the fallback serves");
                    assert_eq!(budgets(&second), [200], "{name}");
                    let limit = limit_of(&second.bodies()[0]);
                    assert_eq!(limit, Some(LIMIT.into()), "{name}");
                }
                assert!(meta.field_repairs.is_empty(), "{name}");
                assert_nothing_known(&router, &meta, &name);
            }
        }
    }

    // -------------------------------------------------------------------
    // What a budget does not change before a refusal
    // -------------------------------------------------------------------

    /// A request with a budget orders its chain and is planned as one without:
    /// the budget is no routing key, and pre-flight never considers it.
    #[tokio::test]
    async fn a_budget_adds_no_routing_key_and_no_pre_flight_record() {
        let mut without = budget_req(200);
        without.routectl_internal.anthropic_thinking = native_thinking(json!({"type": "enabled"}));
        let table = crate::router::FieldRepairTable::default();
        let keys = |req| super::super::super::request_feature_keys(table, req);
        assert_eq!(keys(&budget_req(200)), keys(&without));

        for lane in lanes() {
            let seat = ChainSeat::new(lane.egress, |_, _| None);
            let router = lane_router(&lane, &seat);

            let (served, meta) = send(&router, Surface::Whole, budget_req(200)).await;

            assert!(served, "{}", lane.name);
            assert!(!meta.field_preflight.is_empty(), "{}: premise", lane.name);
            assert!(
                meta.field_preflight
                    .iter()
                    .all(|record| record.field_path != Some(BUDGET_PATH)),
                "{}",
                lane.name
            );
        }
    }

    include!("field_repair_written_budget_tests.rs");
}
