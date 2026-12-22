// The per-window aggregate metrics (generation window, presence counts,
// stream counts, TTFBs). Split from `tests.rs` to keep each file under the
// size ceiling; `include!`d into the same `tests` module so the helpers there
// stay in scope. All imports come from the host `tests.rs` -- do not add `use`
// lines here.

#[test]
fn aggregate_gen_window_only_counts_streaming_ok_rows_with_ttfb() {
    // Arrange: one qualifying streaming-ok row, plus rows that the
    // predicate must exclude (non-stream, error, NULL ttfb, latency<=ttfb).
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    // Qualifying: stream, ok, ttfb=100, latency=500 -> gen window 400.
    insert_full_row(
        &db,
        "g1",
        100,
        1,
        "ok",
        Some(100),
        500,
        Some(40),
        None,
        None,
    );
    // Non-stream row excluded.
    insert_full_row(
        &db,
        "g2",
        110,
        0,
        "ok",
        Some(100),
        500,
        Some(40),
        None,
        None,
    );
    // Error row excluded.
    insert_full_row(
        &db,
        "g3",
        120,
        1,
        "upstream_error",
        Some(100),
        500,
        Some(40),
        None,
        None,
    );
    // NULL ttfb excluded.
    insert_full_row(&db, "g4", 130, 1, "ok", None, 500, Some(40), None, None);
    // latency <= ttfb excluded.
    insert_full_row(
        &db,
        "g5",
        140,
        1,
        "ok",
        Some(500),
        500,
        Some(40),
        None,
        None,
    );

    // Act
    let rows = aggregate(&db, 0, 1000).expect("aggregate");

    // Assert: only the first row contributes to the generation window.
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].gen_window_ms, 400);
    assert_eq!(rows[0].gen_output_tokens, 40);
}

#[test]
fn aggregate_presence_counts_distinguish_null_from_reported_zero() {
    // Arrange: one row reasoning=0 (reported), one row reasoning=NULL.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_full_row(
        &db,
        "p1",
        100,
        1,
        "ok",
        Some(10),
        50,
        Some(1),
        Some(0),
        Some(5),
    );
    insert_full_row(&db, "p2", 110, 1, "ok", Some(10), 50, Some(1), None, None);

    // Act
    let rows = aggregate(&db, 0, 1000).expect("aggregate");

    // Assert: COUNT(col) ignores the NULL row -> 1, not 2.
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reasoning_present, 1);
    assert_eq!(rows[0].cache_read_present, 1);
    assert_eq!(rows[0].reasoning_tokens, 0);
}

#[test]
fn aggregate_stream_count_sums_streaming_flag() {
    // Arrange: two streaming rows, one non-stream row.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    insert_full_row(&db, "c1", 100, 1, "ok", Some(10), 50, Some(1), None, None);
    insert_full_row(&db, "c2", 110, 1, "ok", Some(10), 50, Some(1), None, None);
    insert_full_row(&db, "c3", 120, 0, "ok", Some(10), 50, Some(1), None, None);

    // Act
    let rows = aggregate(&db, 0, 1000).expect("aggregate");

    // Assert
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].stream_count, 2);
    assert_eq!(rows[0].ttfb_count, 3);
    assert_eq!(rows[0].sum_ttfb_ms, 30);
}
