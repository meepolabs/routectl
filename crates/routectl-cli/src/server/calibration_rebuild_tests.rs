//! Tests for the calibration startup warm: the migrating-open ordering, the
//! wire-upstream key (whatever nickname recorded a row), agreement with live
//! admission, the row-cap warning, and the failed-read posture.

use crate::server::test_support::drain_usage_writer_strict;
use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_auth::{MemoryStore, SecretStore};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry};
use routectl_usage::{CHANNEL_CAPACITY, UsageWriter, open};
use tempfile::TempDir;

use super::*;
use crate::server::build_router_from_config;

/// The nickname the tests' resolved-model table declares, and the DIFFERENT
/// upstream wire id it maps to. Two distinct strings is the whole point: the
/// lane is the wire id, so a row's nickname must not decide its admission.
const NICKNAME: &str = "opus-lane";
const WIRE_ID: &str = "claude-opus-4-5-20251101";
const PROVIDER_KIND: &str = "openai-compat";

/// A router whose resolved-model table holds exactly `NICKNAME`, mapped to a
/// different upstream wire id.
async fn router_with_one_lane(tmp: &TempDir) -> Router {
    // A file:// credential ref rather than an inline one: the model builder
    // refuses `literal:` outright, and an env:// ref would force every test
    // here to serialize on the process environment.
    let key_path = tmp.path().join("api-key");
    std::fs::write(&key_path, b"test-key").expect("write key file");
    // The auth layer refuses a group- or world-readable secret file.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))
            .expect("restrict key file");
    }
    let mut providers = BTreeMap::new();
    providers.insert(
        "p1".to_string(),
        ProviderEntry::openai_compat(
            "https://example.invalid/v1",
            format!("file://{}", key_path.display()),
        ),
    );
    let mut models = BTreeMap::new();
    models.insert(
        NICKNAME.to_string(),
        ModelEntry::new("p1".to_string(), WIRE_ID.to_string()),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".to_string(), AliasValue::Single(NICKNAME.to_string()));
    let mut config = Config {
        providers,
        models,
        aliases,
        ..Config::default()
    };
    config.usage.db_path = tmp.path().join("router-usage.db");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("build router")
}

fn temp_db_path() -> (TempDir, PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    (dir, path)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_millis() as i64
}

/// Insert one evidence row directly, so the reader's mapping and the query's
/// admission filters can be exercised against a real read-only open. The row
/// is recorded under the served nickname `NICKNAME` and sent as `upstream`.
#[allow(clippy::too_many_arguments)]
fn insert_evidence_row(
    db: &routectl_usage::UsageDb,
    request_id: &str,
    ts_start: i64,
    session_id: Option<&str>,
    provider_kind: &str,
    upstream: &str,
    estimated: Option<i64>,
    prompt: Option<i64>,
    outcome: &str,
) {
    db.conn()
        .execute(
            "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
             requested_model, alias, model, upstream, provider_kind, session_id, stream, \
             outcome, latency_ms, tool_count, msg_count, attempt_count, fallback_count, \
             calib_estimated_tokens, calib_prompt_tokens) \
             VALUES (?1, ?1, ?2, 'openai', 'fast', 'fast', ?3, ?4, ?5, ?6, 0, ?7, 5, 0, 0, 1, 0, \
             ?8, ?9)",
            rusqlite::params![
                ts_start,
                request_id,
                NICKNAME,
                upstream,
                provider_kind,
                session_id,
                outcome,
                estimated,
                prompt,
            ],
        )
        .expect("insert evidence row");
}

/// Seed enough balanced evidence sent as `upstream` for one lane to clear
/// the reduction's sample and cohort floors, all carrying the same ratio.
fn seed_balanced_lane(db: &routectl_usage::UsageDb, upstream: &str, prompt: i64) {
    let base = now_ms();
    for i in 0..9 {
        insert_evidence_row(
            db,
            &format!("{upstream}-r{i}"),
            base - i64::from(9 - i),
            Some(&format!("caller-{}", i % 3)),
            PROVIDER_KIND,
            upstream,
            Some(10_000),
            Some(prompt),
            "ok",
        );
    }
}

/// How many request rows a ledger holds, so a filter test can distinguish
/// "the row was never written" from "the query refused it".
fn row_count(path: &Path) -> i64 {
    let db = open(path).expect("open ledger");
    db.conn()
        .query_row("SELECT COUNT(*) FROM requests", [], |row| row.get(0))
        .expect("count rows")
}

#[tokio::test]
async fn a_restart_recovers_the_factor_the_previous_process_had_learned() {
    // Arrange: a ledger holding one lane's worth of evidence, sent as the
    // wire id the live path records.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    seed_balanced_lane(&db, WIRE_ID, 12_000);
    drop(db);
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    // Act
    let summary = warm_calibration_from_ledger(&path, &router);

    // Assert: every seeded row was admitted and the lane came back
    // calibrated. The exact factor the same evidence reduces to is pinned in
    // the router crate, where the reduction lives.
    assert_eq!(summary.rows_loaded, 9);
    assert_eq!(summary.accepted, 9);
    assert_eq!(summary.lanes_calibrated, 1);
}

/// The lane is the wire upstream, never the nickname that recorded a row: a
/// row recorded under a nickname this config no longer declares still warms
/// the lane its upstream serves, while a row whose upstream nothing serves is
/// dropped and counted.
#[tokio::test]
async fn the_warm_admits_rows_by_served_upstream_whatever_nickname_recorded_them() {
    // Arrange: the ledger's nickname column carries a retired name; the
    // upstream column carries the served wire id on one lane and an unserved
    // one on the other.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    seed_balanced_lane(&db, WIRE_ID, 12_000);
    seed_balanced_lane(&db, "claude-retired", 12_000);
    db.conn()
        .execute("UPDATE requests SET model = 'pt-retired'", [])
        .expect("rename the recording nickname");
    drop(db);
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    // Act
    let summary = warm_calibration_from_ledger(&path, &router);

    // Assert
    assert_eq!(summary.rows_loaded, 18);
    assert_eq!(summary.accepted, 9);
    assert_eq!(summary.rejected_unknown_lane, 9);
    assert_eq!(summary.lanes_calibrated, 1);
    assert_eq!(
        router.calibration_lanes(),
        vec![(PROVIDER_KIND.to_string(), WIRE_ID.to_string())]
    );
}

/// Live admission and rebuild admission must agree row for row. A mid-stream
/// failure and a zero-total success are both refused by the live finalize
/// (which nulls the pair as a UNIT), so the rebuild must refuse them too --
/// otherwise a restart admits rows live traffic never would.
#[tokio::test]
async fn rebuild_rejects_exactly_what_live_admission_rejects() {
    // Arrange: nine admissible rows plus three the live path would refuse --
    // a non-success carrying a full pair, a success whose estimate half is
    // NULL, and a success whose prompt half is NULL.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    seed_balanced_lane(&db, WIRE_ID, 12_000);
    let base = now_ms();
    insert_evidence_row(
        &db,
        "failed-with-pair",
        base,
        Some("caller-0"),
        PROVIDER_KIND,
        WIRE_ID,
        Some(10_000),
        Some(90_000),
        "upstream_error",
    );
    insert_evidence_row(
        &db,
        "ok-null-estimate",
        base,
        Some("caller-1"),
        PROVIDER_KIND,
        WIRE_ID,
        None,
        Some(90_000),
        "ok",
    );
    insert_evidence_row(
        &db,
        "ok-null-prompt",
        base,
        Some("caller-2"),
        PROVIDER_KIND,
        WIRE_ID,
        Some(10_000),
        None,
        "ok",
    );
    drop(db);
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    // Act
    let summary = warm_calibration_from_ledger(&path, &router);

    // Assert: all twelve rows are in the ledger, and only the nine
    // admissible ones are handed to the store at all -- the three the live
    // finalize would have refused are filtered at the query, so they cannot
    // reach the reduction to move the lane's factor.
    assert_eq!(row_count(&path), 12, "sanity: every row was persisted");
    assert_eq!(
        summary.rows_loaded, 9,
        "a row live traffic would reject must not even be loaded"
    );
    assert_eq!(summary.accepted, 9);
    assert_eq!(summary.lanes_calibrated, 1);
}

#[tokio::test]
async fn an_unreadable_ledger_leaves_every_lane_uncorrected() {
    // Arrange: a non-DB file at the path. The migrating open fails on it, so
    // the rebuild never runs a query.
    let (_dir, path) = temp_db_path();
    std::fs::write(&path, b"this is not a sqlite database").expect("write junk");
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    // Act
    let summary = warm_calibration_from_ledger(&path, &router);

    // Assert: not one row read, so not one factor produced -- a partial read
    // must never become a correction.
    assert_eq!(summary, CalibrationRebuildSummary::default());
}

#[tokio::test]
async fn an_absent_ledger_warms_nothing_and_does_not_warn() {
    // A missing DB is the cold start, not a failure: the migrating open
    // creates it empty and the query finds no rows.
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("absent.db");
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    let mut summary = CalibrationRebuildSummary::default();
    let events = routectl_testkit::capture_events(|| {
        summary = warm_calibration_from_ledger(&path, &router);
    });

    assert_eq!(summary.rows_loaded, 0);
    assert_eq!(summary.lanes_calibrated, 0);
    assert!(
        !events.iter().any(|e| e.level == tracing::Level::WARN),
        "a cold start must not emit a read-failure warning"
    );
}

/// Stale evidence is judged against the CURRENT clock, not against the row
/// timestamps alone: a lane whose newest pair predates the reduction's age
/// bound must come back uncorrected rather than calibrated on history.
#[tokio::test]
async fn evidence_older_than_the_age_bound_does_not_come_back_calibrated() {
    // Arrange: a full lane's worth of evidence, all stamped well before the
    // reduction's age bound.
    let (_dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    let stale = now_ms() - 1000 * 60 * 60 * 48;
    for i in 0..9 {
        insert_evidence_row(
            &db,
            &format!("stale-r{i}"),
            stale + i64::from(i),
            Some(&format!("caller-{}", i % 3)),
            PROVIDER_KIND,
            WIRE_ID,
            Some(10_000),
            Some(12_000),
            "ok",
        );
    }
    drop(db);
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    // Act
    let summary = warm_calibration_from_ledger(&path, &router);

    // Assert: the read window itself excludes evidence the reducer could not
    // have used, so the lane comes back uncorrected.
    assert_eq!(summary.rows_loaded, 0);
    assert_eq!(summary.lanes_calibrated, 0);
}

#[test]
fn rebuild_log_reports_the_tally_and_stays_quiet_under_the_cap() {
    let summary = CalibrationRebuildSummary::new(REBUILD_ROW_LIMIT - 1, 40, 2, 1, 3);

    let events = routectl_testkit::capture_events(|| emit_rebuild_log(&summary));

    let info = events
        .iter()
        .find(|e| e.level == tracing::Level::INFO)
        .expect("info rebuild log emitted");
    assert_eq!(info.field("rows_loaded"), Some("4999"));
    assert_eq!(info.field("accepted"), Some("40"));
    assert_eq!(info.field("rejected_unknown_lane"), Some("2"));
    assert_eq!(info.field("rejected_pair"), Some("1"));
    assert_eq!(info.field("lanes_calibrated"), Some("3"));
    assert!(
        !events.iter().any(|e| e.message.contains("hit the row cap")),
        "no cap-hit line under the row cap"
    );
}

#[test]
fn rebuild_log_notes_the_row_cap_truncation_once_at_debug() {
    // Hitting the cap is a bounded boot read working as designed, so the
    // truncation note stays out of the default log; the info line still
    // carries `rows_loaded == row_cap`.
    let summary = CalibrationRebuildSummary::new(REBUILD_ROW_LIMIT, REBUILD_ROW_LIMIT, 0, 0, 5);

    let events = routectl_testkit::capture_events(|| emit_rebuild_log(&summary));

    let cap_hits: Vec<_> = events
        .iter()
        .filter(|e| e.message.contains("hit the row cap"))
        .collect();
    assert_eq!(cap_hits.len(), 1, "exactly one cap-hit line: {cap_hits:?}");
    assert_eq!(cap_hits[0].level, tracing::Level::DEBUG);
    assert_eq!(cap_hits[0].field("rows_loaded"), Some("5000"));
    assert_eq!(cap_hits[0].field("row_cap"), Some("5000"));
    let info = events
        .iter()
        .find(|e| e.level == tracing::Level::INFO)
        .expect("info rebuild log emitted");
    assert_eq!(info.field("rows_loaded"), Some("5000"));
    assert_eq!(info.field("row_cap"), Some("5000"));
}

/// The evidence columns exist only after the newest migration, and a
/// read-only open rejects an older schema outright -- so a warm that merely
/// hoped the migration had already run would read nothing at all. Driving
/// rows through the REAL writer proves the migrating open the warm performs
/// leaves a database the writer then attaches to without re-migrating.
#[tokio::test]
async fn the_warm_migrates_before_reading_and_the_writer_still_attaches() {
    // Arrange: an absent ledger, warmed FIRST (bootstrap order) so the warm
    // itself performs the migrating open.
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("usage.db");
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;
    let cold = warm_calibration_from_ledger(&path, &router);
    assert_eq!(cold.lanes_calibrated, 0, "an empty ledger warms no lane");

    // Act: start the real writer against the SAME file the warm just
    // migrated, push one lane's evidence through it, then warm again as a
    // fresh boot would.
    let (handle, writer) = UsageWriter::start(path.clone(), CHANNEL_CAPACITY, 0);
    for i in 0..9 {
        handle.try_send(routectl_usage::UsageRecord {
            ts_start: now_ms(),
            ts_end: now_ms(),
            request_id: format!("written-{i}"),
            upstream: Some(WIRE_ID.to_string()),
            provider_kind: Some(PROVIDER_KIND.to_string()),
            session_id: Some(format!("caller-{}", i % 3)),
            outcome: routectl_usage::Outcome::Ok,
            calib_estimated_tokens: Some(10_000),
            calib_prompt_tokens: Some(12_000),
            ..Default::default()
        });
    }
    drop(handle);
    drain_usage_writer_strict(writer).await;
    let restarted = router_with_one_lane(&tmp).await;
    let summary = warm_calibration_from_ledger(&path, &restarted);

    // Assert: the writer persisted into the warm-migrated ledger, and the
    // second warm read its rows back.
    assert_eq!(summary.accepted, 9);
    assert_eq!(summary.lanes_calibrated, 1);
}

/// Lower a closed current-schema ledger to the previous version: without the
/// table the newest step creates, and with both version stamps one back.
fn lower_to_previous_version(path: &Path, previous: i64) {
    rusqlite::Connection::open(path)
        .expect("raw open")
        .execute_batch(&format!(
            "DROP TABLE account_readings;
             UPDATE meta SET value = '{previous}' WHERE key = 'schema_version';
             PRAGMA user_version = {previous};"
        ))
        .expect("lower the schema version");
}

fn user_version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .expect("raw open")
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .expect("read user_version")
}

/// The copies of `usage.db` made in `dir` before migrating from `previous`.
fn copies_before_migration(dir: &Path, previous: i64) -> Vec<PathBuf> {
    let prefix = format!("usage.db.pre-v{previous}-");
    std::fs::read_dir(dir)
        .expect("read ledger dir")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "bak")
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
        })
        .collect()
}

/// The first start after an upgrade: this warm alone brings the ledger to
/// the current schema, keeps a copy of the old one, and still learns from
/// the evidence recorded before the upgrade.
#[tokio::test]
async fn the_warm_alone_upgrades_an_older_ledger_and_learns_from_its_evidence() {
    // Arrange
    let previous = routectl_usage::SCHEMA_VERSION - 1;
    let (dir, path) = temp_db_path();
    let db = open(&path).expect("open");
    seed_balanced_lane(&db, WIRE_ID, 12_000);
    drop(db);
    lower_to_previous_version(&path, previous);
    assert!(
        open_readonly(&path).is_err(),
        "the evidence is unreadable until the ledger is migrated"
    );
    let tmp = TempDir::new().expect("tempdir");
    let router = router_with_one_lane(&tmp).await;

    // Act
    let summary = warm_calibration_from_ledger(&path, &router);

    // Assert
    assert_eq!(summary.lanes_calibrated, 1);
    assert_eq!(
        router.calibration_sample_counts_for_tests(),
        [(PROVIDER_KIND.to_string(), WIRE_ID.to_string(), 9)]
    );
    assert_eq!(user_version(&path), routectl_usage::SCHEMA_VERSION);
    let copies = copies_before_migration(dir.path(), previous);
    assert_eq!(copies.len(), 1, "one copy of the old ledger: {copies:?}");
    assert_eq!(user_version(&copies[0]), previous);
}

/// The warm is BOOTSTRAP ONLY. Re-running it on a hot reload would clobber
/// fresher live samples with older ledger history; a reload instead CARRIES
/// the live store over, which is a different mechanism entirely. Neither
/// property is observable from a unit call, so this is a structural guard on
/// the wiring: the reload coordinator must carry over and must not warm.
#[test]
fn the_reload_coordinator_carries_the_store_over_and_never_re_warms() {
    let reload_src = include_str!("reload.rs");
    assert!(
        !reload_src.contains("warm_calibration_from_ledger"),
        "a hot reload must not re-warm from the ledger -- it would replace \
         fresher live samples with older history"
    );
    assert_eq!(
        reload_src.matches("carry_over_calibration_from").count(),
        2,
        "both reload paths must carry the learned lanes onto the new router"
    );
}
