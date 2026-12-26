// A client's own `parallel_tool_calls` on the lanes where the generic member
// drop repairs it: Bedrock Mantle's Chat and Responses formats, and direct
// Responses. A dropped request for one call is reported and counted as a loss
// at the repair, at every later pre-flight drop and at the repair of a retest;
// any other dropped value is not; and what is learned is the same either way.
// An `include!`d FRAGMENT of `field_repair_one_call_tests.rs`, inside its
// `one_call` module, sharing its seats, refusals and requests.

#[cfg(all(feature = "bedrock", feature = "openai-responses"))]
mod own_member {
    use super::*;

    use routectl_providers::openai_responses::AuthKind;

    struct MemberLane {
        name: &'static str,
        toml: &'static str,
        egress: Egress,
        client: From,
        key: &'static str,
    }

    const LANES: [MemberLane; 3] = [
        MemberLane {
            name: "chat mantle",
            toml: "format = \"openai-chat\"\n\
                   cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                   credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
            egress: Egress::OpenAiCompat,
            client: From::OpenaiIngress,
            key: LANE,
        },
        MemberLane {
            name: "responses mantle",
            toml: "format = \"openai-responses\"\n\
                   cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                   credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
            egress: Egress::OpenAiResponses(AuthKind::BedrockMantle),
            client: From::ResponsesIngress,
            key: "p0#gpt-5.6-terra",
        },
        MemberLane {
            name: "responses",
            toml: "format = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\n\
                   credential = \"literal:k\"\nauth = \"bearer\"\n",
            egress: Egress::OpenAiResponses(AuthKind::ApiKey),
            client: From::ResponsesIngress,
            key: "p0#gpt-5.6-terra",
        },
    ];

    /// Refuse the setting on the first attempt alone: a Responses body goes out
    /// with `true` once the client's own value is gone.
    fn refuse_first(body: &serde_json::Value, call: usize) -> Option<Error> {
        (call == 0).then(|| refuse_field(body, call)).flatten()
    }

    fn refuse_one_call(body: &serde_json::Value, _: usize) -> Option<Error> {
        (body.get(FIELD) == Some(&json!(false))).then(refusal)
    }

    fn router_of(lane: &MemberLane, seat: &Arc<ChainSeat>, extras: &str) -> Router {
        chain_router(&[(&format!("{}{extras}", lane.toml), seat)], ONE_ATTEMPT)
    }

    /// `lane`'s own client with one value of the setting, and whether dropping
    /// it loses a request for one call.
    fn values(lane: &MemberLane) -> Vec<(&'static str, ChatRequest, bool)> {
        let one_call = || request(lane.client, Some(false));
        let mut toolless = one_call();
        toolless.tools = None;
        toolless.tool_choice = None;
        let mut forbidden = one_call();
        forbidden.tool_choice = Some(json!("none"));
        vec![
            ("one call", one_call(), true),
            ("several allowed", request(lane.client, Some(true)), false),
            ("no tools", toolless, false),
            ("tools forbidden", forbidden, false),
        ]
    }

    async fn drive(
        router: &Router,
        req: ChatRequest,
        stream: bool,
    ) -> (crate::router::DispatchMeta, bool) {
        if !stream {
            let done = send(router, req).await;
            return (done.meta, done.result.is_ok());
        }
        let opened = router.stream_with_options(req, RouterOptions::new()).await;
        let served = match opened.result {
            Ok(chunks) => chunks.collect::<Vec<_>>().await.iter().all(Result::is_ok),
            Err(_) => false,
        };
        (opened.meta, served)
    }

    fn repairs(meta: &crate::router::DispatchMeta) -> Vec<(&'static str, Option<&str>)> {
        meta.field_repairs
            .iter()
            .map(|repair| (repair.action, repair.member_path.as_deref()))
            .collect()
    }

    fn lossy_by_lane(router: &Router) -> Vec<(String, u64)> {
        router
            .lossy_repairs_by_lane()
            .into_iter()
            .map(|row| (row.lane, row.lossy))
            .collect()
    }

    /// One refusal and the request after it, whole and streamed: each drop of a
    /// one-call request is one loss, on the counter of the arm that dropped it.
    #[tokio::test]
    async fn a_dropped_one_call_member_is_a_loss_at_the_repair_and_at_later_drops() {
        for lane in &LANES {
            for stream in [false, true] {
                let mut remembered = Vec::new();
                for (value, req, lossy) in values(lane) {
                    // Arrange
                    let name = format!("{}, {value}, stream {stream}", lane.name);
                    let seat = ChainSeat::new(lane.egress, refuse_first);
                    let router = router_of(lane, &seat, "");
                    let lost = u64::from(lossy);
                    let (repair, drop, outcome) = if lossy {
                        (
                            "field_lossy_drop_repair",
                            "field_preflight_lossy_drop",
                            FieldRepairOutcome::RepairedLossy,
                        )
                    } else {
                        (
                            "field_drop_repair",
                            "field_preflight_drop",
                            FieldRepairOutcome::Repaired,
                        )
                    };

                    // Act
                    let ((meta, served), events) = routectl_testkit::with_capture(Box::pin(drive(
                        &router,
                        req.clone(),
                        stream,
                    )))
                    .await;

                    // Assert
                    assert!(served, "{name}");
                    assert_eq!(seat.calls(), 2, "{name}: refused, then repaired");
                    assert_eq!(repairs(&meta), [(repair, Some(FIELD))], "{name}");
                    let warned: Vec<_> = events
                        .iter()
                        .filter(|event| event.message == "envelope_field_repaired")
                        .map(|event| (event.level, event.field("action")))
                        .collect();
                    assert_eq!(warned, [(tracing::Level::WARN, Some(repair))], "{name}");
                    assert_eq!(outcomes(&router), [outcome], "{name}");
                    assert_eq!(verdicts(&meta), [(key(FIELD), None)], "{name}: learned");
                    let counters = router.field_repair_counters();
                    assert_eq!(
                        (
                            counters.repair_attempted,
                            counters.repair_lossy,
                            counters.repair_succeeded,
                            counters.verdicts_learned,
                        ),
                        (1, lost, 1, 1),
                        "{name}",
                    );
                    let by_lane = if lossy {
                        vec![(lane.key.to_string(), 1)]
                    } else {
                        vec![]
                    };
                    assert_eq!(lossy_by_lane(&router), by_lane, "{name}");
                    remembered.push(remembered_for(&router));

                    acknowledge_meta(&router, &meta);
                    let (next, served) = drive(&router, req, stream).await;

                    assert!(served, "{name}: next");
                    assert_eq!(seat.calls(), 3, "{name}: next, sent once");
                    assert_ne!(seat.bodies()[2].get(FIELD), Some(&json!(false)), "{name}");
                    assert_eq!(
                        acted(&next),
                        [(Some("carried_member"), drop)],
                        "{name}: next"
                    );
                    let counters = router.field_repair_counters();
                    assert_eq!(
                        (
                            counters.preflight_actions,
                            counters.preflight_lossy_drops,
                            counters.repair_lossy,
                        ),
                        (1, lost, lost),
                        "{name}: next",
                    );
                }
                remembered.dedup();
                assert_eq!(remembered.len(), 1, "{}: one memory time", lane.name);
            }
        }
    }

    /// A member is never restored while its memory acts, so one that expired is
    /// tested again by the next request with the setting; refused again, its
    /// repair reports the loss and is learned again.
    #[tokio::test]
    async fn a_retest_of_a_member_waits_for_expiry_and_reports_the_loss() {
        for lane in &LANES {
            for lapsed in [false, true] {
                let name = format!("{}, lapsed {lapsed}", lane.name);
                let seat = ChainSeat::new(lane.egress, refuse_one_call);
                let router = router_of(lane, &seat, "");
                plant_on(&router, lane.key, lapsed);
                if !lapsed {
                    crate::make_field_canary_due_for_tests(&router, lane.key, FIELD);
                }

                let done = send(&router, request(lane.client, Some(false))).await;

                assert!(done.result.is_ok(), "{name}");
                let (calls, repaired, learned): (usize, Vec<_>, Vec<_>) = if lapsed {
                    (
                        2,
                        vec![("field_lossy_drop_repair", Some(FIELD))],
                        vec![(key(FIELD), None)],
                    )
                } else {
                    (1, vec![], vec![])
                };
                assert_eq!(seat.calls(), calls, "{name}");
                assert_eq!(repairs(&done.meta), repaired, "{name}");
                assert_eq!(verdicts(&done.meta), learned, "{name}");
                assert_eq!(router.field_verdicts().snapshot_len(), 1, "{name}");
            }
        }
    }

    /// Whose value is dropped decides: the operator's over a client that asked
    /// for several calls is no loss, a value both set is.
    #[tokio::test]
    async fn an_operators_dropped_value_is_not_the_clients_loss() {
        for lane in &LANES {
            for (client, lossy) in [(None, false), (Some(true), false), (Some(false), true)] {
                let name = format!("{}, client {client:?}", lane.name);
                let seat = ChainSeat::new(lane.egress, accept);
                let router = router_of(
                    lane,
                    &seat,
                    "payload_extras = { parallel_tool_calls = false }\n",
                );
                plant_on(&router, lane.key, false);

                let done = send(&router, request(lane.client, client)).await;

                assert!(done.result.is_ok(), "{name}");
                let counters = router.field_repair_counters();
                assert_eq!(
                    (counters.preflight_actions, counters.preflight_lossy_drops),
                    (1, u64::from(lossy)),
                    "{name}",
                );
            }
        }
    }

    /// On these lanes a remembered refusal is of the member, whoever set it: an
    /// operator's value goes with it, of any kind, whole and streamed, and is no
    /// loss of the client's. Until one is remembered the value is sent.
    #[tokio::test]
    async fn a_remembered_refusal_takes_an_operators_value_of_any_kind() {
        for lane in &LANES {
            for (literal, value) in [("true", json!(true)), ("\"no\"", json!("no"))] {
                for stream in [false, true] {
                    // Arrange
                    let name = format!("{}, {literal}, stream {stream}", lane.name);
                    let seat = ChainSeat::new(lane.egress, accept);
                    let extras = format!("payload_extras = {{ {FIELD} = {literal} }}\n");
                    let router = router_of(lane, &seat, &extras);
                    let req = || request(lane.client, Some(false));

                    // Act
                    let (_, before) = drive(&router, req(), stream).await;
                    plant_on(&router, lane.key, false);
                    let (_, after) = drive(&router, req(), stream).await;

                    // Assert
                    assert!(before && after, "{name}");
                    let sent: Vec<_> = seat
                        .bodies()
                        .iter()
                        .map(|body| body.get(FIELD).cloned())
                        .collect();
                    let without = (lane.client == From::ResponsesIngress).then_some(json!(true));
                    assert_eq!(sent, [Some(value.clone()), without], "{name}");
                    let counters = router.field_repair_counters();
                    assert_eq!(
                        (counters.preflight_actions, counters.preflight_lossy_drops),
                        (1, 0),
                        "{name}"
                    );
                }
            }
        }
    }

    /// An undone operator value leaves the client's own on the wire, and the
    /// drop of that one is the client's loss.
    #[tokio::test]
    async fn a_clients_value_restored_by_an_undo_is_the_clients_loss() {
        let lane = &LANES[0];
        let seat = ChainSeat::new(lane.egress, refuse_field);
        let router = router_of(
            lane,
            &seat,
            "payload_extras = { parallel_tool_calls = true }\n",
        );

        let done = send(&router, request(lane.client, Some(false))).await;

        assert!(done.result.is_ok());
        let sent: Vec<_> = seat
            .bodies()
            .iter()
            .map(|b| b.get(FIELD).cloned())
            .collect();
        assert_eq!(sent, [Some(json!(true)), Some(json!(false)), None]);
        assert_eq!(
            repairs(&done.meta),
            [("field_lossy_drop_repair", Some(FIELD))]
        );
    }
}
