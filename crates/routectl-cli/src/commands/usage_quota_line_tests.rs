// What one quota line says about the reading behind it: its age, the reset of
// the window its percentage measures, a missing part, and a later row without
// a reading. `include!`d into `usage_tests.rs`, so these compile into THAT
// module and its helpers stay in scope; all imports live in the host file --
// do not add `use` lines here.

/// 2027-01-15 08:00, 09:00 and 10:00 UTC.
const GENERAL_RESET_S: i64 = 1_800_000_000;
const ALL_WINDOW_RESETS: &str =
    r#"{"5h-reset":"1800003600","7d-reset":"1800007200","7d-utilization":"0.47"}"#;

/// A reading of `anthropic#a` at `ts_start`, 64% used, with every window's
/// reset known.
fn insert_full_reading(db: &UsageDb, request_id: &str, ts_start: i64) {
    insert_quota_row(
        db,
        request_id,
        ts_start,
        "allowed",
        0.64,
        "none",
        GENERAL_RESET_S,
    );
    set_quota_source(
        db,
        request_id,
        Some("anthropic-api"),
        Some(ALL_WINDOW_RESETS),
    );
}

fn set_quota_source(
    db: &UsageDb,
    request_id: &str,
    provider_kind: Option<&str>,
    extras: impl rusqlite::ToSql,
) {
    let changed = db
        .conn()
        .execute(
            "UPDATE requests SET provider_kind = ?2, quota_extras = ?3 WHERE request_id = ?1",
            rusqlite::params![request_id, provider_kind, extras],
        )
        .expect("set the quota source");
    assert_eq!(changed, 1);
}

fn quota_output(db: &mut UsageDb, range: Option<(&str, &str)>) -> String {
    let args = UsageArgs {
        window: if range.is_some() {
            WindowFlag::None
        } else {
            WindowFlag::All
        },
        since: range.map(|(since, _)| since.to_string()),
        until: range.map(|(_, until)| until.to_string()),
        by: None,
        detail: false,
        db: None,
    };
    build_output(
        db,
        &anthropic_a_and_codex(),
        &no_prices(),
        &args,
        &LocalZone::utc(),
        fixed_now(),
    )
    .expect("usage output")
}

fn quota_lines(db: &mut UsageDb, range: Option<(&str, &str)>) -> Vec<String> {
    quota_output(db, range)
        .lines()
        .filter(|l| l.starts_with("quota["))
        .map(str::to_string)
        .collect()
}

/// The age runs from the reading to now, whatever range the report covers.
#[test]
fn a_quota_line_prints_the_age_of_its_reading() {
    let now_ms = unix_ms(fixed_now());
    for (age_ms, age) in [(60_000, "1 min"), (300 * 86_400_000, "300 days")] {
        for range in [None, Some(("2026-06-01", "2026-06-05"))] {
            // Arrange
            let (_dir, _path, mut db) = temp_db();
            insert_full_reading(&db, "q", now_ms - age_ms);

            // Act
            let lines = quota_lines(&mut db, range);

            // Assert
            assert_eq!(
                lines,
                [format!(
                    "quota[anthropic#a]: status=allowed utilization=64% overage_status=none \
                     reset=2027-01-15 09:00 read={age} ago"
                )],
                "{age} {range:?}"
            );
        }
    }
}

/// The general reset is known in every row, so a line that prints `-` shows
/// that it was not used in place of the missing one.
#[test]
fn a_quota_line_prints_only_the_reset_of_the_window_it_measures() {
    let anthropic = Some("anthropic-api");
    let five_hour = "2027-01-15 09:00";
    let recorded = "2027-01-15 08:00";
    let rows = [
        ("own reset", anthropic, Some(ALL_WINDOW_RESETS), five_hour),
        (
            "other window only",
            anthropic,
            Some(r#"{"7d-reset":"1800007200"}"#),
            "-",
        ),
        ("no extras", anthropic, None, "-"),
        ("empty text", anthropic, Some(""), "-"),
        (
            "cut-off JSON",
            anthropic,
            Some(r#"{"5h-reset":"18000"#),
            "-",
        ),
        ("not an object", anthropic, Some(r#"["5h-reset"]"#), "-"),
        ("null reset", anthropic, Some(r#"{"5h-reset":null}"#), "-"),
        ("word reset", anthropic, Some(r#"{"5h-reset":"soon"}"#), "-"),
        (
            "negative reset",
            anthropic,
            Some(r#"{"5h-reset":"-5"}"#),
            "-",
        ),
        (
            "reset past the calendar",
            anthropic,
            Some(r#"{"5h-reset":"9223372036854775807"}"#),
            "-",
        ),
        (
            "slot family",
            Some("openai-responses"),
            Some(ALL_WINDOW_RESETS),
            recorded,
        ),
        (
            "slot family, no extras",
            Some("openai-responses"),
            None,
            recorded,
        ),
        ("other kind", Some("gemini"), Some(ALL_WINDOW_RESETS), "-"),
        ("no kind", None, Some(ALL_WINDOW_RESETS), "-"),
    ];
    for (name, kind, extras, expected) in rows {
        // Arrange
        let (_dir, _path, mut db) = temp_db();
        insert_full_reading(&db, "q", 1000);
        set_quota_source(&db, "q", kind, extras);

        // Act
        let lines = quota_lines(&mut db, None);

        // Assert
        assert_eq!(lines.len(), 1, "{name}: {lines:?}");
        assert!(
            lines[0].contains(&format!(" reset={expected} ")),
            "{name}: {lines:?}"
        );
    }
}

/// The column has no type of its own, so bytes that are not text can sit in it.
#[test]
fn extras_that_are_not_text_leave_the_report_readable() {
    // Arrange
    let (_dir, _path, mut db) = temp_db();
    insert_full_reading(&db, "q", 1000);
    set_quota_source(&db, "q", Some("anthropic-api"), vec![0xff_u8, 0x00]);

    // Act
    let lines = quota_lines(&mut db, None);

    // Assert
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(" reset=- "), "{lines:?}");
}

/// Each part a reading lacks prints its own placeholder, and a row with
/// neither a status nor a utilization is no reading at all.
#[test]
fn a_quota_line_marks_each_missing_part() {
    let rows = [
        (
            "no utilization",
            (Some("allowed"), None),
            Some("status=allowed utilization=-"),
        ),
        (
            "an observed zero",
            (None, Some(0.0)),
            Some("status=unknown utilization=0%"),
        ),
        ("resets alone", (None, None), None),
    ];
    let ts_start = unix_ms(fixed_now()) - 60_000;
    for (name, (status, utilization), expected) in rows {
        // Arrange
        let (_dir, _path, mut db) = temp_db();
        insert_seat_quota_row(
            &db,
            "q",
            ts_start,
            Some("anthropic#a"),
            status,
            utilization,
            None,
            Some(GENERAL_RESET_S),
        );
        set_quota_source(&db, "q", Some("anthropic-api"), Some(ALL_WINDOW_RESETS));

        // Act
        let lines = quota_lines(&mut db, None);

        // Assert
        let expected: Vec<String> = expected
            .map(|parts| {
                format!(
                    "quota[anthropic#a]: {parts} overage_status=- \
                     reset=2027-01-15 09:00 read=1 min ago"
                )
            })
            .into_iter()
            .collect();
        assert_eq!(lines, expected, "{name}");
    }
}

/// The ledger keys a reading by the seat label alone, so a reading stays on
/// the line, at its own age, while later rows under the label carry none (as
/// after a new login under the same label); a later reading replaces it.
#[test]
fn an_earlier_reading_keeps_its_age_until_its_label_has_a_newer_one() {
    // Arrange
    let now_ms = unix_ms(fixed_now());
    let (_dir, _path, mut db) = temp_db();
    insert_quota_row(
        &db,
        "before",
        now_ms - 3 * 86_400_000,
        "allowed",
        0.9,
        "none",
        GENERAL_RESET_S,
    );
    insert_seat_quota_row(
        &db,
        "silent",
        now_ms - 2 * 3_600_000,
        Some("anthropic#a"),
        None,
        None,
        None,
        None,
    );

    // Act
    let while_silent = quota_lines(&mut db, None);
    insert_quota_row(
        &db,
        "after",
        now_ms - 5 * 60_000,
        "allowed",
        0.1,
        "none",
        GENERAL_RESET_S,
    );
    let after_reading = quota_lines(&mut db, None);

    // Assert
    for (lines, utilization, age) in [
        (while_silent, "utilization=90% ", " read=3 days ago"),
        (after_reading, "utilization=10% ", " read=5 min ago"),
    ] {
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains(utilization), "{lines:?}");
        assert!(lines[0].ends_with(age), "{lines:?}");
    }
}

#[test]
fn the_legend_calls_the_quota_line_a_recorded_reading() {
    // Arrange
    let (_dir, _path, mut db) = temp_db();

    // Act
    let out = quota_output(&mut db, None);

    // Assert
    let words = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        words.contains("quota = the last recorded reading for that account name, not a live check"),
        "{out}"
    );
}
