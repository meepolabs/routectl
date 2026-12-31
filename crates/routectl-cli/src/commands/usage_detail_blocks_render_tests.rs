// Render-layer tests for the set of `--detail` blocks as a whole: which ones
// print over a ledger that carries every advisory column, and which recorded
// values print nowhere. `include!`d into the same `tests` module as its
// siblings, so `temp_db`, `cost_config`, `zone`, `fixed_now`, ... are in
// scope. All imports come from the enclosing `usage_tests.rs`; do not add
// `use` lines here.

/// The advisory trim and shadow columns: filled by earlier releases, and
/// printed by no `--detail` block.
const UNREPORTED_COLUMNS: [&str; 10] = [
    "would_trim_tokens",
    "would_trim_break_even_k",
    "would_trim_k_floor",
    "would_trim_shadow_misfire",
    "would_trim_dedup_tokens",
    "would_trim_supersession_tokens",
    "would_trim_path_units",
    "would_trim_path_extractable",
    "would_trim_recorder_version",
    "would_trim_context_fraction",
];

/// Twelve streamed turns, one a second, in the hour before `fixed_now`:
/// sessions `s-0`/`s-1`/`s-2` on models `m`/`a`/`b`. Every row fills every
/// advisory column. `s-0` carries the caller's own markers, `s-1` an emitted marker and `s-2` the
/// skip decision only older versions wrote.
fn seed_dense_detail_ledger(db: &UsageDb) {
    let base = unix_ms(fixed_now()) - 3_600_000;
    for i in 0..12_i64 {
        let lane = i % 3;
        let decision = match lane {
            0 => routectl_core::cache_decision::CALLER_SUPPLIED,
            1 => routectl_core::cache_decision::AUTO_EMITTED,
            _ => routectl_core::cache_decision::AUTO_SKIPPED_K_BELOW_BREAK_EVEN,
        };
        let reduction = if i % 2 == 0 {
            "applied"
        } else {
            "skipped:nothing-to-strip"
        };
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, model, provider, upstream, provider_kind, session_id, \
                 stream, outcome, latency_ms, ttfb_ms, tool_count, msg_count, attempt_count, \
                 fallback_count, input_tokens, output_tokens, cache_read, cache_write_tokens, \
                 operation, probe, cache_front_decision, cache_terminal_decision, \
                 prefix_epoch_event, reduction_decision, reduction_strings_compressed, \
                 reduction_strings_skipped, reduction_strings_rejected, reduction_bytes_saved, \
                 would_trim_tokens, would_trim_break_even_k, would_trim_k_floor, \
                 would_trim_shadow_misfire, would_trim_dedup_tokens, \
                 would_trim_supersession_tokens, would_trim_path_units, \
                 would_trim_path_extractable, would_trim_recorder_version, \
                 would_trim_context_fraction) \
                 VALUES (?1, ?1 + 500, ?2, 'anthropic', 'req-model', 'al', ?3, 'paid', \
                 'up-paid', 'anthropic-api', ?4, 1, 'ok', 500, 100, 0, 0, 1, 0, 5000, 40, 100, \
                 0, 'inference', 0, ?5, ?5, ?6, ?7, 2, 1, 0, 4000, 30000, 2.0, ?8, ?9, 7000, \
                 5000, 4, 3, 1, 0.5)",
                rusqlite::params![
                    base + i * 1_000,
                    format!("dense-{i}"),
                    ["m", "a", "b"][usize::try_from(lane).expect("small index")],
                    format!("s-{lane}"),
                    decision,
                    lane,
                    reduction,
                    [1.0, 3.0][usize::try_from(i % 2).expect("small index")],
                    i % 2,
                ],
            )
            .expect("insert dense detail row");
    }
}

fn detail_output(db: &mut UsageDb, window: WindowFlag) -> String {
    let args = UsageArgs {
        window,
        since: None,
        until: None,
        by: None,
        detail: true,
        db: None,
    };
    build_output(
        db,
        &cost_config(),
        &no_prices(),
        &args,
        &zone(),
        fixed_now(),
    )
    .expect("usage output builds")
}

#[test]
fn detail_prints_nothing_for_recorded_trim_and_shadow_values() {
    // Arrange
    let (_dir, _path, mut db) = temp_db();
    seed_dense_detail_ledger(&db);
    for column in UNREPORTED_COLUMNS {
        let filled: i64 = db
            .conn()
            .query_row(&format!("SELECT COUNT({column}) FROM requests"), [], |r| {
                r.get(0)
            })
            .expect("count column");
        assert_eq!(filled, 12, "the ledger must hold {column} values");
    }

    // Act: the same ledger with the values, then without them.
    let with_values = detail_output(&mut db, WindowFlag::None);
    let cleared = UNREPORTED_COLUMNS.map(|c| format!("{c} = NULL")).join(", ");
    db.conn()
        .execute(&format!("UPDATE requests SET {cleared}"), [])
        .expect("clear columns");
    let without_values = detail_output(&mut db, WindowFlag::None);

    // Assert
    assert_eq!(with_values, without_values);
    for word in ["would-trim", "near-lossless", "shadow", "advisory"] {
        assert!(!with_values.contains(word), "{word:?} in: {with_values}");
    }
}

#[cfg(unix)]
#[test]
fn detail_prints_every_other_block_in_order_over_a_dense_ledger() {
    // Arrange
    let (_dir, _path, mut db) = temp_db();
    seed_dense_detail_ledger(&db);

    // Act
    let out = detail_output(&mut db, WindowFlag::All);
    let blocks: Vec<&str> = out
        .lines()
        .skip_while(|l| !l.starts_with("latency:"))
        .take_while(|l| !l.starts_with("legend:"))
        .collect();

    // Assert
    assert_eq!(
        blocks,
        [
            "latency: TTFT p50 100ms / p90 100ms / p99 100ms (streaming)  |  throughput 100 tok/s  \
             |  100% streaming",
            "latency: end-to-end p50 500ms / p90 500ms / p99 500ms (every request sent)",
            "reduction: 12 reqs decided  |  applied=6 skipped:nothing-to-strip=6",
            "  saved 48K bytes (~12K est tokens, bytes/4)  |  strings compressed=24 skipped=12",
            "  validity: counts observed, not a rate -- a ratio or cost claim needs the service's \
             usage-channel dropped_full / dropped_closed / write_errors counters flat across the \
             window",
            "cache-breakpoints: front 4/12 emitted  |  terminal 4/12 emitted",
            "  prefix-epoch: 12 classified, stable=4 rewritten=4 reseeded=4",
            "cache hit 2%",
            "client disconnects: 0 (0 pre-dispatch)",
            "cancelled: 0",
            "not sent: 0",
            "walk: request-caused failures=0  |  excluded endpoint=0 model=0 target=0 probe-run=0",
        ]
    );
    assert!(!out.contains("withheld"), "{out}");
}

#[test]
fn a_legacy_skip_row_counts_as_a_cache_decision_and_gets_no_section_of_its_own() {
    // Arrange: a third of the ledger holds the skip decision only older
    // versions wrote, each row with a session, a provider kind and a model.
    let (_dir, _path, mut db) = temp_db();
    seed_dense_detail_ledger(&db);
    let legacy: i64 = db
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM requests WHERE cache_front_decision = ?1 \
             AND cache_terminal_decision = ?1 AND session_id IS NOT NULL \
             AND provider_kind IS NOT NULL AND model IS NOT NULL",
            [routectl_core::cache_decision::AUTO_SKIPPED_K_BELOW_BREAK_EVEN],
            |r| r.get(0),
        )
        .expect("count legacy rows");
    assert_eq!(legacy, 4, "the ledger must hold legacy skip rows");

    // Act
    let out = detail_output(&mut db, WindowFlag::All);

    // Assert: 12 decided includes the 4 legacy rows, and neither the blocks
    // nor the legend names them.
    assert!(
        out.contains("cache-breakpoints: front 4/12 emitted  |  terminal 4/12 emitted"),
        "{out}"
    );
    for word in ["suppressed", "below-break-even", "session="] {
        assert!(!out.contains(word), "{word:?} in: {out}");
    }
}

/// A multi-window report is its rendered windows and the legend, with and
/// without `--detail`.
#[test]
fn the_output_is_the_window_blocks_and_legend_alone() {
    // Arrange
    let (_dir, _path, mut db) = temp_db();
    seed_dense_detail_ledger(&db);
    let config = cost_config();
    let windows = [
        (WindowFlag::Today, "== today =="),
        (WindowFlag::ThisWeek, "== this week =="),
        (WindowFlag::ThisMonth, "== this month =="),
        (WindowFlag::All, "== all time =="),
    ];
    for detail in [false, true] {
        let mut expected: Vec<String> = windows
            .iter()
            .map(|(flag, title)| {
                let window = ReportWindow {
                    title: (*title).to_owned(),
                    bounds: window_bounds(&zone(), *flag, fixed_now()),
                    now_ms: unix_ms(fixed_now()),
                };
                let report =
                    build_window_report(&mut db, &config, &no_prices(), window, None, detail)
                        .expect("window report");
                render_report(&report, &zone())
            })
            .collect();
        if let Some(last) = expected.last_mut() {
            last.push_str(LEGEND);
            last.push('\n');
        }
        let args = UsageArgs {
            window: WindowFlag::None,
            since: None,
            until: None,
            by: None,
            detail,
            db: None,
        };

        // Act
        let out = build_output(&mut db, &config, &no_prices(), &args, &zone(), fixed_now())
            .expect("usage output builds");

        // Assert
        assert_eq!(out, expected.join("\n"), "detail={detail}");
    }
}
