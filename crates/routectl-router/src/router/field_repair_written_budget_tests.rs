// The budget a rewrite to enabled thinking writes, beside an output limit that
// is lowered: it stays below the limit that goes out, in either order and when
// either repair is made before sending, while a client's own budget is left as
// sent. Read off the bodies an upstream would receive.
// An `include!`d FRAGMENT of the `low_budget` module in
// `field_repair_low_budget_tests.rs`, sharing its lanes, requests and readers.

const ADAPTIVE_PATH: &str = "thinking.type.adaptive";
const WANTED: u32 = 128_000;
const CAP: u32 = 64_000;

/// The limit and the budget a body carries.
type Pair = (u64, Option<u64>);

fn pairs(seat: &ChainSeat) -> Vec<Pair> {
    seat.bodies()
        .iter()
        .map(|body| (limit_of(body).expect("a limit"), budget_of(body).as_u64()))
        .collect()
}

/// `message` as the lane of `body` returns it: a Converse body names the
/// model's own refusal behind a prefix.
fn refusal<const BEDROCK: bool>(body: &serde_json::Value, message: &str) -> Error {
    #[cfg(feature = "bedrock")]
    if BEDROCK {
        let is_converse = body.get("inferenceConfig").is_some();
        let prefix = "The model returned the following errors: ";
        return bedrock_refusal(&format!(
            "{}{message}",
            if is_converse { prefix } else { "" }
        ));
    }
    let _ = body;
    anthropic_rejection(message)
}

fn refuses_adaptive<const BEDROCK: bool>(body: &serde_json::Value) -> Option<Error> {
    (members(body)["thinking"]["type"] == "adaptive")
        .then(|| refusal::<BEDROCK>(body, "adaptive thinking is not supported on this model"))
}

fn refuses_above<const BEDROCK: bool, const LIMIT: u32>(body: &serde_json::Value) -> Option<Error> {
    let sent = limit_of(body)?;
    if sent <= u64::from(LIMIT) {
        return None;
    }
    #[cfg(feature = "bedrock")]
    if body.get("inferenceConfig").is_some() {
        return Some(bedrock_refusal(&format!(
            "The maximum tokens you requested exceeds the model limit of {LIMIT}. Try again \
             with a maximum tokens value that is lower than {LIMIT}."
        )));
    }
    Some(refusal::<BEDROCK>(
        body,
        &format!(
            "max_tokens: {sent} > {LIMIT}, which is the maximum allowed number of output tokens \
             for claude-haiku-5-5"
        ),
    ))
}

/// A model that refuses adaptive thinking and a limit above `LIMIT`, naming
/// the thinking first.
fn thinking_first<const BEDROCK: bool, const LIMIT: u32>(
    body: &serde_json::Value,
    _: usize,
) -> Option<Error> {
    refuses_adaptive::<BEDROCK>(body).or_else(|| refuses_above::<BEDROCK, LIMIT>(body))
}

/// The same model, naming the limit first.
fn limit_first<const BEDROCK: bool, const LIMIT: u32>(
    body: &serde_json::Value,
    _: usize,
) -> Option<Error> {
    refuses_above::<BEDROCK, LIMIT>(body).or_else(|| refuses_adaptive::<BEDROCK>(body))
}

/// [`thinking_client`] with an `output_config.effort`.
fn client_with_effort(
    limit: Option<u32>,
    thinking: serde_json::Value,
    effort: Option<&str>,
) -> ChatRequest {
    let mut req = thinking_client(limit, thinking);
    let Some(effort) = effort else {
        return req;
    };
    let config = json!({"effort": effort});
    req.reasoning.as_mut().expect("reasoning").effort = Some(effort.to_string());
    req.provider_extras = Some(json!({"output_config": config}));
    let wire = req.routectl_internal.ingress_wire.as_mut().expect("a body");
    let mut client: serde_json::Value = serde_json::from_slice(&wire.bytes).expect("JSON");
    client["output_config"] = config;
    wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
    req
}

fn adaptive_client(limit: u32, effort: Option<&str>) -> ChatRequest {
    client_with_effort(Some(limit), json!({"type": "adaptive"}), effort)
}

/// Each lane with a model that names the thinking first, and one that names
/// the limit first, both capped at [`CAP`].
fn capped_lanes() -> Vec<(Lane, Respond, Respond)> {
    let lanes = lanes();
    #[cfg(feature = "bedrock")]
    let lanes = {
        let mantle = Lane {
            name: "mantle",
            toml: MANTLE_TOML,
            ..lanes[0]
        };
        [lanes, vec![mantle]].concat()
    };
    lanes
        .into_iter()
        .map(|lane| {
            if ["messages", "mantle"].contains(&lane.name) {
                let limit: Respond = limit_first::<false, CAP>;
                (lane, thinking_first::<false, CAP> as Respond, limit)
            } else {
                let limit: Respond = limit_first::<true, CAP>;
                (lane, thinking_first::<true, CAP> as Respond, limit)
            }
        })
        .collect()
}

/// Both orders end on the same pair, and the budget that follows the limit is
/// part of that repair: two repairs, two lessons, no undeclared difference. The
/// budget gets no repair record of its own.
///
/// Mutation check: leave the budget alone in `clamp_to` -> red on "thinking
/// first" (64000 beside 127999).
#[tokio::test]
async fn a_written_budget_stays_below_the_limit_in_either_order() {
    let (wanted, cap) = (u64::from(WANTED), u64::from(CAP));
    for (lane, thinking, limit) in capped_lanes() {
        let orders: [(&str, Respond, Pair, [&str; 2]); 2] = [
            (
                "thinking first",
                thinking,
                (wanted, Some(wanted - 1)),
                [ADAPTIVE_PATH, MAX_TOKENS_PATH],
            ),
            (
                "limit first",
                limit,
                (cap, None),
                [MAX_TOKENS_PATH, ADAPTIVE_PATH],
            ),
        ];
        for (order, respond, between, repaired) in orders {
            for surface in SURFACES {
                let name = format!("{} {order} {surface:?}", lane.name);
                let seat = ChainSeat::new(lane.egress, respond);
                let router = lane_router(&lane, &seat);

                let (served, meta) =
                    send(&router, surface, adaptive_client(WANTED, Some("max"))).await;

                assert!(served, "{name}");
                assert_eq!(
                    pairs(&seat),
                    [(wanted, None), between, (cap, Some(cap - 1))],
                    "{name}"
                );
                assert_eq!(
                    succeeded(&meta),
                    repaired.map(|path| (path, true, true)),
                    "{name}"
                );
                let lessons = [
                    (
                        key(ADAPTIVE_PATH),
                        Some(VerdictValue::Shape("thinking.type.enabled")),
                    ),
                    (key(MAX_TOKENS_PATH), Some(VerdictValue::Ceiling(CAP))),
                ];
                let mut learned = verdicts(&meta);
                learned.sort_by_key(|(learned, _)| *learned != lessons[0].0);
                assert_eq!(learned, lessons, "{name}");
                assert_eq!(router.wire_check_snapshot().loss, [], "{name}");
            }
        }
    }
}

/// With either repair learned, or both, the pair still fits, and what the
/// planner writes before sending is declared.
///
/// Mutation check: as above -> red on "the thinking" and "both".
#[tokio::test]
async fn a_written_budget_stays_below_a_limit_lowered_before_sending() {
    let (wanted, cap) = (u64::from(WANTED), u64::from(CAP));
    let plain = || {
        let mut req = budget_req(200);
        req.max_tokens = Some(WANTED);
        req.reasoning = None;
        req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;
        req.routectl_internal.ingress_wire = None;
        req
    };
    let settled = (cap, Some(cap - 1));
    for (lane, respond, _) in capped_lanes() {
        // Name, the request that teaches the lane, what the next one sends.
        let rows: [(&str, ChatRequest, Vec<Pair>); 3] = [
            (
                "the thinking",
                adaptive_client(CAP, Some("max")),
                vec![(wanted, Some(wanted - 1)), settled],
            ),
            ("the limit", plain(), vec![(cap, None), settled]),
            ("both", adaptive_client(WANTED, Some("max")), vec![settled]),
        ];
        for (held, lesson, expected) in rows {
            for surface in SURFACES {
                let name = format!("{} holding {held} {surface:?}", lane.name);
                let seat = ChainSeat::new(lane.egress, respond);
                let router = lane_router(&lane, &seat);
                let (served, meta) = send(&router, Surface::Whole, lesson.clone()).await;
                assert!(served, "{name}: premise");
                acknowledge_meta(&router, &meta);
                let before = seat.calls();

                let (served, meta) =
                    send(&router, surface, adaptive_client(WANTED, Some("max"))).await;

                assert!(served, "{name}");
                assert_eq!(pairs(&seat).split_off(before), expected, "{name}");
                assert_eq!(meta.field_repairs.len(), expected.len() - 1, "{name}");
                assert_eq!(
                    meta.learned_capabilities.len(),
                    expected.len() - 1,
                    "{name}"
                );
                assert_eq!(router.wire_check_snapshot().loss, [], "{name}");
            }
        }
    }
}

/// A budget the client set goes out as set, though the lowered limit is below
/// it and though it is the number routectl would have written.
#[tokio::test]
async fn a_clients_own_budget_is_left_as_sent_beside_a_lowered_limit() {
    let (wanted, cap) = (u64::from(WANTED), u64::from(CAP));
    for (lane, respond, _) in capped_lanes() {
        for budget in [100_000, WANTED - 1] {
            let name = format!("{} {budget}", lane.name);
            let seat = ChainSeat::new(lane.egress, respond);
            let router = lane_router(&lane, &seat);
            let req = client_with_effort(Some(WANTED), enabled(json!(budget)), Some("max"));

            let (served, meta) = send(&router, Surface::Whole, req.clone()).await;
            assert!(served, "{name}");
            acknowledge_meta(&router, &meta);
            let (served, _) = send(&router, Surface::Whole, req).await;

            assert!(served, "{name}");
            let own = Some(u64::from(budget));
            assert_eq!(
                pairs(&seat),
                [(wanted, own), (cap, own), (cap, own)],
                "{name}: lowered after the refusal, then before sending"
            );
        }
    }
}

/// The budget is composed anew for the lowered limit, not only cut below it,
/// and a limit that leaves no room for the least budget is not lowered to: the
/// provider's refusal stands, as it does when the limit is lowered first.
#[tokio::test]
async fn a_lowered_limit_composes_the_budget_anew_or_is_not_applied() {
    /// Name, client limit, effort, model, served, bodies.
    type Row = (
        &'static str,
        u32,
        Option<&'static str>,
        Respond,
        bool,
        &'static [Pair],
    );
    let rows: [Row; 6] = [
        (
            "half of the limit",
            WANTED,
            None,
            thinking_first::<false, 100_000>,
            true,
            &[
                (128_000, None),
                (128_000, Some(64_000)),
                (100_000, Some(50_000)),
            ],
        ),
        (
            "a fixed budget that fits",
            WANTED,
            Some("high"),
            thinking_first::<false, 100_000>,
            true,
            &[
                (128_000, None),
                (128_000, Some(24_576)),
                (100_000, Some(24_576)),
            ],
        ),
        (
            "the least window",
            8_000,
            Some("max"),
            thinking_first::<false, 1025>,
            true,
            &[(8_000, None), (8_000, Some(7_999)), (1025, Some(1024))],
        ),
        (
            "no window",
            8_000,
            Some("max"),
            thinking_first::<false, 1024>,
            false,
            &[(8_000, None), (8_000, Some(7_999))],
        ),
        (
            "no window, a budget below the limit",
            8_000,
            Some("low"),
            thinking_first::<false, 1000>,
            false,
            &[(8_000, None), (8_000, Some(1024))],
        ),
        (
            "no window, limit first",
            8_000,
            Some("max"),
            limit_first::<false, 1024>,
            false,
            &[(8_000, None), (1024, None)],
        ),
    ];
    for (name, limit, effort, respond, serves, sent) in rows {
        for surface in SURFACES {
            let (seat, router) = messages_router(respond);

            let (served, _) = send(&router, surface, adaptive_client(limit, effort)).await;

            assert_eq!(served, serves, "{name} {surface:?}");
            assert_eq!(pairs(&seat), sent, "{name} {surface:?}");
        }
    }
}

/// A limit the egress fills for a client that set none is lowered in its own
/// slot, and the budget follows it there too.
#[tokio::test]
async fn a_written_budget_follows_a_filled_limit() {
    let (seat, mut router) = messages_router(thinking_first::<false, CAP>);
    let model = ResolvedModel::new(
        "m0",
        "p0",
        Arc::clone(&seat) as Arc<dyn Provider>,
        "upstream",
    )
    .with_max_output_tokens(WANTED);
    router.install_resolved_models(BTreeMap::from([("m0".to_string(), Arc::new(model))]));
    let req = client_with_effort(None, json!({"type": "adaptive"}), Some("max"));

    let (served, meta) = send(&router, Surface::Whole, req.clone()).await;
    assert!(served);
    acknowledge_meta(&router, &meta);
    let (served, _) = send(&router, Surface::Whole, req).await;

    assert!(served);
    assert_eq!(
        pairs(&seat),
        [
            (128_000, None),
            (128_000, Some(127_999)),
            (64_000, Some(63_999)),
            (64_000, Some(63_999)),
        ]
    );
    assert_eq!(router.wire_check_snapshot().loss, []);
}

/// A written budget raised to a minimum the provider named keeps that value
/// beside a limit lowered afterwards, and no limit is lowered onto it: a
/// budget composed anew would be the one already refused.
///
/// Mutation check: leave the composed mark set in `raise_thinking_budget` -> red on
/// "room left".
#[tokio::test]
async fn a_written_budget_raised_to_a_minimum_is_not_composed_anew() {
    fn model<const LIMIT: u32>(body: &serde_json::Value, _: usize) -> Option<Error> {
        refuses_adaptive::<false>(body)
            .or_else(|| below(body, 2048))
            .or_else(|| refuses_above::<false, LIMIT>(body))
    }
    let raised = [(8_000, None), (8_000, Some(1024)), (8_000, Some(2048))];
    let rows: [(&str, Respond, Option<Pair>); 2] = [
        ("room left", model::<3000>, Some((3000, Some(2048)))),
        ("no room left", model::<2048>, None),
    ];
    for (name, respond, last) in rows {
        let (seat, router) = messages_router(respond);

        let (served, _) = send(&router, Surface::Whole, adaptive_client(8_000, Some("low"))).await;

        assert_eq!(served, last.is_some(), "{name}");
        let expected: Vec<Pair> = raised.into_iter().chain(last).collect();
        assert_eq!(pairs(&seat), expected, "{name}");
    }
}

/// A limit raised to a minimum leaves the written budget where it was, below
/// the old limit and so below the new one.
#[cfg(feature = "bedrock")]
#[tokio::test]
async fn a_written_budget_stays_below_a_raised_limit() {
    let lane = lanes().pop().expect("the converse lane");
    let seat = ChainSeat::new(lane.egress, |body, _| {
        refuses_adaptive::<true>(body).or_else(|| {
            let sent = limit_of(body)?;
            (sent < 5_000).then(|| {
                refusal::<true>(
                    body,
                    &format!(
                        "Invalid 'max_output_tokens': integer below minimum value. Expected a \
                         value >= 5000, but got {sent} instead."
                    ),
                )
            })
        })
    });
    let router = lane_router(&lane, &seat);

    let (served, _) = send(&router, Surface::Whole, adaptive_client(4_000, Some("max"))).await;

    assert!(served);
    assert_eq!(
        pairs(&seat),
        [(4_000, None), (4_000, Some(3_999)), (5_000, Some(3_999))]
    );
}

/// A fallback starts from the client's request: adaptive thinking, the
/// client's limit, and no budget for its own lowered limit to change.
#[tokio::test]
async fn the_fallback_gets_no_written_budget() {
    let first = ChainSeat::new(Egress::Anthropic, |body, position| {
        thinking_first::<false, CAP>(body, position).or_else(|| Some(unavailable()))
    });
    let second = ChainSeat::new(Egress::Anthropic, |body, _| {
        refuses_above::<false, CAP>(body)
    });
    let router = chain_router(
        &[(ANTHROPIC_API_TOML, &first), (ANTHROPIC_API_TOML, &second)],
        ONE_ATTEMPT,
    );

    let (served, _) = send(
        &router,
        Surface::Whole,
        adaptive_client(WANTED, Some("max")),
    )
    .await;

    assert!(served);
    assert_eq!(pairs(&first).last(), Some(&(64_000, Some(63_999))));
    assert_eq!(pairs(&second), [(128_000, None), (64_000, None)]);
    assert!(
        second
            .bodies()
            .iter()
            .all(|body| thinking_type(body) == Some("adaptive"))
    );
}
