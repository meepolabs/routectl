use std::time::{Duration, Instant};

use routectl_usage::open;
use rusqlite::params;
use tempfile::TempDir;

use super::*;

const CAT: u32 = 1;
const OV: u64 = 0;

/// Insert a tombstone boundary row stamped with a specific revision.
fn seed_tombstone(
    conn: &rusqlite::Connection,
    ts: i64,
    catalog_version: i64,
    overlay_revision: i64,
) {
    conn.execute(
        "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, source, \
         tier, evidence_class, upstream_token, catalog_version, overlay_revision) \
         VALUES (?1, '', '', 'tombstone', '', '', '', NULL, NULL, ?2, ?3)",
        params![ts, catalog_version, overlay_revision],
    )
    .expect("seed tombstone");
}

/// Insert one non-tombstone capability event stamped with a revision.
#[allow(clippy::too_many_arguments)]
fn seed_event(
    conn: &rusqlite::Connection,
    ts: i64,
    lane_key: &str,
    capability: &str,
    verdict: &str,
    phase: &str,
    source: &str,
    tier: &str,
    catalog_version: i64,
    overlay_revision: i64,
) {
    conn.execute(
        "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, source, \
         tier, evidence_class, upstream_token, catalog_version, overlay_revision, \
         vocab_version) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9, ?10)",
        params![
            ts,
            lane_key,
            capability,
            verdict,
            phase,
            source,
            tier,
            catalog_version,
            overlay_revision,
            routectl_router::CURRENT_VOCAB_VERSION
        ],
    )
    .expect("seed capability event");
}

#[test]
fn map_instant_clamps_future_and_ancient_and_maps_recent_past() {
    let now = Instant::now();
    let now_ms = 1_000_000i64;

    // A future-dated row clamps to now (age saturates to zero, never
    // underflowing the u64 duration).
    assert_eq!(map_instant(now, now_ms, now_ms + 5_000), now);
    // An extreme future timestamp cannot underflow the age computation either.
    assert_eq!(map_instant(now, now_ms, i64::MAX), now);

    // A recent past event maps to exactly now - age.
    assert_eq!(
        now.duration_since(map_instant(now, now_ms, now_ms - 3_000)),
        Duration::from_secs(3),
    );

    // An ancient event (far older than any decay window) maps to a far-past
    // instant -- already expired. The saturating age never panics the
    // instant subtraction.
    let ancient = map_instant(now, now_ms, i64::MIN);
    assert!(
        ancient < now,
        "an ancient event maps to a past (already-expired) instant"
    );
}

#[test]
fn classify_boundary_cold_on_absent_ledger() {
    let tmp = TempDir::new().expect("tempdir");
    let absent = tmp.path().join("absent.db");

    assert!(
        matches!(classify_boundary(&absent, CAT, OV), BoundaryOutcome::Cold),
        "an absent ledger is the legitimately-cold case, not unreadable"
    );
}

#[test]
fn classify_boundary_unreadable_on_junk_file() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    // A non-DB file exists, so the read-only open clears the existence probe
    // and fails on a PRAGMA -- a genuine read failure, not an empty ledger.
    std::fs::write(&ledger, b"this is not a sqlite database").expect("write junk");

    assert!(
        matches!(
            classify_boundary(&ledger, CAT, OV),
            BoundaryOutcome::Unreadable(_)
        ),
        "an unreadable ledger classifies as Unreadable with a path-free class"
    );
}

/// A never-migrated ledger (a raw sqlite file, `PRAGMA user_version` still at
/// its default 0) is a too-old schema, not a cold ledger -- the read-only
/// open rejects it before it ever checks for a `requests`/`capability_events`
/// table. Positive control for the split below: this is the exact shape a
/// stale-schema ledger takes on disk, and it must classify as `Unreadable`,
/// never as `Cold`.
#[test]
fn classify_boundary_unreadable_on_never_migrated_file() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    rusqlite::Connection::open(&ledger).expect("create empty sqlite file");

    let outcome = classify_boundary(&ledger, CAT, OV);
    assert!(
        matches!(outcome, BoundaryOutcome::Unreadable("version_too_old")),
        "a too-old schema must classify as Unreadable(\"version_too_old\"), not Cold"
    );
}

/// The class token a too-old schema renders must differ from the one a
/// genuinely absent ledger renders, so a diagnostic reading the code alone
/// can tell the two states apart. Without this split both variants folded
/// into the same `"expected"` token.
#[test]
fn open_error_class_distinguishes_version_too_old_from_no_data() {
    let too_old = open_error_class(&OpenError::VersionTooOld {
        found: 3,
        supported: 11,
    });
    let no_data = open_error_class(&OpenError::NoData {
        path: "/irrelevant".into(),
    });

    assert_eq!(too_old, "version_too_old");
    assert_eq!(no_data, "expected");
    assert_ne!(
        too_old, no_data,
        "a too-old schema and a cold ledger must render distinct class tokens"
    );
}

#[test]
fn classify_boundary_no_tombstone_on_empty_ledger() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    // Open (creates the schema) but leave it empty -- readable, no tombstone.
    let _db = open(&ledger).expect("open ledger");
    drop(_db);

    assert!(
        matches!(
            classify_boundary(&ledger, CAT, OV),
            BoundaryOutcome::NoTombstone
        ),
        "a readable ledger with no tombstone classifies as NoTombstone"
    );
}

#[test]
fn classify_boundary_revision_mismatch_on_foreign_tombstone() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    let db = open(&ledger).expect("open ledger");
    // A tombstone stamped a DIFFERENT overlay revision than the target.
    seed_tombstone(db.conn(), 100, i64::from(CAT), 99);
    let stale = db.conn().last_insert_rowid();
    drop(db);

    assert!(
        matches!(
            classify_boundary(&ledger, CAT, OV),
            BoundaryOutcome::RevisionMismatch { stale_rowid } if stale_rowid == stale
        ),
        "a tombstone at a foreign revision classifies as RevisionMismatch, carrying its rowid"
    );
}

#[test]
fn classify_boundary_replays_and_reader_maps_a_matching_slice() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    let db = open(&ledger).expect("open ledger");
    seed_tombstone(db.conn(), 100, i64::from(CAT), i64::try_from(OV).unwrap());
    seed_event(
        db.conn(),
        200,
        "gpt-nick",
        "web_search",
        "broken",
        "f1",
        "live",
        "self-identifying",
        i64::from(CAT),
        i64::try_from(OV).unwrap(),
    );
    drop(db);

    let BoundaryOutcome::Replay(tombstone) = classify_boundary(&ledger, CAT, OV) else {
        panic!("a matching tombstone must classify as Replay");
    };

    // The reader hands the post-boundary row to the replayer, mapped onto the
    // pinned clock. read_events opens read-only and never mutates the ledger.
    let before = std::fs::read(&ledger).expect("read ledger bytes");
    let reader = LedgerCapabilityReader::new(
        ledger.clone(),
        tombstone,
        &std::collections::BTreeMap::new(),
    );
    let rows = reader.read_events();
    let after = std::fs::read(&ledger).expect("read ledger bytes");

    assert_eq!(rows.len(), 1, "the single post-boundary row is read");
    assert_eq!(rows[0].state_key, "gpt-nick");
    assert_eq!(rows[0].capability, "web_search");
    assert_eq!(reader.loaded_rows(), 1);
    assert!(
        rows[0].observed_at <= reader.now(),
        "the mapped instant is anchored on the reader's pinned now"
    );
    assert_eq!(before, after, "read_events must not mutate the ledger");
}

#[test]
fn try_read_events_reports_an_unopenable_ledger_as_open_failed() {
    // Arrange: a boundary resolved against a ledger that is gone by the read.
    let tmp = TempDir::new().expect("tempdir");
    let reader = LedgerCapabilityReader::new(
        tmp.path().join("missing.db"),
        ReplayTombstone::new(1, CAT, OV),
        &std::collections::BTreeMap::new(),
    );

    // Act + Assert
    assert!(matches!(
        reader.try_read_events(),
        Err(ReadFailure::OpenFailed)
    ));
    assert!(
        reader.read_events().is_empty(),
        "the infallible view degrades to no rows"
    );
}

#[test]
fn try_read_events_reports_an_undecodable_row_as_query_failed() {
    // Arrange: a matching boundary followed by a row whose `ts` is not an
    // integer, so the event query fails while decoding it.
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    let db = open(&ledger).expect("open ledger");
    seed_tombstone(db.conn(), 100, i64::from(CAT), i64::try_from(OV).unwrap());
    db.conn()
        .execute(
            "INSERT INTO capability_events (ts, verdict) VALUES ('not-a-timestamp', 'broken')",
            [],
        )
        .expect("plant undecodable row");
    drop(db);
    let BoundaryOutcome::Replay(tombstone) = classify_boundary(&ledger, CAT, OV) else {
        panic!("positive control: the boundary still classifies");
    };
    let reader = LedgerCapabilityReader::new(ledger, tombstone, &std::collections::BTreeMap::new());

    // Act + Assert
    assert!(matches!(
        reader.try_read_events(),
        Err(ReadFailure::QueryFailed)
    ));
}

#[test]
fn read_failure_classes_are_stable_path_free_tokens() {
    assert_eq!(ReadFailure::OpenFailed.as_str(), "open_failed");
    assert_eq!(ReadFailure::QueryFailed.as_str(), "query_failed");
}

#[test]
fn open_error_class_is_path_free_for_every_variant() {
    // Every class token is a fixed discriminant, never a path. The
    // path-bearing variants (Display embeds the DB path) must still map to a
    // clean token.
    let cases = [
        open_error_class(&OpenError::Open {
            path: "/secret/usage.db".into(),
            source: rusqlite::Error::QueryReturnedNoRows,
        }),
        open_error_class(&OpenError::CreateDir {
            path: "/secret/dir".into(),
            source: std::io::Error::other("x"),
        }),
        open_error_class(&OpenError::CopyAside {
            dir: "/secret/dir".into(),
            source: std::io::Error::other("x"),
        }),
        open_error_class(&OpenError::InUse {
            path: "/secret/usage.db".into(),
            waited: std::time::Duration::ZERO,
        }),
        open_error_class(&OpenError::NoRoomForCopy {
            dir: "/secret/dir".into(),
            needed: 1,
            available: None,
        }),
        open_error_class(&OpenError::NoRoomForBuild {
            dir: "/secret/dir".into(),
            needed: 1,
            available: None,
        }),
    ];
    for token in cases {
        assert!(
            !token.contains('/') && !token.contains("secret"),
            "class token must be path-free: {token}"
        );
    }
    assert_eq!(
        open_error_class(&OpenError::Open {
            path: "/secret/usage.db".into(),
            source: rusqlite::Error::QueryReturnedNoRows,
        }),
        "open"
    );
    assert_eq!(
        open_error_class(&OpenError::CopyAside {
            dir: "/secret/dir".into(),
            source: std::io::Error::other("x"),
        }),
        "copy_aside"
    );
}

#[test]
fn reader_carries_the_persisted_provider_kind_and_maps_null_to_empty() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    let db = open(&ledger).expect("open ledger");
    seed_tombstone(db.conn(), 100, i64::from(CAT), i64::try_from(OV).unwrap());
    for (ts, kind) in [(200, Some("anthropic-api")), (300, None)] {
        db.conn()
            .execute(
                "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, \
                 source, tier, evidence_class, upstream_token, catalog_version, \
                 overlay_revision, provider_kind, vocab_version) \
                 VALUES (?1, 'p#u', 'web_search', 'broken', 'f1', 'live', \
                 'self-identifying', NULL, NULL, ?2, ?3, ?4, ?5)",
                params![
                    ts,
                    i64::from(CAT),
                    i64::try_from(OV).unwrap(),
                    kind,
                    routectl_router::CURRENT_VOCAB_VERSION
                ],
            )
            .expect("seed capability event");
    }
    drop(db);
    let BoundaryOutcome::Replay(tombstone) = classify_boundary(&ledger, CAT, OV) else {
        panic!("a matching tombstone must classify as Replay");
    };

    let rows = LedgerCapabilityReader::new(ledger, tombstone, &std::collections::BTreeMap::new())
        .read_events();

    let kinds: Vec<&str> = rows.iter().map(|r| r.provider_kind.as_str()).collect();
    assert_eq!(kinds, vec!["anthropic-api", ""]);
}

/// Mutation check: drop the `with_upstream_token` call in `map_row` -> red
/// (the replay row carries no token, so replay could never restore a value).
#[test]
fn reader_carries_the_persisted_value_token_and_maps_null_to_none() {
    let tmp = TempDir::new().expect("tempdir");
    let ledger = tmp.path().join("usage.db");
    let db = open(&ledger).expect("open ledger");
    seed_tombstone(db.conn(), 100, i64::from(CAT), i64::try_from(OV).unwrap());
    for (ts, token) in [(200, Some("shape:summarized")), (300, None)] {
        db.conn()
            .execute(
                "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, \
                 source, tier, evidence_class, upstream_token, catalog_version, \
                 overlay_revision, provider_kind, vocab_version) \
                 VALUES (?1, 'p#u', 'field:a.b', 'broken', 'f1', 'live', \
                 'self-identifying', NULL, ?2, ?3, ?4, 'anthropic-api', ?5)",
                params![
                    ts,
                    token,
                    i64::from(CAT),
                    i64::try_from(OV).unwrap(),
                    routectl_router::CURRENT_VOCAB_VERSION
                ],
            )
            .expect("seed capability event");
    }
    drop(db);
    let BoundaryOutcome::Replay(tombstone) = classify_boundary(&ledger, CAT, OV) else {
        panic!("a matching tombstone must classify as Replay");
    };

    let rows = LedgerCapabilityReader::new(ledger, tombstone, &std::collections::BTreeMap::new())
        .read_events();

    let tokens: Vec<Option<&str>> = rows.iter().map(|r| r.upstream_token.as_deref()).collect();
    assert_eq!(tokens, vec![Some("shape:summarized"), None]);
}
