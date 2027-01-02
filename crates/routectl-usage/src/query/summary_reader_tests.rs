// The per-seat-quota and earliest-timestamp readers, plus the read-only-open
// equivalence pins. Split from `tests.rs` to keep each file under the size
// ceiling; `include!`d into the same `tests` module so the helpers there stay
// in scope. All imports come from the host `tests.rs` -- do not add `use`
// lines here.

#[test]
fn latest_quota_by_seat_returns_the_newest_row_per_seat() {
    // Arrange: two rows for seatA (old + new) and one for seatB.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "a-old",
        100,
        Some("seatA"),
        Some("anthropic-api"),
        Some("active"),
        Some(0.10),
        Some(5_000),
    );
    insert_seat_quota_row(
        &db,
        "a-new",
        200,
        Some("seatA"),
        Some("anthropic-api"),
        Some("throttled"),
        Some(0.90),
        Some(9_000),
    );
    insert_seat_quota_row(
        &db,
        "b-only",
        150,
        Some("seatB"),
        Some("codex"),
        None,
        Some(0.16),
        Some(1_786_210_114),
    );
    // A non-quota row must be ignored entirely.
    insert_row(
        &db, "plain", 300, "m", "p", "u", "a", "ok", None, None, 1, None,
    );

    // Act
    let snaps = latest_quota_by_seat(&db).expect("query");

    // Assert: one snapshot per seat, seatA resolved to its newer row.
    assert_eq!(snaps.len(), 2);
    let a = find_seat(&snaps, Some("seatA"));
    assert_eq!(a.ts_start, 200);
    assert_eq!(a.status.as_deref(), Some("throttled"));
    assert_eq!(a.utilization, Some(0.90));
    assert_eq!(a.reset, Some(9_000));
    assert_eq!(a.provider_kind.as_deref(), Some("anthropic-api"));
    let b = find_seat(&snaps, Some("seatB"));
    assert_eq!(b.ts_start, 150);
    assert_eq!(b.provider_kind.as_deref(), Some("codex"));
}

#[test]
fn latest_quota_by_seat_breaks_a_ts_start_tie_by_rowid() {
    // Arrange: two rows for one seat sharing a ts_start -- the later-inserted
    // row (higher rowid) is the newer snapshot.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    for (id, status) in [("tie-first", "active"), ("tie-second", "throttled")] {
        insert_seat_quota_row(
            &db,
            id,
            500,
            Some("seatA"),
            Some("anthropic-api"),
            Some(status),
            Some(0.5),
            None,
        );
    }

    // Act
    let snaps = latest_quota_by_seat(&db).expect("query");

    // Assert
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].status.as_deref(), Some("throttled"));
}

#[test]
fn latest_quota_by_seat_includes_a_utilization_only_row() {
    // Arrange: a codex-shaped row -- no status token, utilization present.
    // The widened predicate must keep it visible.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "codex-1",
        100,
        Some("codex"),
        Some("codex"),
        None,
        Some(0.16),
        Some(1_786_210_114),
    );

    // Act
    let snaps = latest_quota_by_seat(&db).expect("query");

    // Assert
    assert_eq!(snaps.len(), 1);
    assert!(snaps[0].status.is_none());
    assert_eq!(snaps[0].utilization, Some(0.16));
    assert_eq!(snaps[0].reset, Some(1_786_210_114));
}

#[test]
fn latest_quota_by_seat_includes_a_status_only_row() {
    // Arrange: an Anthropic-shaped row that reported a status token but no
    // utilization -- the predicate is an OR, so it must stay visible.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "status-only",
        100,
        Some("seatA"),
        Some("anthropic-api"),
        Some("allowed"),
        None,
        Some(9_000),
    );

    // Act
    let snaps = latest_quota_by_seat(&db).expect("query");

    // Assert
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].status.as_deref(), Some("allowed"));
    assert!(snaps[0].utilization.is_none());
    assert_eq!(snaps[0].reset, Some(9_000));
}

#[test]
fn latest_quota_by_seat_collapses_two_null_seat_rows_to_the_newest() {
    // Arrange: two pre-seat rows with different ts_start. NULL seats share a
    // single bucket, so only the newer snapshot may come back.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "null-old",
        100,
        None,
        None,
        Some("active"),
        Some(0.2),
        None,
    );
    insert_seat_quota_row(
        &db,
        "null-new",
        200,
        None,
        None,
        Some("throttled"),
        Some(0.9),
        None,
    );

    // Act
    let snaps = latest_quota_by_seat(&db).expect("query");

    // Assert
    assert_eq!(snaps.len(), 1, "NULL seats collapse to one bucket");
    assert_eq!(snaps[0].ts_start, 200);
    assert_eq!(snaps[0].status.as_deref(), Some("throttled"));
    assert_eq!(snaps[0].utilization, Some(0.9));
}

#[test]
fn latest_quota_by_seat_omits_a_row_with_neither_status_nor_utilization() {
    // Arrange: a row carrying only a reset -- no quota signal to report.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "reset-only",
        100,
        Some("seatA"),
        Some("codex"),
        None,
        None,
        Some(9_000),
    );

    // Act + Assert
    assert!(latest_quota_by_seat(&db).expect("query").is_empty());
}

#[test]
fn latest_quota_by_seat_gives_a_null_seat_row_its_own_bucket() {
    // Arrange: pre-seat history (NULL seat) alongside a seated row. The NULL
    // bucket must survive rather than being filtered or merged.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "legacy",
        100,
        None,
        None,
        Some("active"),
        Some(0.2),
        None,
    );
    insert_seat_quota_row(
        &db,
        "seated",
        200,
        Some("seatA"),
        Some("anthropic-api"),
        Some("throttled"),
        Some(0.9),
        None,
    );

    // Act
    let snaps = latest_quota_by_seat(&db).expect("query");

    // Assert
    assert_eq!(snaps.len(), 2);
    let legacy = find_seat(&snaps, None);
    assert_eq!(legacy.ts_start, 100);
    assert!(legacy.provider_kind.is_none());
    assert_eq!(find_seat(&snaps, Some("seatA")).ts_start, 200);
}

#[test]
fn latest_quota_by_seat_is_empty_when_no_quota_rows() {
    // Arrange
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_row(
        &db, "plain", 100, "m", "p", "u", "a", "ok", None, None, 1, None,
    );

    // Act + Assert
    assert!(latest_quota_by_seat(&db).expect("query").is_empty());
}

#[test]
fn latest_quota_by_seat_on_an_empty_ledger_is_empty() {
    // Arrange: a migrated ledger with zero rows.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");

    // Act + Assert
    assert!(latest_quota_by_seat(&db).expect("query").is_empty());
}

#[test]
fn earliest_ts_start_returns_the_oldest_rows_timestamp() {
    // Arrange: rows inserted out of timestamp order.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    for (id, ts) in [("b", 500), ("a", 100), ("c", 900)] {
        insert_row(&db, id, ts, "m", "p", "u", "a", "ok", None, None, 1, None);
    }

    // Act + Assert
    assert_eq!(earliest_ts_start(&db, 0).expect("query"), Some(100));
}

#[test]
fn earliest_ts_start_ignores_rows_below_the_lower_bound() {
    // Arrange: a row the caller's window excludes, plus two it includes. The
    // bound is the same inclusive one the aggregate applies, so the anchor this
    // feeds can never widen the row set.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    for (id, ts) in [("pre", -5_000), ("a", 100), ("c", 900)] {
        insert_row(&db, id, ts, "m", "p", "u", "a", "ok", None, None, 1, None);
    }

    // Act + Assert
    assert_eq!(earliest_ts_start(&db, 0).expect("query"), Some(100));
    assert_eq!(earliest_ts_start(&db, 500).expect("query"), Some(900));
    assert_eq!(
        earliest_ts_start(&db, -10_000).expect("query"),
        Some(-5_000)
    );
}

#[test]
fn earliest_ts_start_on_an_empty_ledger_is_absent_rather_than_an_error() {
    // Arrange: `MIN` over zero rows is a single NULL row, not an absent row, so
    // this must not read as a missing-row failure.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");

    // Act + Assert
    assert_eq!(earliest_ts_start(&db, 0).expect("query"), None);
}

#[test]
fn aggregate_over_readonly_open_matches_seeded_results() {
    // Arrange: seed via the read-write open, then drop it so the file is
    // read through the real CLI path (open_readonly).
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_row(
        &db,
        "ro-a1",
        100,
        "m1",
        "pa",
        "ua",
        "al",
        "ok",
        Some(10),
        Some(20),
        5,
        None,
    );
    insert_row(
        &db,
        "ro-a2",
        110,
        "m1",
        "pa",
        "ua",
        "al",
        "upstream_error",
        None,
        None,
        15,
        None,
    );
    drop(db);

    // Act: read via the read-only open path.
    let ro = open_readonly(&path).expect("open readonly");
    let rows = aggregate(&ro, 0, 1000).expect("aggregate");

    // Assert
    assert_eq!(rows.len(), 1);
    let a = find_row(&rows, "pa", "ua");
    assert_eq!(a.requests, 2);
    assert_eq!(a.ok, 1);
    assert_eq!(a.errors, 1);
    assert_eq!(a.input_tokens, 10);
    assert_eq!(a.output_tokens, 20);
    assert_eq!(a.key.alias, "al");
}

#[test]
fn latest_quota_by_seat_over_readonly_open_matches_seeded_results() {
    // Arrange: seed quota rows for one seat, then drop the writer.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_seat_quota_row(
        &db,
        "ro-q-old",
        100,
        Some("seatA"),
        Some("anthropic-api"),
        Some("active"),
        Some(0.10),
        Some(5_000),
    );
    insert_seat_quota_row(
        &db,
        "ro-q-new",
        200,
        Some("seatA"),
        Some("anthropic-api"),
        Some("throttled"),
        Some(0.90),
        Some(9_000),
    );
    drop(db);

    // Act
    let ro = open_readonly(&path).expect("open readonly");
    let snaps = latest_quota_by_seat(&ro).expect("query");

    // Assert: same per-seat resolution the read-write path returns.
    assert_eq!(snaps.len(), 1);
    let snap = find_seat(&snaps, Some("seatA"));
    assert_eq!(snap.ts_start, 200);
    assert_eq!(snap.status.as_deref(), Some("throttled"));
    assert_eq!(snap.utilization, Some(0.90));
    assert_eq!(snap.reset, Some(9_000));
}
