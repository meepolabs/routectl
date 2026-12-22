// The errors-by-class breakdown. Split from `tests.rs` to keep each file under
// the size ceiling; `include!`d into the same `tests` module so the helpers
// there stay in scope. All imports come from the host `tests.rs` -- do not add
// `use` lines here.

/// Insert a row with an explicit `outcome` and (nullable) `resolved_class`
/// so the errors-by-class breakdown's classify/NULL paths are testable.
/// `model` is fixed so the group key is `(provider, upstream, alias)`.
#[allow(clippy::too_many_arguments)]
fn insert_class_row(
    db: &UsageDb,
    request_id: &str,
    ts_start: i64,
    provider: &str,
    upstream: &str,
    alias: &str,
    outcome: &str,
    resolved_class: Option<&str>,
) {
    db.conn()
        .execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, model, provider, upstream, stream, outcome, \
             latency_ms, tool_count, msg_count, attempt_count, fallback_count, \
             resolved_class) \
             VALUES (?1, ?1, ?2, 'openai', 'req-model', ?3, 'm', ?4, ?5, 0, ?6, 5, \
             0, 0, 1, 0, ?7)",
            rusqlite::params![
                ts_start,
                request_id,
                alias,
                provider,
                upstream,
                outcome,
                resolved_class,
            ],
        )
        .expect("insert class row");
}

#[test]
fn errors_by_class_sums_to_errors_per_group_and_at_totals() {
    use std::collections::HashMap;

    // Arrange: two groups with a mix of ok / client_disconnect (excluded)
    // and classified / NULL-class error rows.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    // Group A (pa, ua): 4 errors across 3 classes incl. an unclassified.
    insert_class_row(&db, "a-ok", 100, "pa", "ua", "al", "ok", None);
    insert_class_row(
        &db,
        "a-cd",
        105,
        "pa",
        "ua",
        "al",
        "client_disconnect",
        None,
    );
    insert_class_row(
        &db,
        "a-e1",
        110,
        "pa",
        "ua",
        "al",
        "upstream_error",
        Some("http-5xx"),
    );
    insert_class_row(
        &db,
        "a-e2",
        120,
        "pa",
        "ua",
        "al",
        "upstream_error",
        Some("http-5xx"),
    );
    insert_class_row(&db, "a-e3", 130, "pa", "ua", "al", "gate_blocked", None);
    insert_class_row(
        &db,
        "a-e4",
        140,
        "pa",
        "ua",
        "al",
        "upstream_error",
        Some("timeout"),
    );
    // Group B (pb, ub): 1 classified error.
    insert_class_row(
        &db,
        "b-e1",
        150,
        "pb",
        "ub",
        "al",
        "upstream_error",
        Some("rate-limited"),
    );

    // Act
    let agg = aggregate(&db, 0, 1000).expect("aggregate");
    let breakdown = errors_by_class(&db, 0, 1000).expect("errors_by_class");

    // Assert: per-group class counts sum EXACTLY to that group's errors.
    let mut per_group: HashMap<GroupKey, i64> = HashMap::new();
    for (key, _class, count) in &breakdown {
        *per_group.entry(key.clone()).or_default() += *count;
    }
    for row in &agg {
        let class_sum = per_group.get(&row.key).copied().unwrap_or(0);
        assert_eq!(
            class_sum, row.errors,
            "group {:?} class sum {class_sum} != errors {}",
            row.key, row.errors
        );
    }
    // Group A breakdown: http-5xx=2, unclassified=1, timeout=1.
    let a_key = agg
        .iter()
        .find(|r| r.key.provider.as_deref() == Some("pa"))
        .expect("group A")
        .key
        .clone();
    let a_classes: std::collections::BTreeMap<String, i64> = breakdown
        .iter()
        .filter(|(k, _, _)| *k == a_key)
        .map(|(_, c, n)| (c.clone(), *n))
        .collect();
    assert_eq!(a_classes.get("http-5xx"), Some(&2));
    assert_eq!(a_classes.get("unclassified"), Some(&1));
    assert_eq!(a_classes.get("timeout"), Some(&1));

    // Totals: the breakdown sums to the summed errors across all groups.
    let total_errors: i64 = agg.iter().map(|r| r.errors).sum();
    let total_breakdown: i64 = breakdown.iter().map(|(_, _, n)| *n).sum();
    assert_eq!(total_breakdown, total_errors);
    assert_eq!(total_breakdown, 5);
}

#[test]
fn errors_by_class_empty_window_returns_no_rows() {
    // Arrange: an ok row and a client_disconnect row (neither is an error),
    // plus an out-of-window error row.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_class_row(&db, "ok", 100, "p", "u", "a", "ok", None);
    insert_class_row(&db, "cd", 110, "p", "u", "a", "client_disconnect", None);
    insert_class_row(
        &db,
        "out",
        5,
        "p",
        "u",
        "a",
        "upstream_error",
        Some("http-5xx"),
    );

    // Act: window [100, 1000) has zero qualifying error rows.
    let breakdown = errors_by_class(&db, 100, 1000).expect("errors_by_class");

    // Assert
    assert!(breakdown.is_empty());
}

#[test]
fn errors_by_class_searches_the_error_rows_index() {
    // The breakdown must search its window through the partial covering
    // index over error rows alone, not degrade to a full table scan or a
    // per-row table lookup.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    for i in 0..64 {
        insert_class_row(
            &db,
            &format!("e{i}"),
            100 + i,
            "p",
            "u",
            "a",
            "upstream_error",
            Some("http-5xx"),
        );
    }

    for (name, sql) in [
        ("unbucketed", ERRORS_BY_CLASS_SQL),
        ("bucketed", ERRORS_BY_CLASS_BUCKETED_SQL),
    ] {
        let mut stmt = db
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare explain");
        let mut binds: Vec<Box<dyn rusqlite::ToSql>> = vec![
            Box::new(0_i64),
            Box::new(1000_i64),
            Box::new(None::<String>),
            Box::new(None::<String>),
            Box::new(i64::MAX),
            Box::new(None::<String>),
        ];
        if stmt.parameter_count() == 8 {
            binds.push(Box::new(100_i64));
            binds.push(Box::new(0_i64));
        }
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(binds.iter()), |row| {
                row.get::<_, String>(3)
            })
            .expect("query explain")
            .collect::<Result<Vec<_>, _>>()
            .expect("collect explain");

        assert!(
            plan.iter()
                .any(|d| d.contains("SEARCH requests USING COVERING INDEX idx_requests_errors ")),
            "{name} breakdown query must search idx_requests_errors alone; plan was {plan:?}"
        );
    }
}

#[test]
fn cancelled_rows_stay_out_of_errors_and_the_class_breakdown() {
    // Arrange: one group holding every outcome class; the cancelled row
    // carries a resolved class so a breakdown that admitted it would show it.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_class_row(&db, "ok", 100, "p", "u", "a", "ok", None);
    insert_class_row(
        &db,
        "err",
        110,
        "p",
        "u",
        "a",
        "upstream_error",
        Some("http-5xx"),
    );
    insert_class_row(&db, "cd", 120, "p", "u", "a", "client_disconnect", None);
    insert_class_row(&db, "cx", 130, "p", "u", "a", "cancelled", Some("timeout"));

    // Act
    let agg = aggregate(&db, 0, 1000).expect("aggregate");
    let breakdown = errors_by_class(&db, 0, 1000).expect("errors_by_class");

    // Assert: 4 = 1 ok + 1 error + 1 client_disconnect + 1 cancelled, and the
    // breakdown is exactly the one upstream_error.
    assert_eq!(agg.len(), 1);
    let row = &agg[0];
    assert_eq!(
        (
            row.requests,
            row.ok,
            row.errors,
            row.client_disconnect_total,
            row.cancelled_total,
        ),
        (4, 1, 1, 1, 1)
    );
    let classes: Vec<(&str, i64)> = breakdown
        .iter()
        .map(|(_, class, count)| (class.as_str(), *count))
        .collect();
    assert_eq!(classes, vec![("http-5xx", 1)]);
    let class_sum: i64 = breakdown.iter().map(|(_, _, n)| *n).sum();
    assert_eq!(class_sum, row.errors);
}

/// Insert a streaming row under an explicit `seat`, with an outcome, a
/// resolved class and a first-byte time, so the seat-keyed side reads are
/// exercisable on one provider.
fn insert_seat_row(
    db: &UsageDb,
    request_id: &str,
    seat: Option<&str>,
    outcome: &str,
    resolved_class: Option<&str>,
    ttfb_ms: i64,
) {
    db.conn()
        .execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, model, provider, upstream, stream, outcome, \
             latency_ms, ttfb_ms, tool_count, msg_count, attempt_count, \
             fallback_count, resolved_class, seat) \
             VALUES (100, 100, ?1, 'openai', 'req-model', 'al', 'm', 'pa', 'ua', 1, \
             ?2, 50, ?3, 0, 0, 1, 0, ?4, ?5)",
            rusqlite::params![request_id, outcome, ttfb_ms, resolved_class, seat],
        )
        .expect("insert seat row");
}

#[test]
fn error_class_rows_carry_the_seat_of_their_fine_group() {
    use std::collections::{BTreeMap, HashMap};

    // Arrange: one provider, two seats plus a pre-seat row; each seat has
    // errors and a streaming success.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_row(
        &db,
        "a-e1",
        Some("pa"),
        "upstream_error",
        Some("http-5xx"),
        1,
    );
    insert_seat_row(&db, "a-e2", Some("pa"), "gate_blocked", None, 2);
    insert_seat_row(&db, "a-ok", Some("pa"), "ok", None, 11);
    insert_seat_row(
        &db,
        "b-e1",
        Some("pa#two"),
        "upstream_error",
        Some("timeout"),
        3,
    );
    insert_seat_row(&db, "b-ok", Some("pa#two"), "ok", None, 22);
    insert_seat_row(&db, "n-ok", None, "ok", None, 33);

    // Act
    let agg = aggregate(&db, 0, 1000).expect("aggregate");
    let breakdown = errors_by_class(&db, 0, 1000).expect("errors_by_class");

    // Assert: every class row matches a fine row by key, and per key the
    // classes sum to that fine row's errors.
    let mut classes: HashMap<GroupKey, BTreeMap<String, i64>> = HashMap::new();
    for (key, class, count) in breakdown {
        *classes.entry(key).or_default().entry(class).or_default() += count;
    }
    assert_eq!(agg.len(), 3, "one fine row per seat");
    for row in &agg {
        let row_classes = classes.remove(&row.key).unwrap_or_default();
        assert_eq!(
            row_classes.values().sum::<i64>(),
            row.errors,
            "seat {:?}",
            row.key.seat
        );
    }
    assert!(classes.is_empty(), "unmatched class rows: {classes:?}");
}
