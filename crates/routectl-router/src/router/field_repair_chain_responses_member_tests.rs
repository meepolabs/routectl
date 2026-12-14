// A refused client member on the Bedrock Mantle Responses lane, through the
// real Mantle Responses egress: the `Unsupported parameter` refusal of a
// prompt-cache member the client sent is retried without that member alone,
// learned only once the retry succeeds, and dropped before dispatch on the
// next request. A member routectl put on the wire learns nothing, and two
// declared edits at the member's path do not keep the client's refusal from
// the learners.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain::responses` module, sharing the chain seat and readers.

const MANTLE_RESPONSES_TOML: &str = "format = \"openai-responses\"\n\
    cloud = { name = \"aws\", region = \"us-east-1\" }\n\
    credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";

const CACHE_OPTIONS: &str = "prompt_cache_options";
const CACHE_RETENTION: &str = "prompt_cache_retention";
const SERVICE_TIER: &str = "service_tier";

fn cache_options() -> serde_json::Value {
    json!({"mode": "explicit"})
}

/// The Mantle refusal of `param` in the captured unsupported-parameter
/// envelope, carrying the `error.type` and `error.code` tokens the egress
/// lifts from it.
fn mantle_refusal(param: &str) -> Error {
    let body = json!({"error": {
        "code": "unsupported_parameter",
        "message": format!("Unsupported parameter: '{param}' is not supported with this model."),
        "param": param,
        "type": "invalid_request_error",
    }})
    .to_string();
    Error::upstream_full(
        "chain-seat",
        400,
        body,
        None,
        Some("invalid_request_error".into()),
        Some("unsupported_parameter".into()),
    )
}

fn refuse_cache_options(body: &serde_json::Value, _: usize) -> Option<Error> {
    body.get(CACHE_OPTIONS)
        .is_some()
        .then(|| mantle_refusal(CACHE_OPTIONS))
}

fn refuse_service_tier(body: &serde_json::Value, _: usize) -> Option<Error> {
    body.get(SERVICE_TIER)
        .is_some()
        .then(|| mantle_refusal(SERVICE_TIER))
}

/// Refuse the cache options, then refuse the repaired retry for a reason
/// naming no field.
fn refuse_cache_options_then_anything(body: &serde_json::Value, position: usize) -> Option<Error> {
    refuse_cache_options(body, position).or_else(|| Some(unlocalized_rejection()))
}

/// A Responses client sending both prompt-cache members, as the ingress
/// parses it: each swept into the top-level extras, with the client bytes.
fn cache_members_req() -> ChatRequest {
    let mut req = req_on(ALIAS);
    req.reasoning = None;
    req.provider_extras = Some(json!({
        CACHE_OPTIONS: cache_options(),
        CACHE_RETENTION: "24h",
    }));
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::NotCaptured;
    req.routectl_internal.anthropic_thinking_display = None;
    req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
    let client = json!({
        "model": ALIAS,
        "input": "hello",
        CACHE_OPTIONS: cache_options(),
        CACHE_RETENTION: "24h",
    });
    req.routectl_internal.ingress_wire = Some(routectl_core::wire_check::IngressWire {
        dialect: routectl_core::wire_check::IngressDialect::Responses,
        client_version: None,
        bytes: serde_json::to_vec(&client).expect("serialize").into(),
    });
    req
}

fn mantle_seat(respond: Respond) -> Arc<ChainSeat> {
    ChainSeat::new(Egress::OpenAiResponses(AuthKind::BedrockMantle), respond)
}

fn mantle_router(seat: &Arc<ChainSeat>, extra_provider_toml: &str) -> Router {
    chain_router(
        &[(
            &format!("{MANTLE_RESPONSES_TOML}{extra_provider_toml}"),
            seat,
        )],
        ONE_ATTEMPT,
    )
}

fn learned(meta: &crate::router::DispatchMeta) -> Vec<String> {
    meta.learned_capabilities
        .iter()
        .map(|event| event.capability_key.clone())
        .collect()
}

/// A seeded Mantle refusal of the client's `prompt_cache_options` is retried
/// once without it, its sibling `prompt_cache_retention` still on the wire,
/// and learned as a drop of that member alone; the next request goes out
/// once without it and with the sibling, before any upstream sees it. Both
/// messages walks.
///
/// Mutation check: return `None` for every `error.param` but the effort one
/// in `localize_responses` -> red (the 400 reaches the client); drop the
/// `unsupported_parameter` arm of `class_can_name_a_field` on
/// openai-responses -> red.
#[tokio::test]
async fn a_refused_mantle_cache_member_is_dropped_learned_and_dropped_next_time() {
    for stream in [false, true] {
        let seat = mantle_seat(refuse_cache_options);
        let router = mantle_router(&seat, "");

        let (meta, served) = if stream {
            stream_once(&router, cache_members_req()).await
        } else {
            let done = router
                .complete_with_options(cache_members_req(), RouterOptions::new())
                .await;
            let served = done.result.is_ok();
            (done.meta, served)
        };

        assert!(served, "stream={stream}: the repaired retry serves");
        let bodies = seat.bodies();
        assert_eq!(
            bodies.len(),
            2,
            "stream={stream}: refused once, retried once"
        );
        assert_eq!(
            bodies[0][CACHE_OPTIONS],
            cache_options(),
            "stream={stream}: premise"
        );
        assert!(
            bodies[1].get(CACHE_OPTIONS).is_none(),
            "stream={stream}: {}",
            bodies[1]
        );
        assert_eq!(
            bodies[1][CACHE_RETENTION],
            json!("24h"),
            "stream={stream}: sibling kept"
        );
        assert_eq!(learned(&meta), vec![key(CACHE_OPTIONS)], "stream={stream}");
        let repair = &meta.field_repairs[0];
        assert_eq!(repair.member_path.as_deref(), Some(CACHE_OPTIONS));
        assert!(repair.repair_succeeded && repair.learned, "stream={stream}");

        acknowledge_meta(&router, &meta);
        let second = router
            .complete_with_options(cache_members_req(), RouterOptions::new())
            .await;

        assert!(second.result.is_ok(), "stream={stream}");
        let bodies = seat.bodies();
        assert_eq!(
            bodies.len(),
            3,
            "stream={stream}: the next request is sent once"
        );
        assert!(
            bodies[2].get(CACHE_OPTIONS).is_none(),
            "stream={stream}: {}",
            bodies[2]
        );
        assert_eq!(bodies[2][CACHE_RETENTION], json!("24h"), "stream={stream}");
        assert!(
            second.meta.field_repairs.is_empty(),
            "stream={stream}: no refusal first"
        );
    }
}

/// A repaired retry the upstream refuses again, for a reason naming no
/// field, proves nothing about the dropped member: the drop is not learned.
#[tokio::test]
async fn a_mantle_cache_member_drop_whose_retry_fails_learns_nothing() {
    let seat = mantle_seat(refuse_cache_options_then_anything);
    let router = mantle_router(&seat, "");

    let done = router
        .complete_with_options(cache_members_req(), RouterOptions::new())
        .await;

    assert!(done.result.is_err(), "the retry's refusal stands");
    assert_eq!(
        seat.calls(),
        2,
        "premise: the member was dropped and retried"
    );
    assert!(learned(&done.meta).is_empty(), "{:?}", learned(&done.meta));
    assert_eq!(router.field_verdicts().snapshot_len(), 0);
}

/// Who put the refused member on the wire decides: the client's member is
/// learned, a member an operator payload extra put there is neither learned,
/// nor reverted, nor warned about, and the refusal reaches the client.
///
/// Mutation check: drop the `ClientUnchanged` check in
/// `CarriedMemberProposer::propose` -> red on "operator extra".
#[tokio::test]
async fn only_a_member_the_client_sent_is_learned_on_mantle_responses() {
    let rows: [(&str, Respond, &str, usize, Vec<String>); 2] = [
        (
            "client member",
            refuse_cache_options,
            "",
            2,
            vec![key(CACHE_OPTIONS)],
        ),
        (
            "operator extra",
            refuse_service_tier,
            "payload_extras = { service_tier = \"priority\" }\n",
            1,
            Vec::new(),
        ),
    ];
    for (name, respond, extra, calls, expected) in rows {
        let seat = mantle_seat(respond);
        let router = mantle_router(&seat, extra);

        let (done, events) = routectl_testkit::with_capture(Box::pin(
            router.complete_with_options(cache_members_req(), RouterOptions::new()),
        ))
        .await;

        assert_eq!(seat.calls(), calls, "{name}");
        assert_eq!(done.result.is_ok(), calls == 2, "{name}");
        assert_eq!(learned(&done.meta), expected, "{name}");
        assert_eq!(
            events
                .iter()
                .filter(|event| event.message == "routectl_edit_rejected")
                .count(),
            0,
            "{name}: no edit-rejected warning",
        );
    }
}

/// Two different declared edits at the refused member's path do not keep a
/// refusal of the client's member from the learners: a member the client
/// sent unchanged is never matched against declared edits at all (only a
/// path routectl added or changed is), so no conflict arises and the member
/// is dropped and learned. On openai-responses a member refusal is also kept
/// from the declared edits by the lane's own gate, so both must fail before
/// a conflict could reach it.
///
/// Mutation check: admit `ClientUnchanged` in `attributable` AND set
/// `may_name_an_edit` to `true` for every kind in `rejected_wire_path` ->
/// red (the conflict sends the 400 to the client); either one alone stays
/// green.
#[tokio::test]
async fn two_declared_edits_at_a_client_member_do_not_keep_it_from_the_learners() {
    use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite};
    let seat = mantle_seat(refuse_cache_options);
    let router = mantle_router(&seat, "");
    let mut req = cache_members_req();
    let pointer = format!("/{CACHE_OPTIONS}");
    for site in [EditSite::OperatorPayloadExtras, EditSite::CachePlacement] {
        req.routectl_internal
            .declared_edits
            .push(DeclaredEdit::new(site, pointer.clone(), EditKind::Rewrite).expect("a pattern"));
    }

    let done = router
        .complete_with_options(req, RouterOptions::new())
        .await;

    assert!(done.result.is_ok(), "{:?}", done.result.as_ref().err());
    assert_eq!(seat.calls(), 2);
    assert_eq!(learned(&done.meta), vec![key(CACHE_OPTIONS)]);
}
