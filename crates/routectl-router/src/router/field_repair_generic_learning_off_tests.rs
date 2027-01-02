// The generic carried-member arm with the learned-capability switch off.
// An `include!`d FRAGMENT of `field_repair_generic_tests.rs`, sharing its
// seat, requests and readers.

/// The same refusal with learning off: the member is removed and the retry
/// serves exactly as with learning on, and nothing is learned or resident.
///
/// Mutation check: answer `None` from `claim_member` for a plan holding no
/// admission -> red (the refusal reaches the client).
#[tokio::test]
async fn with_learning_off_a_refused_carried_member_is_removed_and_nothing_is_learned() {
    let seat = MemberSeat::new(REFUSED_CALLER);
    let router = member_router_learning(&seat, false);

    let dispatched =
        Box::pin(router.complete_with_options(caller_req(), crate::router::RouterOptions::new()))
            .await;

    assert!(
        dispatched.result.is_ok(),
        "the retry without the member serves"
    );
    let bodies = seat.bodies();
    assert_eq!(bodies.len(), 2, "one refused attempt, one retry");
    assert_eq!(sent_part(&bodies[0])["caller"], caller(), "premise: sent");
    assert!(sent_part(&bodies[1]).get("caller").is_none());
    let [repair] = dispatched.meta.field_repairs.as_slice() else {
        panic!("exactly one repair record");
    };
    assert_eq!(repair.field_path, super::FIELD_PATH_CARRIED_MEMBER);
    assert_eq!(repair.member_path.as_deref(), Some(CALLER_PATH));
    assert!(repair.repair_succeeded && !repair.learned);
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(dispatched.meta.cleared_capabilities.is_empty());
    assert!(router.learned_capability_snapshot().is_empty());
}
