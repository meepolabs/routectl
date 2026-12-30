// How a row's terminal outcome and chain position reach the grouped figures,
// read as one slice and as four. `include!`d into the `tests` module of
// `grouped_tests.rs` so the fixtures there stay in scope. All imports come
// from the host file -- do not add `use` lines here.

/// Every persisted outcome at the first chain position and at a later one,
/// each under its own model label.
const OUTCOMES_BY_POSITION: [(&str, &str, i64); 12] = [
    ("ok first", "ok", 0),
    ("ok later", "ok", 2),
    ("upstream_error first", "upstream_error", 0),
    ("upstream_error later", "upstream_error", 2),
    ("timeout first", "timeout", 0),
    ("timeout later", "timeout", 2),
    ("gate_blocked first", "gate_blocked", 0),
    ("gate_blocked later", "gate_blocked", 2),
    ("client_disconnect first", "client_disconnect", 0),
    ("client_disconnect later", "client_disconnect", 2),
    ("cancelled first", "cancelled", 0),
    ("cancelled later", "cancelled", 2),
];

/// `fallback_served` counts a request that succeeded at a later chain position,
/// once however deep it went. Any other outcome there, and every outcome at
/// the first position, counts nothing.
#[test]
fn fallback_served_counts_only_successes_past_the_first_position() {
    // Arrange: three rows in each of the four slices.
    let (_dir, mut db) = open_db();
    for (i, (label, outcome, fallback_count)) in OUTCOMES_BY_POSITION.into_iter().enumerate() {
        insert(
            &db,
            &Fixture {
                request_id: label,
                ts_start: i as i64 * SLICE_WIDTH_MS / 3,
                model: Some(label),
                outcome,
                fallback_count,
                ..Fixture::default()
            },
        );
    }

    for slices in [1, 4] {
        // Act
        let result = read(&mut db, &sliced_spec(GroupDim::Model), &forced(slices));

        // Assert
        for (label, _, _) in OUTCOMES_BY_POSITION {
            assert_eq!(
                group(&result, label).metrics.fallback_served,
                i64::from(label == "ok later"),
                "{label}, {slices} slices"
            );
        }
        assert_eq!(result.totals.fallback_served, 1, "{slices} slices");
        assert_eq!(result.totals.ok, 2, "{slices} slices");
        assert_eq!(result.totals.requests, 12, "{slices} slices");
    }
}

/// `(label, outcome, model recorded, (ok, errors, client_disconnect_total,
/// cancelled_total, not_sent_total), client_disconnect_pre_dispatch)`.
type OutcomeRow = (
    &'static str,
    &'static str,
    bool,
    (i64, i64, i64, i64, i64),
    i64,
);

/// Every persisted outcome lands in exactly one of the five counts, and the
/// pre-dispatch count is a part of the disconnect count, never a sixth bucket.
#[test]
fn every_outcome_lands_in_exactly_one_of_the_five_counts() {
    // Arrange
    let rows: [OutcomeRow; 8] = [
        ("ok", "ok", true, (1, 0, 0, 0, 0), 0),
        ("upstream error", "upstream_error", true, (0, 1, 0, 0, 0), 0),
        ("timeout", "timeout", true, (0, 1, 0, 0, 0), 0),
        ("gate blocked", "gate_blocked", true, (0, 0, 0, 0, 1), 0),
        ("hangup", "client_disconnect", true, (0, 0, 1, 0, 0), 0),
        (
            "early hangup",
            "client_disconnect",
            false,
            (0, 0, 1, 0, 0),
            1,
        ),
        ("cancelled", "cancelled", true, (0, 0, 0, 1, 0), 0),
        ("early cancel", "cancelled", false, (0, 0, 0, 1, 0), 0),
    ];
    let (_dir, mut db) = open_db();
    for (i, (label, outcome, has_model, _, _)) in rows.into_iter().enumerate() {
        insert(
            &db,
            &Fixture {
                request_id: label,
                ts_start: i as i64 * SLICE_WIDTH_MS / 2,
                provider: Some(label),
                model: has_model.then_some("m1"),
                outcome,
                ..Fixture::default()
            },
        );
    }

    for slices in [1, 4] {
        // Act
        let result = read(&mut db, &sliced_spec(GroupDim::Provider), &forced(slices));

        // Assert
        for (label, _, _, (ok, errors, disconnects, cancelled, not_sent), pre_dispatch) in rows {
            let m = &group(&result, label).metrics;
            assert_eq!(
                outcome_counts(m),
                (1, ok, errors, disconnects, cancelled, not_sent),
                "{label}, {slices} slices"
            );
            assert_eq!(
                m.client_disconnect_pre_dispatch, pre_dispatch,
                "{label}, {slices} slices"
            );
        }
        assert_eq!(outcome_counts(&result.totals), (8, 1, 2, 2, 2, 1));
        assert_eq!(result.totals.client_disconnect_pre_dispatch, 1);
    }
}
