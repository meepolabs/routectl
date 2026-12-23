//! Tests for the copy of the ledger made before a schema step runs.

use super::*;
use rusqlite::types::Value;
use std::time::Duration;
use tempfile::TempDir;
use tracing_test::traced_test;

/// The version before the current one.
const PREVIOUS: i64 = SCHEMA_VERSION - 1;

/// 2026-12-08T10:15:00Z, the base clock for tests that pin copy names.
const BASE_SECS: u64 = 1_796_724_900;

fn at(offset_secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(BASE_SECS + offset_secs)
}

const fn no_prepare(_dst: &Connection) -> rusqlite::Result<()> {
    Ok(())
}

/// Runs on the copy's connection before the backup starts.
type PrepareCopy = fn(&Connection) -> rusqlite::Result<()>;

/// `open` with the copy's clock pinned and a hook on the copy.
fn open_at(path: &Path, now: SystemTime, prepare: PrepareCopy) -> Result<UsageDb, OpenError> {
    open_with(
        path,
        &Attempt {
            now,
            reached: &|stage, conn| match stage {
                Stage::CopyOpened => prepare(conn),
                _ => Ok(()),
            },
            ..Attempt::default()
        },
    )
}

/// A per-row step that prepares a ledger path or its directory.
type Seed = dyn Fn(&Path);

fn temp_db_path() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    (dir, path)
}

fn user_version_of(path: &Path) -> i64 {
    let conn = Connection::open(path).expect("raw open");
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version")
}

fn covering_index_sql(conn: &Connection) -> String {
    conn.query_row(
        "SELECT sql FROM sqlite_master WHERE name = 'idx_requests_agg'",
        [],
        |r| r.get(0),
    )
    .expect("covering index")
}

/// Every `requests` row, rowid first, in rowid order.
fn requests_contents(conn: &Connection) -> Vec<Vec<Value>> {
    let mut stmt = conn
        .prepare("SELECT rowid, * FROM requests ORDER BY rowid")
        .expect("prepare");
    let width = stmt.column_count();
    stmt.query_map([], |r| (0..width).map(|i| r.get::<_, Value>(i)).collect())
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("contents")
}

/// Lower a current-schema file to the previous version, exactly as the
/// previous binary left it: its covering index, both stamps at `PREVIOUS`.
fn stamp_previous(path: &Path) {
    let conn = Connection::open(path).expect("raw open");
    crate::migrate::v24_tests::restore_v23_index(&conn);
    conn.execute_batch(&format!(
        "UPDATE meta SET value = '{PREVIOUS}' WHERE key = 'schema_version';
         PRAGMA user_version = {PREVIOUS};"
    ))
    .expect("stamp previous");
}

/// A closed previous-version ledger with three `requests` rows whose rowids
/// have a gap (1 and 3), so a renumbering copy would show.
fn previous_ledger(path: &Path) {
    drop(open(path).expect("open fresh"));
    let conn = Connection::open(path).expect("raw open");
    for id in ["row-a", "row-b", "row-c"] {
        conn.execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, stream, outcome, latency_ms, tool_count, msg_count, \
             attempt_count, fallback_count) \
             VALUES (1, 2, ?1, 'anthropic', 'm', 'a', 0, 'ok', 5, 0, 1, 1, 0)",
            [id],
        )
        .expect("row");
    }
    conn.execute("DELETE FROM requests WHERE request_id = 'row-b'", [])
        .expect("gap");
    drop(conn);
    stamp_previous(path);
}

/// File names in `dir` that end in `.bak`, sorted.
fn bak_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| Path::new(n).extension().is_some_and(|e| e == "bak"))
        .collect();
    names.sort();
    names
}

/// Regular files in `dir` whose name contains `.partial`.
fn partial_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry"))
        .filter(|e| e.file_type().expect("type").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".partial"))
        .collect()
}

fn copy_name(from: i64, stamp: &str) -> String {
    copy_name_of("usage.db", from, stamp)
}

fn copy_name_of(ledger: &str, from: i64, stamp: &str) -> String {
    format!("{ledger}.pre-v{from}-{stamp}.bak")
}

/// Every entry in `dir` except the ledger called `ledger` and its sidecars,
/// sorted.
fn entries_beside(dir: &Path, ledger: &str) -> Vec<String> {
    let own = [
        ledger.to_owned(),
        format!("{ledger}-wal"),
        format!("{ledger}-shm"),
    ];
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|n| !own.contains(n))
        .collect();
    names.sort();
    names
}

/// A v20 ledger, as a v20 binary leaves it: a previous-version ledger with
/// the v21 cache-write columns, the v21 and v22 indexes and the v23 table
/// gone and both stamps at 20.
fn v20_ledger(path: &Path) {
    previous_ledger(path);
    let conn = Connection::open(path).expect("raw open");
    conn.execute_batch(
        "DROP INDEX idx_requests_agg;
         DROP INDEX idx_requests_errors;
         DROP INDEX idx_requests_quota_seat;
         DROP INDEX idx_requests_cache_write_ts_start;
         DROP TABLE account_readings;
         ALTER TABLE requests DROP COLUMN cache_write_tokens;
         ALTER TABLE requests DROP COLUMN cache_write_lifetimes;
         UPDATE meta SET value = '20' WHERE key = 'schema_version';
         PRAGMA user_version = 20;",
    )
    .expect("stamp v20");
}

/// The schema version in the name of `name` when it is a copy of `ledger`.
fn copy_version_of(name: &str, ledger: &str) -> Option<i64> {
    copy_stamp_of(name, ledger)?;
    let rest = name.strip_prefix(ledger)?.strip_prefix(".pre-v")?;
    rest.split_once('-')?.0.parse().ok()
}

/// The rule the restore text states for a release that supports
/// `supported`, as it appears in the text.
fn restore_rule(supported: i64) -> String {
    format!(
        "whose <N> is {supported} or lower. If such a copy is there, take the one with \
         the highest <N> (if two share that <N>, the one with the later UTC time)"
    )
}

/// The copy of `ledger` among `names` that the restore text's rule selects
/// for a release that supports `supported`: the highest `<N>` at most
/// `supported`, then the later stamp.
fn copy_the_rule_selects(names: &[String], ledger: &str, supported: i64) -> Option<String> {
    names
        .iter()
        .filter_map(|n| {
            let version = copy_version_of(n, ledger).filter(|v| *v <= supported)?;
            Some(((version, copy_stamp_of(n, ledger)?), n))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, n)| n.clone())
}

/// The copy of `ledger` among `names` with the latest stamp, version aside.
fn copy_with_the_latest_stamp(names: &[String], ledger: &str) -> Option<String> {
    names
        .iter()
        .filter_map(|n| Some((copy_stamp_of(n, ledger)?, n)))
        .max_by(|a, b| a.0.cmp(b.0))
        .map(|(_, n)| n.clone())
}

/// Lift the closed ledger at `path` past this binary's schema, as a newer
/// release would leave it.
fn stamp_newer(path: &Path) {
    Connection::open(path)
        .expect("raw")
        .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))
        .expect("bump");
}

#[test]
fn copy_is_made_only_for_a_ledger_below_the_current_version() {
    // Each row: (name, seed the file, expected `.bak` count, open succeeds).
    let fresh = |_: &Path| {};
    let current = |p: &Path| drop(open(p).expect("seed current"));
    let previous = |p: &Path| previous_ledger(p);
    let newer = |p: &Path| {
        drop(open(p).expect("seed"));
        Connection::open(p)
            .expect("raw")
            .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))
            .expect("bump");
    };
    let cases: [(&str, &Seed, usize, bool); 4] = [
        ("fresh file", &fresh, 0, true),
        ("current file", &current, 0, true),
        ("previous file", &previous, 1, true),
        ("newer file", &newer, 0, false),
    ];

    for (name, seed, want_copies, want_ok) in cases {
        // Arrange
        let (dir, path) = temp_db_path();
        seed(&path);

        // Act
        let result = open(&path);

        // Assert
        assert_eq!(result.is_ok(), want_ok, "{name}: open result");
        drop(result);
        assert_eq!(bak_names(dir.path()).len(), want_copies, "{name}: copies");
    }
}

#[test]
fn existing_previous_ledger_open_leaves_one_verified_copy() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let rows_before = requests_contents(&Connection::open(&path).expect("raw"));
    assert_eq!(rows_before.len(), 2, "premise: two rows with a rowid gap");

    // Act
    let db = open_at(&path, at(0), no_prepare).expect("open");

    // Assert
    assert_eq!(
        bak_names(dir.path()),
        vec![copy_name(PREVIOUS, "20261208T101500Z")]
    );
    assert_eq!(partial_files(dir.path()), Vec::<String>::new());
    let copy = dir.path().join(copy_name(PREVIOUS, "20261208T101500Z"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&copy).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "copy mode");
    }
    let copy_conn = Connection::open(&copy).expect("open copy");
    let quick: String = copy_conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .expect("quick_check");
    assert_eq!(quick, "ok");
    let mode: String = copy_conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .expect("journal_mode");
    assert_eq!(mode, "wal");
    let copy_version: i64 = copy_conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(copy_version, PREVIOUS);
    assert_eq!(requests_contents(&copy_conn), rows_before);
    let source_version: i64 = db
        .conn()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(source_version, SCHEMA_VERSION);
}

#[test]
#[traced_test]
fn copy_aside_logs_one_info_line_naming_the_path() {
    // Arrange
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let copy = dir.path().join(copy_name(PREVIOUS, "20261208T101500Z"));

    // Act
    drop(open_at(&path, at(0), no_prepare).expect("open"));

    // Assert
    let path_field = format!("path={}", copy.display());
    let from_field = format!("from_version={PREVIOUS}");
    let to_field = format!("to_version={SCHEMA_VERSION}");
    logs_assert(|lines: &[&str]| {
        let hits: Vec<&&str> = lines
            .iter()
            .filter(|l| l.contains("copied usage db aside"))
            .collect();
        match hits.as_slice() {
            [line]
                if line.contains(" INFO ")
                    && line.contains(&path_field)
                    && line.contains(&from_field)
                    && line.contains(&to_field) =>
            {
                Ok(())
            }
            other => Err(format!("want one INFO line with the fields, got {other:?}")),
        }
    });
}

#[test]
fn copy_failure_refuses_and_changes_nothing() {
    // Each row: (name, set the failure up, the seam, phrases the message
    // must carry beyond the directory and "not upgraded").
    let no_room = |_: &Path| {};
    let partial_is_a_directory = |dir: &Path| {
        let partial = dir.join(format!(
            "{}.partial",
            copy_name(PREVIOUS, "20261208T101500Z")
        ));
        std::fs::create_dir(partial).expect("plant directory");
    };
    let fill_destination: PrepareCopy = |dst| {
        dst.pragma_update_and_check(None, "max_page_count", 1, |r| r.get::<_, i64>(0))
            .map(|_| ())
    };
    let cases: [(&str, &Seed, PrepareCopy, [&str; 2]); 2] = [
        (
            "no room",
            &no_room,
            fill_destination,
            ["no room", "is free, then restart"],
        ),
        (
            "partial path is a directory",
            &partial_is_a_directory,
            no_prepare,
            [
                "could not create usage.db.pre-v",
                "fix the cause and restart",
            ],
        ),
    ];

    for (name, set_up, prepare, phrases) in cases {
        // Arrange: a closed ledger and three prior copies, so a prune would
        // have one to remove.
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        let prior = [
            copy_name(PREVIOUS - 2, "20250101T000000Z"),
            copy_name(PREVIOUS - 1, "20250201T000000Z"),
            copy_name(PREVIOUS - 1, "20250301T000000Z"),
        ];
        for (i, prior_name) in prior.iter().enumerate() {
            std::fs::write(dir.path().join(prior_name), format!("prior-{i}")).expect("prior");
        }
        set_up(dir.path());
        let ledger_bytes = std::fs::read(&path).expect("read ledger");

        // Act
        let result = open_at(&path, at(0), prepare);

        // Assert
        let err = result
            .err()
            .unwrap_or_else(|| panic!("{name}: open must fail"));
        assert_eq!(
            matches!(err, OpenError::NoRoomForCopy { .. }),
            name == "no room",
            "{name}: {err:?}"
        );
        let message = err.to_string();
        let dir_text = dir.path().display().to_string();
        for phrase in [
            dir_text.as_str(),
            "not upgraded",
            "usage is not being recorded",
        ]
        .into_iter()
        .chain(phrases)
        {
            assert!(message.contains(phrase), "{name}: {phrase:?} in {message}");
        }
        assert_eq!(std::fs::read(&path).expect("read"), ledger_bytes, "{name}");
        assert_eq!(user_version_of(&path), PREVIOUS, "{name}: version");
        assert_eq!(partial_files(dir.path()), Vec::<String>::new(), "{name}");
        for (i, prior_name) in prior.iter().enumerate() {
            let content = std::fs::read_to_string(dir.path().join(prior_name)).expect("prior");
            assert_eq!(content, format!("prior-{i}"), "{name}: {prior_name}");
        }
    }
}

#[test]
fn retention_keeps_newest_two_and_spares_lookalikes() {
    // Arrange: decoys carry a FUTURE timestamp, so one that the pattern
    // wrongly matched would take a keep slot and push out a real copy.
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let future = "20991231T235959Z";
    let decoy_files = [
        "usage.db.bak".to_owned(),
        format!("usage.db.pre-v{PREVIOUS}-x.bak"),
        format!("other.db.pre-v{PREVIOUS}-{future}.bak"),
        format!("usage.db.pre-v{PREVIOUS}-{future}.bak.old"),
        copy_name(PREVIOUS, "20991331T000000Z"),
        copy_name(PREVIOUS, "20991232T000000Z"),
        copy_name(PREVIOUS, "20990230T000000Z"),
        copy_name(PREVIOUS, "20991231T240000Z"),
        copy_name(PREVIOUS, "20991231T236000Z"),
        copy_name(PREVIOUS, "20991231T235960Z"),
    ];
    for decoy in &decoy_files {
        std::fs::write(dir.path().join(decoy), "decoy").expect("decoy");
    }
    let decoy_dir = dir.path().join(copy_name(PREVIOUS, future));
    std::fs::create_dir(&decoy_dir).expect("decoy dir");
    let stale_partial = dir.path().join(format!(
        "{}.partial",
        copy_name(PREVIOUS, "20200101T000000Z")
    ));
    std::fs::write(&stale_partial, "stale").expect("stale partial");

    // Act: three upgrades at distinct times.
    for offset in [0, 60, 120] {
        drop(open_at(&path, at(offset), no_prepare).expect("open"));
        stamp_previous(&path);
    }

    // Assert
    let decoy_dir_name = copy_name(PREVIOUS, future);
    let real: Vec<String> = bak_names(dir.path())
        .into_iter()
        .filter(|n| !decoy_files.contains(n) && *n != decoy_dir_name)
        .collect();
    assert_eq!(
        real,
        vec![
            copy_name(PREVIOUS, "20261208T101600Z"),
            copy_name(PREVIOUS, "20261208T101700Z"),
        ]
    );
    for decoy in &decoy_files {
        let content = std::fs::read_to_string(dir.path().join(decoy)).expect("decoy survives");
        assert_eq!(content, "decoy", "{decoy} untouched");
    }
    assert!(decoy_dir.is_dir(), "matching directory survives");
    assert!(!stale_partial.exists(), "stale partial removed");
}

#[test]
fn restore_spans_restart() {
    // Arrange: upgrade a previous ledger, then write a current-only row.
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let raw = Connection::open(&path).expect("raw");
    let rows_before = requests_contents(&raw);
    let index_before = covering_index_sql(&raw);
    drop(raw);
    let db = open(&path).expect("upgrade");
    assert_ne!(covering_index_sql(db.conn()), index_before, "premise");
    db.conn()
        .execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, stream, outcome, latency_ms, tool_count, msg_count, \
             attempt_count, fallback_count) \
             VALUES (9, 9, 'after-upgrade', 'anthropic', 'm', 'a', 0, 'ok', 5, 0, 1, 1, 0)",
            [],
        )
        .expect("row written after the upgrade");
    drop(db);
    let copies = bak_names(dir.path());
    assert_eq!(copies.len(), 1, "premise: one copy");

    // Act: the restore steps, on a stopped daemon.
    std::fs::rename(dir.path().join(&copies[0]), &path).expect("restore");
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(&path, suffix);
        if sidecar.exists() {
            std::fs::remove_file(sidecar).expect("delete sidecar");
        }
    }

    // Assert: a plain open (the previous binary's view) sees the old ledger.
    let plain = Connection::open(&path).expect("plain open");
    let version: i64 = plain
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, PREVIOUS);
    assert_eq!(requests_contents(&plain), rows_before);
    assert_eq!(covering_index_sql(&plain), index_before);
    drop(plain);

    // Assert: the current binary upgrades it again and copies it again.
    let again = open(&path).expect("upgrade again");
    let version: i64 = again
        .conn()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);
    drop(again);
    assert_eq!(bak_names(dir.path()).len(), 1, "a new copy");
}

#[test]
fn restoring_beside_the_newer_wal_reads_the_newer_schema() {
    // Arrange: grow the upgraded file, which rewrites the page that holds the
    // version, and save the WAL before the close checkpoints it.
    let (dir, path) = temp_db_path();
    previous_ledger(&path);
    let db = open(&path).expect("upgrade");
    db.conn()
        .execute(
            "INSERT INTO meta (key, value) VALUES ('bulk', hex(zeroblob(20000)))",
            [],
        )
        .expect("grow");
    let wal = sidecar_path(&path, "-wal");
    let saved_wal = std::fs::read(&wal).expect("read wal");
    assert!(!saved_wal.is_empty(), "premise: the WAL holds the version");
    drop(db);
    let copies = bak_names(dir.path());

    // Act: restore the copy but put the newer WAL back beside it.
    std::fs::rename(dir.path().join(&copies[0]), &path).expect("restore");
    let shm = sidecar_path(&path, "-shm");
    if shm.exists() {
        std::fs::remove_file(shm).expect("delete shm");
    }
    std::fs::write(&wal, saved_wal).expect("put wal back");

    // Assert
    assert_eq!(user_version_of(&path), SCHEMA_VERSION);
}

#[test]
fn prune_keeps_the_copy_just_published_whatever_its_stamp() {
    // Each row: (name, ledger file name, files already beside the ledger,
    // every entry expected beside it afterwards). The new copy is stamped
    // `now`; a day ahead stands for a clock that was set back since.
    let now = "20261208T101500Z";
    let day_ahead = "20261209T101500Z";
    let day_ahead_later = "20261209T101600Z";
    let ahead = |ledger: &str| {
        vec![
            copy_name_of(ledger, PREVIOUS - 1, day_ahead),
            copy_name_of(ledger, PREVIOUS - 1, day_ahead_later),
        ]
    };
    let kept_ahead = |ledger: &str| {
        let mut names = vec![
            copy_name_of(ledger, PREVIOUS - 1, day_ahead_later),
            copy_name_of(ledger, PREVIOUS, now),
        ];
        names.sort();
        names
    };
    let lookalikes = vec![
        "usage.db.bak".to_owned(),
        copy_name(PREVIOUS, "20991331T000000Z"),
        format!("other.db.pre-v{PREVIOUS}-{day_ahead}.bak"),
    ];
    let mut lookalikes_kept = lookalikes.clone();
    lookalikes_kept.push(copy_name(PREVIOUS, now));
    lookalikes_kept.sort();
    let cases: Vec<(&str, &str, Vec<String>, Vec<String>)> = vec![
        (
            "clock set back, default name",
            "usage.db",
            ahead("usage.db"),
            kept_ahead("usage.db"),
        ),
        (
            "clock set back, custom name",
            "ledger.sqlite",
            ahead("ledger.sqlite"),
            kept_ahead("ledger.sqlite"),
        ),
        (
            "clock set back, name with a space and dots",
            "my usage.v2.db",
            ahead("my usage.v2.db"),
            kept_ahead("my usage.v2.db"),
        ),
        (
            "equal stamps",
            "usage.db",
            vec![copy_name(PREVIOUS - 2, now), copy_name(PREVIOUS - 1, now)],
            vec![copy_name(PREVIOUS - 1, now), copy_name(PREVIOUS, now)],
        ),
        (
            "no other copy",
            "usage.db",
            vec![],
            vec![copy_name(PREVIOUS, now)],
        ),
        ("only lookalikes", "usage.db", lookalikes, lookalikes_kept),
    ];

    for (name, ledger, existing, want) in cases {
        // Arrange
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join(ledger);
        previous_ledger(&path);
        for file in &existing {
            std::fs::write(dir.path().join(file), "existing").expect("existing");
        }

        // Act
        drop(open_at(&path, at(0), no_prepare).expect("open"));

        // Assert
        assert_eq!(entries_beside(dir.path(), ledger), want, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn prune_keeps_the_copy_just_published_for_a_non_utf8_ledger_name() {
    use std::os::unix::ffi::OsStrExt;

    // Arrange: two copies stamped a day ahead of the new one. Copy names
    // carry the ledger name as shown, invalid bytes replaced.
    let dir = TempDir::new().expect("tempdir");
    let path = dir
        .path()
        .join(std::ffi::OsStr::from_bytes(b"usage-\xff.db"));
    previous_ledger(&path);
    let shown = "usage-\u{fffd}.db";
    for stamp in ["20261209T101500Z", "20261209T101600Z"] {
        std::fs::write(
            dir.path().join(copy_name_of(shown, PREVIOUS - 1, stamp)),
            "existing",
        )
        .expect("existing");
    }

    // Act
    drop(open_at(&path, at(0), no_prepare).expect("open"));

    // Assert
    assert_eq!(
        bak_names(dir.path()),
        vec![
            copy_name_of(shown, PREVIOUS - 1, "20261209T101600Z"),
            copy_name_of(shown, PREVIOUS, "20261208T101500Z"),
        ]
    );
}

#[test]
fn version_too_new_names_the_ledger_file_and_its_sidecars() {
    // Rows: every opener on the default name and on a custom one.
    type Opener = fn(&Path) -> Result<UsageDb, OpenError>;
    let openers: [(&str, Opener); 3] = [
        ("open", |p| open(p)),
        ("open_readonly", |p| open_readonly(p)),
        ("open_readonly_fastfail", |p| open_readonly_fastfail(p)),
    ];

    for ledger in ["usage.db", "ledger.sqlite"] {
        for (opener_name, opener) in openers {
            // Arrange
            let row = format!("{ledger} via {opener_name}");
            let dir = TempDir::new().expect("tempdir");
            let path = dir.path().join(ledger);
            drop(open(&path).expect("seed"));
            stamp_newer(&path);

            // Act
            let err = opener(&path)
                .err()
                .unwrap_or_else(|| panic!("{row}: open must fail"));

            // Assert
            match &err {
                OpenError::VersionTooNew { path: named, .. } => {
                    assert_eq!(*named, path.display().to_string(), "{row}");
                }
                other => panic!("{row}: want VersionTooNew, got {other:?}"),
            }
            let message = err.to_string();
            let dir_text = dir.path().display().to_string();
            let wanted = [
                "newer than supported".to_owned(),
                format!("stop routectl and look in {dir_text} for copies named"),
                format!("{ledger}.pre-v<N>-<UTC time>.bak whose <N> is"),
                restore_rule(SCHEMA_VERSION),
                format!("replace {ledger} with it, delete {ledger}-wal and {ledger}-shm"),
                "start the previous routectl again".to_owned(),
                format!("leave {ledger}, {ledger}-wal and {ledger}-shm as they are"),
                format!("supports schema {}", SCHEMA_VERSION + 1),
            ];
            for phrase in &wanted {
                assert!(message.contains(phrase), "{row}: {phrase:?} in {message}");
            }
            if ledger != "usage.db" {
                assert!(!message.contains("usage.db"), "{row}: {message}");
            }
        }
    }
}

#[test]
fn migrate_version_too_new_names_no_file() {
    // Arrange: a connection that does not know its file.
    let (_dir, path) = temp_db_path();
    drop(open(&path).expect("seed"));
    stamp_newer(&path);
    let conn = Connection::open(&path).expect("raw");

    // Act
    let message = migrate_to_current(&conn, 0)
        .err()
        .map(|e| e.to_string())
        .unwrap_or_default();

    // Assert
    assert!(
        message.contains("for copies named <ledger>.pre-v<N>"),
        "{message}"
    );
    assert!(
        message.contains("<ledger>-wal and <ledger>-shm"),
        "{message}"
    );
    assert!(!message.contains("usage.db"), "{message}");
}

#[test]
fn restore_after_a_skipped_version_upgrade_finds_the_copy_the_text_names() {
    // Arrange: a v20 ledger upgraded straight to the current version, then
    // lifted past it as a later release would leave it.
    let (dir, path) = temp_db_path();
    v20_ledger(&path);
    let rows_before = requests_contents(&Connection::open(&path).expect("raw"));
    drop(open_at(&path, at(0), no_prepare).expect("upgrade"));
    stamp_newer(&path);

    // Act: the text this binary shows for the newer file.
    let message = open(&path).err().map(|e| e.to_string()).unwrap_or_default();

    // Assert: the text's rule picks out an existing copy, and no copy is
    // named for the supported version.
    assert!(message.contains(&restore_rule(SCHEMA_VERSION)), "{message}");
    let copies = bak_names(dir.path());
    let matching: Vec<&String> = copies
        .iter()
        .filter(|n| copy_version_of(n, "usage.db").is_some_and(|v| v <= SCHEMA_VERSION))
        .collect();
    assert_eq!(matching, vec![&copy_name(20, "20261208T101500Z")]);
    assert_eq!(
        copy_the_rule_selects(&copies, "usage.db", SCHEMA_VERSION).as_ref(),
        Some(matching[0])
    );
    let supported_infix = format!(".pre-v{SCHEMA_VERSION}-");
    assert!(
        !copies.iter().any(|n| n.contains(&supported_infix)),
        "{copies:?}"
    );

    // Act: follow the steps; this binary stands in for the previous release.
    std::fs::rename(dir.path().join(matching[0]), &path).expect("put the copy back");
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(&path, suffix);
        if sidecar.exists() {
            std::fs::remove_file(sidecar).expect("delete sidecar");
        }
    }
    assert_eq!(
        user_version_of(&path),
        20,
        "the file put back is the v20 one"
    );
    let reopened = open_at(&path, at(60), no_prepare).expect("open the file put back");

    // Assert: it migrates the copy forward itself and keeps every row.
    let version: i64 = reopened
        .conn()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(version, SCHEMA_VERSION);
    let width = rows_before[0].len();
    let rows_after: Vec<Vec<Value>> = requests_contents(reopened.conn())
        .into_iter()
        .map(|row| row[..width].to_vec())
        .collect();
    assert_eq!(rows_after, rows_before);
}

#[test]
fn restore_rule_selects_the_highest_version_before_the_later_stamp() {
    // Each row: (name, copy already beside the ledger, copy the rule must
    // select, whether the latest stamp alone would select another copy). The
    // ledger is upgraded from the previous version at `now`, so the copy just
    // made is `pre-v<PREVIOUS>-<now>`; the release going back supports
    // `PREVIOUS`.
    let now = "20261208T101500Z";
    let just_made = copy_name(PREVIOUS, now);
    let cases = [
        (
            "clock set back: an older version carries the later stamp",
            copy_name(PREVIOUS - 1, "20261209T101500Z"),
            just_made.clone(),
            true,
        ),
        (
            "two copies of the same version: the later stamp",
            copy_name(PREVIOUS, "20261207T101500Z"),
            just_made.clone(),
            false,
        ),
    ];

    for (name, existing, want, stamp_alone_differs) in cases {
        // Arrange
        let (dir, path) = temp_db_path();
        previous_ledger(&path);
        std::fs::write(dir.path().join(&existing), "existing").expect("existing");
        drop(open_at(&path, at(0), no_prepare).expect("upgrade"));
        let copies = bak_names(dir.path());
        assert_eq!(
            copies.len(),
            2,
            "{name}: premise, both copies kept: {copies:?}"
        );
        assert_eq!(
            copy_with_the_latest_stamp(&copies, "usage.db").as_ref() != Some(&want),
            stamp_alone_differs,
            "{name}: premise, {copies:?}"
        );

        // Act: the text the release going back shows for the upgraded file.
        let message = OpenError::VersionTooNew {
            path: path.display().to_string(),
            found: SCHEMA_VERSION,
            supported: PREVIOUS,
        }
        .to_string();

        // Assert: the text states the rule, the rule selects the copy just
        // made, and that copy is the previous-version ledger.
        assert!(
            message.contains(&restore_rule(PREVIOUS)),
            "{name}: {message}"
        );
        let selected = copy_the_rule_selects(&copies, "usage.db", PREVIOUS);
        assert_eq!(selected.as_ref(), Some(&want), "{name}");
        assert_eq!(user_version_of(&dir.path().join(&want)), PREVIOUS, "{name}");
    }
}

#[test]
fn restore_text_names_an_absolute_directory_for_a_relative_ledger_path() {
    // Each row: (name, ledger path, directory the text must name).
    let cwd = std::env::current_dir().expect("current dir");
    let elsewhere = TempDir::new().expect("tempdir");
    let cases = [
        ("bare file name", PathBuf::from("usage.db"), cwd.clone()),
        (
            "relative parent",
            PathBuf::from("data/usage.db"),
            cwd.join("data"),
        ),
        (
            "relative path with spaces",
            PathBuf::from("my data/usage ledger.db"),
            cwd.join("my data"),
        ),
        (
            "absolute path",
            elsewhere.path().join("usage.db"),
            elsewhere.path().to_path_buf(),
        ),
    ];

    for (name, ledger, want_dir) in cases {
        // Act
        let text = restore_steps(Some(&ledger), SCHEMA_VERSION + 1, SCHEMA_VERSION);

        // Assert
        assert!(want_dir.is_absolute(), "{name}: premise");
        let file = ledger.file_name().expect("file name").to_string_lossy();
        let phrase = format!(
            "look in {} for copies named {file}.pre-v",
            want_dir.display()
        );
        assert!(text.contains(&phrase), "{name}: {phrase:?} in {text}");
    }
}

#[path = "db_restore_text_tests.rs"]
mod restore_text;

#[path = "db_upgrade_tests.rs"]
mod upgrade;

#[path = "db_upgrade_process_tests.rs"]
mod process;
