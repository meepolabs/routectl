// The display row a committed count capture grounds: a verdict learned on it
// through the count walk is owned by the free count re-check on the
// `anthropic-api` lane that counted it, and by nothing on a Bedrock lane.
// An `include!`d FRAGMENT of `field_repair_tests.rs`.

/// A Bedrock Invoke lane on an Anthropic-family upstream: one with a free
/// token count, but no committed capture of that count refusing the display
/// field.
#[cfg(feature = "bedrock")]
const BEDROCK_ANTHROPIC_LANE_KEY: &str = "p0#anthropic.claude-sonnet-4-5-20250929-v1:0";

/// The counting lane `single_seat` dispatches on.
fn counting_lane_key() -> String {
    crate::router::probe_test_support::seat_chain_lane("m0")
        .as_lane_key()
        .to_string()
}

/// A count that the upstream refuses for the display FIELD learns a verdict on
/// the display row, and that verdict is the free count re-check's to retract on
/// the counting lane: it does not lapse into an ordinary request at its
/// deadline, and is never canaried.
///
/// Mutation check: set `count_tokens_validates: false` on the display row ->
/// red on the ownership assertion (the learned verdict keeps its decay).
#[tokio::test]
async fn a_display_verdict_learned_on_the_count_walk_is_owned_by_the_count_recheck() {
    // Arrange
    let _injection = provisional::inject(REJECTED_PATH);
    let (router, seen) = single_seat(ALIAS, Answer::ServeRepaired);

    // Act
    let counted = router.count_tokens_with_meta(req_on(ALIAS)).await;

    // Assert
    assert!(counted.result.is_ok(), "{:?}", counted.result.err());
    assert_eq!(
        seen.carried_per_attempt(),
        vec![true, false],
        "premise: one refused count, then one count without the field",
    );
    let [repair] = counted.meta.field_repairs.as_slice() else {
        panic!("one repair record: {:?}", counted.meta.field_repairs);
    };
    assert_eq!(repair.field_path, REJECTED_PATH);
    assert!(
        repair.repair_succeeded && repair.learned,
        "the refused field is learned"
    );
    let [event] = counted.meta.learned_capabilities.as_slice() else {
        panic!("one learned row: {:?}", counted.meta.learned_capabilities);
    };
    assert_eq!(event.capability_key, rejected_key());
    assert_eq!(event.state_key, counting_lane_key());
    assert!(
        super::negative_recovers_only_by_recheck(
            router.field_repair_table(),
            &event.state_key,
            &event.capability_key,
            &event.provider_kind,
        ),
        "the learned display verdict is owned by the count re-check on its lane",
    );
}

/// Whether a display negative is owned by the count re-check, per lane. Only
/// the kind a committed count capture grounds owns it; a Bedrock lane with a
/// free count keeps its decay and canary, since no capture shows its count
/// refusing the field.
///
/// Mutation checks: drop the `anthropic-api` kind check from
/// `negative_recovers_only_by_recheck` -> red on the Bedrock row; set
/// `count_tokens_validates: false` on the display row -> red on the
/// `anthropic-api` row.
#[test]
fn only_the_count_grounded_kind_owns_a_display_negative() {
    let table = crate::router::FieldRepairTable::grounded_only();
    #[cfg_attr(not(feature = "bedrock"), allow(unused_mut))]
    let mut rows: Vec<(&str, String, &str, bool)> = vec![(
        "anthropic-api, the kind the count capture was taken on",
        counting_lane_key(),
        ANTHROPIC_API_KIND,
        true,
    )];
    #[cfg(feature = "bedrock")]
    rows.push((
        "bedrock, an Anthropic-family upstream with a free count",
        BEDROCK_ANTHROPIC_LANE_KEY.to_string(),
        routectl_core::provider_kind::config::BEDROCK,
        false,
    ));

    for (name, lane_key, kind, owned) in rows {
        assert!(
            crate::state_key::StateKey::parse(&lane_key).is_some_and(|lane| {
                super::super::count_tokens::seat_can_count_tokens(Some(kind), lane.upstream())
            }),
            "{name}: premise: the lane has a free token count",
        );
        assert_eq!(
            super::negative_recovers_only_by_recheck(table, &lane_key, &rejected_key(), kind),
            owned,
            "{name}",
        );
    }
}

/// An admitted request carrying a display value on a lane holding an acting
/// display negative queues the free count re-check, carrying that value; the
/// same request on a Bedrock lane holding the same negative queues nothing.
///
/// Mutation checks: set `count_tokens_validates: false` on the display row ->
/// red on the `anthropic-api` row (nothing captured, nothing queued); drop the
/// ownership check from `activate_probe_lanes_for_admitted_request` -> red on
/// the Bedrock row.
#[test]
fn an_acting_display_negative_queues_the_count_recheck_only_on_the_grounded_kind() {
    #[cfg_attr(not(feature = "bedrock"), allow(unused_mut))]
    let mut rows: Vec<(&str, &str, &str, &str, bool)> = vec![(
        "anthropic-api",
        "format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"literal:k\"\nauth = \"x-api-key\"\n",
        ANTHROPIC_API_KIND,
        "claude-sonnet-4-5",
        true,
    )];
    #[cfg(feature = "bedrock")]
    rows.push((
        "bedrock, an Anthropic-family upstream",
        "format = \"bedrock-invoke\"\ncloud = { name = \"aws\", region = \"us-west-2\" }\ncredential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        routectl_core::provider_kind::config::BEDROCK,
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        false,
    ));

    for (name, provider_toml, kind, upstream, queues) in rows {
        // Arrange
        let config: Config =
            toml::from_str(&format!("\n[providers.p0]\n{provider_toml}")).expect("valid test toml");
        let router = Router::new(Arc::new(config));
        let lane = crate::state_key::StateKey::new("p0", upstream).expect("lane");
        crate::router::probe_test_support::plant_acting_negative(
            &router,
            &lane,
            REJECTED_PATH,
            kind,
        );
        let mut req = ChatRequest::default();
        req.routectl_internal.anthropic_thinking_display = Some("omitted".into());

        // Act
        router.activate_probe_lanes_for_admitted_request(
            &lane,
            "p0",
            Some(kind),
            false,
            &crate::router::probe_payload_capture::ProbeFieldCapture::of(
                crate::router::FieldRepairTable::grounded_only(),
                &req,
            ),
            &req,
        );

        // Assert
        let snap = router.probe_scheduler_snapshot();
        assert_eq!(snap.activations_total, u64::from(queues), "{name}");
        if queues {
            let lease = router
                .lease_due_probe(std::time::Instant::now())
                .expect("the queued re-check is due");
            assert_eq!(
                (lease.payload().field_path(), lease.payload().field_value()),
                (REJECTED_PATH, "omitted"),
                "{name}: the re-check asks about the display value the request carried",
            );
        }
    }
}
