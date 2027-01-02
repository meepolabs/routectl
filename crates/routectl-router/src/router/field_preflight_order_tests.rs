// Which target of a chain serves a request that carries a field the first
// target refused: the first target, when pre-flight repairs the request before
// sending, and the next one when it does not. Every assertion reads the bodies
// each target was sent.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing the chain seat and readers.

mod order {
    use super::*;

    use crate::learned_capability::NegativeEvidence;
    use crate::router::field_repair::{FieldRepairRow, FieldTransform, grounded_table};
    use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};

    const ANTHROPIC_LANE: &str = "p0#upstream";
    const CHAT_LANE: &str = "p0#acme-chat-1";
    const CEILING: u32 = 8192;
    const ONE_CALL: &str = "parallel_tool_calls";
    const EFFORT_NONE: &str = "output_config.effort.none";

    /// Whether `row`'s key can order a chain: one confined to some egresses never
    /// does.
    fn orders_a_chain(row: &FieldRepairRow) -> bool {
        ![ONE_CALL, EFFORT_NONE, "searchResult"].contains(&row.path)
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Surface {
        Whole,
        Stream,
        Count,
    }

    const SURFACES: [Surface; 3] = [Surface::Whole, Surface::Stream, Surface::Count];

    fn accept(_: &serde_json::Value, _: usize) -> Option<Error> {
        None
    }

    fn down(_: &serde_json::Value, _: usize) -> Option<Error> {
        Some(unavailable())
    }

    const fn direct_toml(egress: Egress) -> &'static str {
        match egress {
            Egress::Anthropic => ANTHROPIC_API_TOML,
            _ => OPENAI_COMPAT_TOML,
        }
    }

    /// A first target `a` and a second target `b` on the same kind of lane.
    struct Pair {
        a: Arc<ChainSeat>,
        b: Arc<ChainSeat>,
        router: Router,
        lane: &'static str,
    }

    impl Pair {
        fn new(egress: Egress, a: Respond) -> Self {
            Self::on(egress, a, "")
        }

        /// `extra` is added to the first target's provider entry.
        fn on(egress: Egress, a: Respond, extra: &str) -> Self {
            Self::with_first(egress, a, &format!("{}{extra}", direct_toml(egress)))
        }

        /// `first` is the first target's whole provider entry.
        fn with_first(egress: Egress, a: Respond, first: &str) -> Self {
            let lane = match egress {
                Egress::Anthropic => ANTHROPIC_LANE,
                _ => CHAT_LANE,
            };
            let a = ChainSeat::new(egress, a);
            let b = ChainSeat::new(egress, accept);
            let router = chain_router(&[(first, &a), (direct_toml(egress), &b)], ONE_ATTEMPT);
            Self { a, b, router, lane }
        }

        fn verdict_key(&self, path: &str) -> crate::field_verdict::FieldVerdictKey {
            crate::field_verdict::FieldVerdictKey::from_capability_key(
                crate::state_key::StateKey::parse(self.lane).expect("a lane"),
                key(path),
                self.router
                    .provider_kind_for_state_key(self.lane)
                    .to_string(),
            )
        }

        /// Hold an acting refusal of `path` on the first target, repaired with
        /// `value`, backed by `confirmations` durable confirmations.
        fn refuse(&self, path: &str, value: Option<VerdictValue>, confirmations: u32) {
            crate::plant_acting_field_verdict_for_tests(
                &self.router,
                self.lane,
                path,
                confirmations,
            );
            let key = self.verdict_key(path);
            let incarnation = self
                .router
                .learned_registry()
                .resident_incarnation_for_tests(
                    self.lane,
                    key.capability_key(),
                    key.provider_kind(),
                );
            self.router
                .field_verdicts()
                .seed_value_from_rebuild(&key, incarnation, value);
        }

        async fn send(
            &self,
            surface: Surface,
            req: ChatRequest,
        ) -> (bool, crate::router::DispatchMeta) {
            match surface {
                Surface::Whole => {
                    let done = self
                        .router
                        .complete_with_options(req, RouterOptions::new())
                        .await;
                    (done.result.is_ok(), done.meta)
                }
                Surface::Stream => {
                    let done = self
                        .router
                        .stream_with_options(req, RouterOptions::new())
                        .await;
                    let served = match done.result {
                        Ok(chunks) => chunks.collect::<Vec<_>>().await.iter().all(Result::is_ok),
                        Err(_) => false,
                    };
                    (served, done.meta)
                }
                Surface::Count => {
                    let done = self.router.count_tokens_with_meta(req).await;
                    (done.result.is_ok(), done.meta)
                }
            }
        }

        /// Send one request that must be served, and return what each target
        /// was sent for it.
        async fn bodies_of(
            &self,
            surface: Surface,
            req: ChatRequest,
        ) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
            let (a, b) = (self.a.calls(), self.b.calls());
            let (served, _) = self.send(surface, req).await;
            assert!(served, "the request is served");
            (self.a.bodies().split_off(a), self.b.bodies().split_off(b))
        }
    }

    fn adaptive_at(effort: &str) -> ChatRequest {
        effort_req(effort, Some(json!({"type": "adaptive"})))
    }

    /// The Anthropic client's `adaptive_at("medium")` with a temperature.
    fn warm_req() -> ChatRequest {
        let mut req = adaptive_at("medium");
        req.temperature = Some(1.0);
        req
    }

    fn egress_of(row: &FieldRepairRow) -> Egress {
        match row.transform {
            FieldTransform::Drop if row.path != REJECTED_PATH => Egress::OpenAiCompat,
            _ => Egress::Anthropic,
        }
    }

    /// The rows that can order a chain, each with a first target's provider
    /// entry that repairs it: every row on its direct entry, and one row of
    /// each format on a Bedrock Mantle entry.
    fn ordering_rows() -> Vec<(&'static str, &'static FieldRepairRow, String)> {
        let rows = || grounded_table().iter().filter(|row| orders_a_chain(row));
        let direct = rows().map(|row| ("direct", row, direct_toml(egress_of(row)).to_string()));
        #[cfg(feature = "bedrock")]
        let direct = direct.chain(
            [
                ("max_tokens", "anthropic-messages"),
                ("top_p", "openai-chat"),
            ]
            .map(|(path, format)| {
                let row = rows().find(|row| row.path == path).expect("a table row");
                (
                    "Mantle",
                    row,
                    format!(
                        "format = \"{format}\"\n\
                         cloud = {{ name = \"aws\", region = \"us-west-2\" }}\n\
                         credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n"
                    ),
                )
            }),
        );
        direct.collect()
    }

    /// A request whose body carries what `row` names.
    fn req_carrying(row: &FieldRepairRow) -> ChatRequest {
        if let Some(level) = row.path.strip_prefix("output_config.effort.") {
            return adaptive_at(level);
        }
        match row.path {
            "thinking.enabled.display" => {
                let mut req = adaptive_at("medium");
                req.routectl_internal.anthropic_thinking_display = Some("summarized".into());
                req
            }
            "thinking.type.disabled" => disabled_req(None),
            "thinking.type.adaptive" => adaptive_at("medium"),
            "thinking.type.enabled" => effort_req(
                "medium",
                Some(json!({"type": "enabled", "budget_tokens": 2048})),
            ),
            "max_tokens" => {
                let mut req = adaptive_at("medium");
                req.max_tokens = Some(64_000);
                req
            }
            sampling => compat_req(&[sampling]),
        }
    }

    /// A value `row`'s repair writes, or none for a drop.
    fn repair_value(row: &FieldRepairRow) -> Option<VerdictValue> {
        match row.transform {
            FieldTransform::Drop | FieldTransform::Raise => None,
            FieldTransform::Rewrite { accepted } => Some(VerdictValue::Shape(accepted[0])),
            FieldTransform::Ceiling => Some(VerdictValue::Ceiling(CEILING)),
            FieldTransform::RankedRewrite { rank } => rank
                .iter()
                .copied()
                .find(|level| !row.path.ends_with(&format!(".{level}")))
                .map(VerdictValue::Shape),
        }
    }

    /// Whether `body` carries what the row at `path` names.
    fn carries(path: &str, body: &serde_json::Value) -> bool {
        if let Some(level) = path.strip_prefix("output_config.effort.") {
            return sent_effort(body) == Some(level);
        }
        if let Some(kind) = path.strip_prefix("thinking.type.") {
            return thinking_type(body) == Some(kind);
        }
        match path {
            "thinking.enabled.display" => body["thinking"].get("display").is_some(),
            "max_tokens" => sent_max_tokens(body) > Some(u64::from(CEILING)),
            field => body.get(field).is_some(),
        }
    }

    /// Every row of the closed table whose key can order a chain: a refusal
    /// pre-flight answers keeps the first target, which gets the request
    /// repaired; the same refusal without a durable confirmation is not acted
    /// on before sending, and the second target gets the request as sent.
    ///
    /// Mutation checks: never keep a target in
    /// `Router::preflight_answers_every_refusal` -> red on every confirmed
    /// row; always keep it -> red on every unconfirmed one.
    #[tokio::test]
    async fn a_refusal_preflight_repairs_keeps_the_first_target_for_every_table_row() {
        for (entry, row, first) in ordering_rows() {
            for surface in SURFACES {
                let egress = egress_of(row);
                if surface == Surface::Count && matches!(egress, Egress::OpenAiCompat) {
                    continue;
                }
                for (confirmations, kept) in [(1, true), (0, false)] {
                    // Arrange
                    let name = format!("{} {entry} {surface:?} confirmed={kept}", row.path);
                    let pair = Pair::with_first(egress, accept, &first);
                    pair.refuse(row.path, repair_value(row), confirmations);

                    // Act
                    let (a, b) = pair.bodies_of(surface, req_carrying(row)).await;

                    // Assert
                    let (served, idle) = if kept { (&a, &b) } else { (&b, &a) };
                    assert_eq!((served.len(), idle.len()), (1, 0), "{name}: calls");
                    assert_eq!(carries(row.path, &served[0]), !kept, "{name}: {served:?}");
                }
            }
        }
    }

    /// Every reason pre-flight has to leave the request alone leaves the
    /// target behind the next one, which gets the client's request.
    #[tokio::test]
    async fn a_refusal_preflight_leaves_alone_still_moves_the_request_to_the_next_target() {
        type Arrange = fn(&mut Pair);
        let local =
            ANTHROPIC_API_TOML.replace("https://api.anthropic.com", "http://127.0.0.1:9/v1");
        let forwarded = ANTHROPIC_API_TOML
            .replace("literal:k", "forwarded")
            .replace("x-api-key", "bearer");
        // (name, the first target's provider entry, arrange)
        let cases: [(&str, &str, Arrange); 7] = [
            ("writes not durable", ANTHROPIC_API_TOML, |pair| {
                pair.refuse("temperature", None, 1);
                pair.router.capability_health = None;
            }),
            ("suspended after a disproof", ANTHROPIC_API_TOML, |pair| {
                pair.refuse("temperature", None, 1);
                let key = pair.verdict_key("temperature");
                let canaries = pair.router.field_verdicts().canaries();
                let incarnation = canaries.snapshot(&key).expect("planted").incarnation;
                canaries
                    .claim_due_canary(&key, incarnation)
                    .expect("claimable")
                    .settle(crate::field_canary::CanaryOutcome::Regressed);
            }),
            ("no stored limit", ANTHROPIC_API_TOML, |pair| {
                pair.refuse("max_tokens", None, 1);
            }),
            ("a limit below the floor", ANTHROPIC_API_TOML, |pair| {
                pair.refuse("max_tokens", Some(VerdictValue::Ceiling(1000)), 1);
            }),
            ("one repaired, one not", ANTHROPIC_API_TOML, |pair| {
                pair.refuse("temperature", None, 1);
                pair.refuse("max_tokens", Some(VerdictValue::Ceiling(CEILING)), 0);
            }),
            ("a target on this machine", &local, |pair| {
                pair.refuse("temperature", None, 1);
            }),
            (
                "a target using the client's credential",
                &forwarded,
                |pair| {
                    pair.refuse("temperature", None, 1);
                },
            ),
        ];
        for (name, first, arrange) in cases {
            for surface in SURFACES {
                // Arrange
                let mut pair = Pair::with_first(Egress::Anthropic, accept, first);
                arrange(&mut pair);
                let mut req = warm_req();
                req.max_tokens = Some(64_000);
                req.routectl_internal.forwarded_bearer =
                    Some(routectl_core::schema::ForwardedBearer::new("t".into()));

                // Act
                let (a, b) = pair.bodies_of(surface, req).await;

                // Assert
                assert_eq!((a.len(), b.len()), (0, 1), "{name} {surface:?}");
                assert_eq!(sent_max_tokens(&b[0]), Some(64_000), "{name} {surface:?}");
            }
        }
    }

    /// A content rewrite is never applied before sending, whatever its
    /// confirmations, so its refusal still orders the chain.
    #[tokio::test]
    async fn a_refused_field_whose_repair_is_dormant_still_moves_the_request() {
        use crate::router::field_repair::{TEST_PREFIX_IMPACTING_PATH, TEST_PREFIX_SENTINEL};
        for confirmations in [1, 2] {
            let pair = Pair::new(Egress::Anthropic, accept);
            pair.refuse(TEST_PREFIX_IMPACTING_PATH, None, confirmations);
            let mut req = adaptive_at("medium");
            req.system = Some(routectl_core::SystemContent::Text(
                TEST_PREFIX_SENTINEL.into(),
            ));

            let (a, b) = pair.bodies_of(Surface::Whole, req).await;

            assert_eq!((a.len(), b.len()), (0, 1), "{confirmations}");
        }
    }

    /// The first target keeps its place only when what pre-flight writes is
    /// not itself refused there.
    ///
    /// Mutation check: skip the read of the repaired request in
    /// `Router::preflight_answers_every_refusal` -> red on every row with no
    /// effort.
    #[tokio::test]
    async fn a_repair_that_ends_on_a_refused_value_does_not_keep_the_target() {
        type Held = (&'static str, &'static str, u32);
        // (name, request, held refusals, the effort the first target gets)
        let cases: Vec<(&str, ChatRequest, Vec<Held>, Option<&str>)> = vec![
            (
                "a chain to an accepted level",
                adaptive_at("xhigh"),
                vec![(XHIGH_PATH, "high", 1), (HIGH_PATH, "medium", 1)],
                Some("medium"),
            ),
            (
                "a chain that stops on a refused level",
                adaptive_at("xhigh"),
                vec![(XHIGH_PATH, "high", 1), (HIGH_PATH, "medium", 0)],
                None,
            ),
            (
                "two levels naming each other",
                adaptive_at("xhigh"),
                vec![(XHIGH_PATH, "high", 1), (HIGH_PATH, "xhigh", 1)],
                None,
            ),
            (
                "a thinking type with an accepted companion effort",
                disabled_req(None),
                vec![(THINKING_DISABLED_PATH, "thinking.type.adaptive", 1)],
                Some("low"),
            ),
            (
                "a thinking type with a refused companion effort",
                disabled_req(None),
                vec![
                    (THINKING_DISABLED_PATH, "thinking.type.adaptive", 1),
                    (LOW_PATH, "medium", 1),
                ],
                None,
            ),
            (
                "a thinking type rewritten to a refused one",
                disabled_req(None),
                vec![
                    (THINKING_DISABLED_PATH, "thinking.type.adaptive", 1),
                    ("thinking.type.adaptive", "thinking.type.enabled", 1),
                ],
                None,
            ),
        ];
        for (name, req, held, effort) in cases {
            for surface in SURFACES {
                // Arrange
                let pair = Pair::new(Egress::Anthropic, accept);
                for (path, value, confirmations) in &held {
                    pair.refuse(path, Some(VerdictValue::Shape(value)), *confirmations);
                }

                // Act
                let (a, b) = pair.bodies_of(surface, req.clone()).await;

                // Assert
                let expected = if effort.is_some() { (1, 0) } else { (0, 1) };
                assert_eq!((a.len(), b.len()), expected, "{name} {surface:?}");
                if effort.is_some() {
                    assert_eq!(sent_effort(&a[0]), effort, "{name} {surface:?}");
                }
            }
        }
    }

    /// A lapsed refusal of what the repair writes is not a known refusal: the
    /// first target is tried again with it.
    #[tokio::test]
    async fn a_repair_onto_a_lapsed_refusal_keeps_the_target() {
        let pair = Pair::new(Egress::Anthropic, accept);
        pair.refuse(XHIGH_PATH, Some(VerdictValue::Shape("high")), 1);
        pair.refuse(HIGH_PATH, Some(VerdictValue::Shape("medium")), 1);
        assert!(pair.router.learned_registry().expire_keyed(
            pair.lane,
            &key(HIGH_PATH),
            ANTHROPIC_API_KIND,
            std::time::Instant::now(),
        ));

        let (a, b) = pair.bodies_of(Surface::Whole, adaptive_at("xhigh")).await;

        assert_eq!((a.len(), b.len()), (1, 0));
        assert_eq!(sent_effort(&a[0]), Some("high"));
    }

    /// Operator settings of the first target take part in what it would be
    /// sent, so they take part in the decision.
    #[tokio::test]
    async fn the_first_targets_own_overlays_decide_with_the_clients_request() {
        const EFFORT_XHIGH: &str = "payload_extras = { output_config = { effort = \"xhigh\" } }\n";
        const EFFORT_MAX: &str = "payload_extras = { output_config = { effort = \"max\" } }\n";
        let without_limit = || {
            let mut req = warm_req();
            req.max_tokens = None;
            req
        };
        let mut xhigh_and_warm = adaptive_at("xhigh");
        xhigh_and_warm.temperature = Some(1.0);
        let level = |level| Some(VerdictValue::Shape(level));
        let limit = Some(VerdictValue::Ceiling(CEILING));
        type Held = (&'static str, Option<VerdictValue>, u32);
        type Sent = Option<(&'static str, u64)>;
        // (name, extras, request, held refusals, effort and limit sent to A)
        let cases: Vec<(&str, &str, ChatRequest, Vec<Held>, Sent)> = vec![
            (
                "an added level that is repaired",
                EFFORT_XHIGH,
                warm_req(),
                vec![("temperature", None, 1), (XHIGH_PATH, level("high"), 1)],
                Some(("high", 4096)),
            ),
            (
                "an added level that is refused and not repaired",
                EFFORT_XHIGH,
                warm_req(),
                vec![("temperature", None, 1), (XHIGH_PATH, level("high"), 0)],
                None,
            ),
            (
                "the client's refused level replaced by another",
                EFFORT_MAX,
                xhigh_and_warm,
                vec![("temperature", None, 1), (XHIGH_PATH, level("high"), 0)],
                Some(("max", 4096)),
            ),
            (
                "a filled limit that is lowered",
                "",
                without_limit(),
                vec![("temperature", None, 1), ("max_tokens", limit, 1)],
                Some(("medium", u64::from(CEILING))),
            ),
            (
                "a filled limit that is refused and not lowered",
                "",
                without_limit(),
                vec![("temperature", None, 1), ("max_tokens", limit, 0)],
                None,
            ),
        ];
        for (name, extras, req, held, sent) in cases {
            for surface in SURFACES {
                // Arrange
                let pair = Pair::on(Egress::Anthropic, accept, extras);
                for (path, value, confirmations) in &held {
                    pair.refuse(path, *value, *confirmations);
                }

                // Act
                let (a, b) = pair.bodies_of(surface, req.clone()).await;

                // Assert
                let expected = if sent.is_some() { (1, 0) } else { (0, 1) };
                assert_eq!((a.len(), b.len()), expected, "{name} {surface:?}");
                if let Some((effort, limit)) = sent {
                    assert_eq!(sent_effort(&a[0]), Some(effort), "{name} {surface:?}");
                    assert_eq!(sent_max_tokens(&a[0]), Some(limit), "{name} {surface:?}");
                    assert_eq!(a[0].get("temperature"), None, "{name} {surface:?}");
                }
            }
        }
    }

    /// An operator effort a Chat body leaves out, itself refused there, says
    /// nothing about an unrelated field dropped before sending.
    ///
    /// Mutation check: answer the merged extras effort for a Chat egress in
    /// `egress_effort` -> red.
    #[tokio::test]
    async fn an_operator_effort_left_out_does_not_cost_another_repair_its_place() {
        let pair = Pair::on(
            Egress::OpenAiCompat,
            accept,
            "payload_extras = { output_config = { effort = \"high\" } }\n",
        );
        pair.refuse("temperature", None, 1);
        pair.refuse(HIGH_PATH, Some(VerdictValue::Shape("medium")), 0);

        let (a, b) = pair
            .bodies_of(Surface::Whole, compat_req(&["temperature"]))
            .await;

        assert_eq!((a.len(), b.len()), (1, 0));
        assert_eq!(a[0].get("temperature"), None);
    }

    /// A learned refusal of something the request depends on still moves it,
    /// beside a field the first target would have been sent without.
    #[tokio::test]
    async fn a_refused_needed_feature_still_moves_a_repairable_request() {
        use crate::feature_keys::FORCED_TOOL_CHOICE;
        use routectl_core::capability::{COMPUTER_USE, STRUCTURED_OUTPUT, WEB_SEARCH};
        let tool = |value| {
            let mut req = warm_req();
            req.tools = Some(vec![
                serde_json::from_value(value).expect("a tool definition"),
            ]);
            req
        };
        let mut forced = tool(json!({"name": "lookup", "input_schema": {"type": "object"}}));
        forced.tool_choice = Some(json!({"type": "tool", "name": "lookup"}));
        let mut structured = warm_req();
        structured.response_format = Some(json!({"type": "json_schema", "json_schema": {
            "name": "out", "strict": true,
            "schema": {"type": "object", "properties": {}, "additionalProperties": false},
        }}));
        let cases = [
            (
                WEB_SEARCH,
                tool(json!({"type": "web_search_20250305", "name": "web_search"})),
            ),
            (
                COMPUTER_USE,
                tool(
                    json!({"type": "computer_20250124", "name": "computer", "display_width_px": 1, "display_height_px": 1}),
                ),
            ),
            (STRUCTURED_OUTPUT, structured),
            (FORCED_TOOL_CHOICE, forced),
        ];
        for (feature, req) in cases {
            for needed_refused in [false, true] {
                // Arrange
                let pair = Pair::new(Egress::Anthropic, accept);
                pair.refuse("temperature", None, 1);
                if needed_refused {
                    plant_feature(&pair, feature);
                }

                // Act
                let (a, b) = pair.bodies_of(Surface::Whole, req.clone()).await;

                // Assert
                let expected = if needed_refused { (0, 1) } else { (1, 0) };
                assert_eq!((a.len(), b.len()), expected, "{feature} {needed_refused}");
            }
        }
    }

    fn plant_feature(pair: &Pair, feature: &str) {
        pair.router.learned_registry().observe_any_key_for_tests(
            crate::learned_capability::LearnKey {
                state_key: pair.lane,
                feature_key_raw: feature,
                provider_kind: ANTHROPIC_API_KIND,
            },
            NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            std::time::Instant::now(),
        );
    }

    /// A capability stripped in place and a field dropped before sending
    /// compose on the first target.
    #[tokio::test]
    async fn a_stripped_capability_and_a_dropped_field_both_leave_the_first_targets_body() {
        let pair = Pair::new(Egress::Anthropic, accept);
        pair.refuse("temperature", None, 1);
        plant_feature(&pair, "advisor");
        let mut req = warm_req();
        req.tools = Some(vec![
            serde_json::from_value(json!({"type": "advisor_20260301", "name": "advisor"}))
                .expect("a tool definition"),
        ]);

        let (a, b) = pair.bodies_of(Surface::Whole, req).await;

        assert_eq!((a.len(), b.len()), (1, 0));
        assert_eq!(a[0].get("temperature"), None);
        assert_eq!(a[0].get("tools"), None);
    }

    /// When the first target fails for another reason, the second is sent the
    /// client's own request, not the repaired one.
    #[tokio::test]
    async fn a_failed_first_target_hands_the_clients_original_request_to_the_next() {
        for row in grounded_table().iter().filter(|row| orders_a_chain(row)) {
            for surface in [Surface::Whole, Surface::Stream] {
                // Arrange
                let name = format!("{} {surface:?}", row.path);
                let pair = Pair::new(egress_of(row), down);
                pair.refuse(row.path, repair_value(row), 1);

                // Act
                let (a, b) = pair.bodies_of(surface, req_carrying(row)).await;

                // Assert
                assert_eq!((a.len(), b.len()), (1, 1), "{name}");
                assert!(!carries(row.path, &a[0]), "{name}: {a:?}");
                assert!(carries(row.path, &b[0]), "{name}: {b:?}");
            }
        }
    }

    /// Asking where a request goes changes nothing: no re-verification
    /// interval advances or is claimed, no exposure opens, nothing is counted.
    ///
    /// Mutation check: plan with `plan_field_preflight` in place of
    /// `preview_field_preflight` -> red.
    #[test]
    fn deciding_the_order_leaves_the_verdicts_books_untouched() {
        let pair = Pair::new(Egress::OpenAiCompat, accept);
        pair.refuse("temperature", None, 1);
        let key = pair.verdict_key("temperature");
        let canaries = pair.router.field_verdicts().canaries();
        let incarnation = canaries.snapshot(&key).expect("planted").incarnation;
        for due in [false, true] {
            if due {
                canaries.mark_due(&key, incarnation);
            }
            let before = format!("{:?}", canaries.snapshot(&key));

            let (chain, admissions) = pair
                .router
                .dispatch_chain_for_request(
                    &compat_req(&["temperature"]),
                    crate::router::class_observe::DispatchSurface::Complete,
                )
                .expect("the chain resolves");

            assert_eq!(chain[0].nickname.as_deref(), Some("m0"), "due={due}");
            assert!(admissions.is_empty(), "due={due}");
            assert_eq!(format!("{:?}", canaries.snapshot(&key)), before);
        }
        assert_eq!(pair.router.field_repair_counters().preflight_actions, 0);
        assert_eq!(pair.router.metrics.probe_attempts_total(), 0);
    }

    fn refuse_temperature(body: &serde_json::Value, _: usize) -> Option<Error> {
        refuse_first_of(&["temperature"], body)
    }

    /// Writes read as durable once, and as not durable from then on.
    struct DurableForOneRead(std::sync::atomic::AtomicBool);

    impl crate::router::CapabilityPersistenceHealth for DurableForOneRead {
        fn capability_writes_durable(&self) -> bool {
            self.0.swap(false, Ordering::AcqRel)
        }
    }

    /// When writes stop being durable after the order was decided and before
    /// the repair is planned, the first target is sent the refused field,
    /// refuses it once and serves the repaired retry. The next request is
    /// ordered by the new state.
    ///
    /// The order decision takes the one durable read: any other reader would
    /// leave it none, and the second target would be called first.
    ///
    /// Mutation check: refuse the `Acting` admission in
    /// `Router::plan_field_carry` -> red.
    #[tokio::test]
    async fn writes_failing_after_the_order_is_decided_cost_one_refusal_on_the_first_target() {
        for surface in [Surface::Whole, Surface::Stream] {
            // Arrange
            let mut pair = Pair::new(Egress::OpenAiCompat, refuse_temperature);
            pair.refuse("temperature", None, 1);
            pair.router = pair
                .router
                .with_capability_persistence_health(Arc::new(DurableForOneRead(true.into())));

            // Act
            let (served, meta) = pair.send(surface, compat_req(&["temperature"])).await;
            let crossing = (pair.a.bodies(), pair.b.calls());
            let (next_a, next_b) = pair.bodies_of(surface, compat_req(&["temperature"])).await;

            // Assert
            assert!(served, "{surface:?}");
            let (a, b_calls) = crossing;
            let carried: Vec<bool> = a.iter().map(|body| carries("temperature", body)).collect();
            assert_eq!(
                carried,
                [true, false],
                "{surface:?}: refused once, repaired"
            );
            assert_eq!(b_calls, 0, "{surface:?}");
            assert_eq!(meta.served_provider.as_deref(), Some("p0"), "{surface:?}");
            assert_eq!((next_a.len(), next_b.len()), (0, 1), "{surface:?}: next");
            assert!(carries("temperature", &next_b[0]), "{surface:?}: next");
        }
    }

    /// Refuse `temperature` on the first call only.
    fn refuse_temperature_once(body: &serde_json::Value, position: usize) -> Option<Error> {
        (position == 0)
            .then(|| refuse_first_of(&["temperature"], body))
            .flatten()
    }

    /// Learned from one real refusal, the setting is sent to the first target
    /// again within one re-verification interval of ordinary traffic. A
    /// refused retest changes nothing; an accepted one brings the setting back
    /// for good. The second target is never called.
    #[tokio::test]
    async fn the_first_targets_retest_runs_on_ordinary_chain_traffic() {
        let within = crate::config::CANARY_INTERVAL as usize + 1;
        for (accepted, respond) in [
            (true, refuse_temperature_once as Respond),
            (false, refuse_temperature as Respond),
        ] {
            // Arrange
            let pair = Pair::new(Egress::OpenAiCompat, respond);
            let (served, meta) = pair
                .send(Surface::Whole, compat_req(&["temperature"]))
                .await;
            assert!(served, "premise: repaired");
            assert_eq!(pair.a.calls(), 2, "premise: refused once");
            acknowledge_meta(&pair.router, &meta);

            // Act
            let mut retested = 0;
            for request in 1..=within {
                let (a, _) = pair
                    .bodies_of(Surface::Whole, compat_req(&["temperature"]))
                    .await;
                if a[0].get("temperature").is_some() {
                    retested = request;
                    break;
                }
            }
            let (next, _) = pair
                .bodies_of(Surface::Whole, compat_req(&["temperature"]))
                .await;

            // Assert
            assert!(retested > 1, "accepted={accepted}: the retest came due");
            assert_eq!(
                (next.len(), next[0].get("temperature").is_some()),
                (1, accepted),
                "accepted={accepted}",
            );
            assert_eq!(pair.b.calls(), 0, "accepted={accepted}");
            assert_eq!(
                pair.router.field_verdicts().snapshot_len(),
                usize::from(!accepted),
            );
        }
    }

    /// A lapsed refusal this request re-tests is sent as the client set it,
    /// beside a field dropped before sending, and an accepted retest clears it.
    #[tokio::test]
    async fn a_lapsed_refusal_is_retested_beside_a_dropped_field_on_the_first_target() {
        let pair = Pair::new(Egress::OpenAiCompat, accept);
        pair.refuse("temperature", None, 1);
        pair.refuse("top_p", None, 1);
        assert!(pair.router.learned_registry().expire_keyed(
            pair.lane,
            &key("top_p"),
            pair.router.provider_kind_for_state_key(pair.lane),
            std::time::Instant::now(),
        ));

        let (a, b) = pair
            .bodies_of(Surface::Whole, compat_req(&["temperature", "top_p"]))
            .await;

        assert_eq!((a.len(), b.len()), (1, 0));
        assert_eq!(a[0].get("temperature"), None);
        assert_eq!(a[0]["top_p"], json!(0.5));
        assert_eq!(pair.router.field_verdicts().snapshot_len(), 1);
    }

    /// A refusal only the free token count re-tests recovers on ordinary
    /// traffic too: serving the request on the first target queues the count,
    /// and an accepted count brings the setting back.
    #[tokio::test]
    async fn a_refusal_the_free_count_retests_recovers_on_ordinary_chain_traffic() {
        use crate::router::probe_test_support::{AckAnswer, RecordingClearAck};
        // Arrange
        let mut pair = Pair::new(Egress::Anthropic, accept);
        pair.router = pair
            .router
            .with_probe_clear_acknowledgement(RecordingClearAck::new(AckAnswer::Durable));
        pair.refuse(REJECTED_PATH, None, 1);
        let with_display = || {
            let mut req = adaptive_at("medium");
            req.routectl_internal.anthropic_thinking_display = Some("summarized".into());
            req
        };

        // Act
        let (before, _) = pair.bodies_of(Surface::Whole, with_display()).await;
        let queued = pair.router.probe_scheduler_snapshot().queued;
        pair.router.run_due_probes().await;
        let (after, _) = pair.bodies_of(Surface::Whole, with_display()).await;

        // Assert
        assert!(!carries(REJECTED_PATH, &before[0]), "{before:?}");
        assert_eq!(queued, 1);
        assert!(carries(REJECTED_PATH, &after[0]), "{after:?}");
        assert_eq!(pair.b.calls(), 0);
    }

    fn refuse_one_call(body: &serde_json::Value, _: usize) -> Option<Error> {
        body.get(ONE_CALL).is_some().then(|| {
            let body = json!({"error": {
                "message": "Unsupported parameter: 'parallel_tool_calls' is not supported with this model.",
                "type": "invalid_request_error",
                "param": ONE_CALL,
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
        })
    }

    /// A refused one-call choice never moves the request, repaired before
    /// sending or after the refusal, and each request reports the choice lost.
    #[tokio::test]
    async fn a_refused_one_call_choice_stays_on_the_first_target_and_is_reported_each_time() {
        for surface in [Surface::Whole, Surface::Stream] {
            for confirmed in [false, true] {
                // Arrange
                let name = format!("{surface:?} confirmed={confirmed}");
                let pair = Pair::new(Egress::OpenAiCompat, refuse_one_call);
                pair.refuse(ONE_CALL, None, u32::from(confirmed));
                let mut req = compat_req(&[]);
                req.tools = Some(vec![
                    serde_json::from_value(
                        json!({"name": "f", "input_schema": {"type": "object"}}),
                    )
                    .expect("a tool definition"),
                ]);
                req.provider_extras = Some(json!({ ONE_CALL: false }));

                for request in 1..=3 {
                    // Act
                    let (served, meta) = pair.send(surface, req.clone()).await;

                    // Assert
                    assert!(served, "{name}");
                    let last = pair.a.bodies().pop().expect("the first target was called");
                    assert_eq!(last.get(ONE_CALL), None, "{name}");
                    let before = meta
                        .field_preflight
                        .iter()
                        .filter(|record| record.reason == "field_preflight_lossy_drop")
                        .count();
                    let after = meta
                        .field_repairs
                        .iter()
                        .filter(|record| record.action == "field_lossy_drop_repair")
                        .count();
                    let reported = if confirmed { (1, 0) } else { (0, 1) };
                    assert_eq!((before, after), reported, "{name}: request {request}");
                    let counters = pair.router.field_repair_counters();
                    assert_eq!(
                        counters.preflight_lossy_drops + counters.repair_lossy,
                        request,
                        "{name}",
                    );
                }
                assert_eq!(pair.b.calls(), 0, "{name}");
            }
        }
    }

    include!("field_answer_agreement_tests.rs");
}
