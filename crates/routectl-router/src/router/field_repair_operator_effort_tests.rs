// An effort in the operator's `payload_extras.output_config` on a lane whose
// body does not take it: the client's own level is the one sent, so its refusal
// is repaired, learned, applied to the next request and kept across a restart,
// as without the operator's value.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

#[cfg(all(feature = "bedrock", feature = "openai-responses"))]
mod operator_effort {
    use super::*;

    use routectl_providers::openai_responses::AuthKind;

    /// Not the client's level, nor the one its refusal is repaired with.
    const OPERATOR_EFFORT: &str = "payload_extras = { output_config = { effort = \"medium\" } }\n";

    /// One lane that leaves the operator's effort out: the level the client
    /// sends, which the lane refuses, and the level that replaces it.
    struct Lane {
        name: &'static str,
        key: &'static str,
        toml: &'static str,
        egress: Egress,
        respond: Respond,
        refused: &'static str,
        repaired: &'static str,
    }

    const LANES: [Lane; 2] = [
        Lane {
            name: "responses",
            key: "p0#gpt-5.6-terra",
            toml: "format = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\n\
                   credential = \"literal:k\"\nauth = \"bearer\"\n",
            egress: Egress::OpenAiResponses(AuthKind::ApiKey),
            respond: refuse_minimal,
            refused: "minimal",
            repaired: "low",
        },
        Lane {
            name: "converse",
            key: "p0#us.anthropic.zz-effort",
            toml: "format = \"bedrock-converse\"\n\
                   cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                   credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
            egress: Egress::BedrockConverse,
            respond: refuse_bag_xhigh,
            refused: "xhigh",
            repaired: "high",
        },
    ];

    fn captured(fixture: &str, code: Option<&str>) -> Error {
        let parsed: serde_json::Value = serde_json::from_str(fixture).expect("the fixture is JSON");
        Error::upstream_full(
            "chain-seat",
            400,
            disabled_fixture_body(fixture),
            None,
            parsed["lifted_type"].as_str().map(str::to_string),
            code.map(str::to_string),
        )
    }

    fn refuse_minimal(body: &serde_json::Value, _: usize) -> Option<Error> {
        (effort_in(body) == Some("minimal")).then(|| {
            captured(
                include_str!(
                    "../../tests/fixtures/rejections/openai-responses/reasoning-effort-minimal-unsupported-codex.json"
                ),
                Some("unsupported_value"),
            )
        })
    }

    fn refuse_bag_xhigh(body: &serde_json::Value, _: usize) -> Option<Error> {
        (effort_in(body) == Some("xhigh")).then(|| {
            captured(
                include_str!(
                    "../../tests/fixtures/rejections/bedrock/effort-xhigh-unsupported-converse-sonnet-4-6.json"
                ),
                None,
            )
        })
    }

    /// The effort either body carries, where its own format puts it.
    fn effort_in(body: &serde_json::Value) -> Option<&str> {
        [
            "/reasoning/effort",
            "/additionalModelRequestFields/output_config/effort",
        ]
        .iter()
        .find_map(|at| body.pointer(at))
        .and_then(serde_json::Value::as_str)
    }

    fn efforts(seat: &ChainSeat) -> Vec<Option<String>> {
        seat.bodies()
            .iter()
            .map(|body| effort_in(body).map(str::to_string))
            .collect()
    }

    fn router_of(lane: &Lane, extras: &str, seats: &[&Arc<ChainSeat>]) -> Router {
        let toml = format!("{}{extras}", lane.toml);
        let seats: Vec<(&str, &Arc<ChainSeat>)> =
            seats.iter().map(|seat| (toml.as_str(), *seat)).collect();
        chain_router(&seats, ONE_ATTEMPT)
    }

    /// The ledger rows of what `meta` learned, for a restarted router.
    struct Ledger {
        catalog: u32,
        overlay: u64,
        rows: Vec<crate::capability_rebuild::CapabilityEventRow>,
    }

    impl Ledger {
        fn of(meta: &crate::router::DispatchMeta, restarted: &Router) -> Self {
            let (catalog, overlay) = (restarted.catalog_version(), restarted.overlay_revision());
            let row = |(id, event): (i64, &crate::router::CapabilityLearnEvent)| {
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
            };
            Self {
                catalog,
                overlay,
                rows: (1..).zip(&meta.learned_capabilities).map(row).collect(),
            }
        }
    }

    impl crate::capability_rebuild::CapabilityLedgerReader for Ledger {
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

    /// The client's refused level is repaired and learned, the next request
    /// goes out at the learned level, and so does the first one after a
    /// restart, whether or not the operator set an effort the body leaves out.
    #[tokio::test]
    async fn the_clients_refused_level_is_repaired_beside_an_effort_the_body_leaves_out() {
        for lane in &LANES {
            for extras in ["", OPERATOR_EFFORT] {
                // Arrange
                let name = format!("{} {extras:?}", lane.name);
                let req = effort_req(lane.refused, Some(json!({"type": "adaptive"})));
                let sent = |levels: &[&str]| -> Vec<Option<String>> {
                    levels
                        .iter()
                        .map(|level| Some((*level).to_string()))
                        .collect()
                };
                let seat = ChainSeat::new(lane.egress, lane.respond);
                let router = router_of(lane, extras, &[&seat]);

                // Act
                let first = router
                    .complete_with_options(req.clone(), RouterOptions::new())
                    .await;

                // Assert
                assert_eq!(
                    efforts(&seat),
                    sent(&[lane.refused, lane.repaired]),
                    "{name}: refused, then repaired"
                );
                assert!(first.result.is_ok(), "{name}");
                acknowledge(&router, &first);
                let second = router
                    .complete_with_options(req.clone(), RouterOptions::new())
                    .await;
                assert!(second.result.is_ok(), "{name}");
                assert_eq!(efforts(&seat)[2..], sent(&[lane.repaired]), "{name}: next");

                let restarted_seat = ChainSeat::new(lane.egress, lane.respond);
                let restarted = router_of(lane, extras, &[&restarted_seat]);
                let ledger = Ledger::of(&first.meta, &restarted);
                let summary = restarted.rebuild_learned_from_ledger(&ledger);
                assert_eq!(summary.replayed_negative, 1, "{name}: premise");
                let third = restarted
                    .complete_with_options(req, RouterOptions::new())
                    .await;
                assert!(third.result.is_ok(), "{name}");
                assert_eq!(
                    efforts(&restarted_seat),
                    sent(&[lane.repaired]),
                    "{name}: after a restart"
                );
            }
        }
    }

    /// The first target keeps its place and is sent the learned level, and an
    /// operator effort it never receives decides nothing even when the lane
    /// refuses that level too.
    #[tokio::test]
    async fn an_effort_the_body_leaves_out_does_not_move_the_request() {
        for lane in &LANES {
            for operator_level_refused in [false, true] {
                // Arrange
                let name = format!("{} {operator_level_refused}", lane.name);
                let first = ChainSeat::new(lane.egress, lane.respond);
                let second = ChainSeat::new(lane.egress, lane.respond);
                let router = router_of(lane, OPERATOR_EFFORT, &[&first, &second]);
                let hold = |refused: &str, stored: &'static str| {
                    let path = format!("output_config.effort.{refused}");
                    crate::plant_acting_field_verdict_for_tests(&router, lane.key, &path, 1);
                    let key = crate::field_verdict::FieldVerdictKey::from_capability_key(
                        crate::state_key::StateKey::parse(lane.key).expect("a lane"),
                        key(&path),
                        router.provider_kind_for_state_key(lane.key).to_string(),
                    );
                    let incarnation = router.learned_registry().resident_incarnation_for_tests(
                        lane.key,
                        key.capability_key(),
                        key.provider_kind(),
                    );
                    router.field_verdicts().seed_value_from_rebuild(
                        &key,
                        incarnation,
                        Some(VerdictValue::Shape(stored)),
                    );
                };
                hold(lane.refused, lane.repaired);
                if operator_level_refused {
                    hold("medium", "low");
                }

                // Act
                let done = router
                    .complete_with_options(
                        effort_req(lane.refused, Some(json!({"type": "adaptive"}))),
                        RouterOptions::new(),
                    )
                    .await;

                // Assert
                assert!(done.result.is_ok(), "{name}");
                assert_eq!(
                    (efforts(&first), second.calls()),
                    (vec![Some(lane.repaired.to_string())], 0),
                    "{name}"
                );
            }
        }
    }
}
