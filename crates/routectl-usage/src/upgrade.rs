//! The writable open of the ledger, and the one schema upgrade it may run.
//!
//! An upgrade runs under SQLite's exclusive lock, held from before the copy
//! until the last step has committed, so no other process can write rows that
//! the copy would miss or wait behind a long step. Another process that has
//! the ledger open, even idle, keeps the lock from being granted; it is not
//! disturbed by the attempt.
//!
//! Every try uses its own connection and closes it. Closing always gives the
//! lock up, whatever the outcome, and two processes waiting to upgrade the
//! same ledger would otherwise keep each other out with their open
//! connections.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, ErrorCode};

use crate::db::{
    BUSY_TIMEOUT_MS, CopyPlace, OpenError, UsageDb, copy_aside, enable_wal, ensure_parent_dir,
    migrate_holding_the_write_lock, precreate_restricted, prune_copies, remove_partial_copies,
    resolved_ledger, restrict_permissions,
};
use crate::free_room::free_room;
use crate::migrate::MigrateError;
use crate::schema::SCHEMA_VERSION;

/// How long an upgrade waits for another process to close the ledger.
///
/// Longer than a stopping daemon can take. Its bounds run one after another:
/// 20 s for open requests and login renewals, 2 s for each of at most 9
/// background tasks, 10 s and 2 s for pending ledger decisions, 5 s for the
/// usage writer: 55 s.
pub const UPGRADE_WAIT: Duration = Duration::from_mins(1);

/// How long one try waits on a lock another process holds for a moment.
const TRY_BUSY: Duration = Duration::from_millis(250);

/// Shortest pause between two tries, and how much is added at random so that
/// two waiting processes do not keep meeting.
const PAUSE_MS: u64 = 200;
const PAUSE_SPREAD_MS: u64 = 100;

/// Room asked for beyond the ledger's own size, for the smallest ledgers:
/// the write-ahead log alone grows to about 4 MB before SQLite empties it.
const ROOM_FLOOR: u64 = 16 * 1024 * 1024;

/// A point an upgrade passes, for tests that act there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The version read asks for an upgrade; the lock is not held yet. With
    /// the ledger's connection.
    Due,
    /// The copy's file is open and empty. With the copy's connection.
    CopyOpened,
    /// The copy is complete and in place; no step ran yet. With the ledger's
    /// connection, as is the next one.
    Copied,
    /// Every step has committed; no older copy was removed yet.
    Upgraded,
}

/// What one open takes from outside the ledger.
pub struct Attempt<'a> {
    /// The clock the copy is named by.
    pub now: SystemTime,
    /// How long to wait for another process to close the ledger.
    pub wait: Duration,
    /// Reads the free room in a directory.
    pub free_room: &'a dyn Fn(&Path) -> Option<u64>,
    /// Called at each [`Stage`]; an error ends the attempt there.
    pub reached: &'a dyn Fn(Stage, &mut Connection) -> rusqlite::Result<()>,
}

impl Default for Attempt<'_> {
    fn default() -> Self {
        Self {
            now: SystemTime::now(),
            wait: UPGRADE_WAIT,
            free_room: &free_room,
            reached: &|_, _| Ok(()),
        }
    }
}

/// How one try ended when it did not fail.
enum Tried {
    /// The ledger is open and current.
    Open(Connection, i64),
    /// The version is no longer the one this try started from.
    VersionMoved,
    /// Another process has the ledger open or locked.
    InUse,
}

/// See [`crate::db::open`].
pub fn open_with(path: &Path, attempt: &Attempt<'_>) -> Result<UsageDb, OpenError> {
    ensure_parent_dir(path)?;
    precreate_restricted(path)?;

    let mut since = Instant::now();
    let mut announced = false;
    loop {
        match try_open(path, attempt)? {
            Tried::Open(conn, schema_version) => {
                tracing::info!(
                    target: "routectl_usage::db",
                    path = %path.display(),
                    schema_version,
                    "opened usage db"
                );
                return Ok(UsageDb::new(conn, path.to_path_buf()));
            }
            Tried::VersionMoved => {
                since = Instant::now();
                continue;
            }
            Tried::InUse => {}
        }
        if since.elapsed() >= attempt.wait {
            return Err(OpenError::InUse {
                path: path.display().to_string(),
                waited: attempt.wait,
            });
        }
        if !announced {
            announced = true;
            tracing::info!(
                target: "routectl_usage::db",
                wait_secs = attempt.wait.as_secs(),
                "another process has the usage db open; waiting for it before upgrading"
            );
        }
        std::thread::sleep(pause());
    }
}

fn pause() -> Duration {
    let spread = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_micros()) % PAUSE_SPREAD_MS);
    Duration::from_millis(PAUSE_MS + spread)
}

fn try_open(path: &Path, attempt: &Attempt<'_>) -> Result<Tried, OpenError> {
    let mut conn = Connection::open(path).map_err(|source| OpenError::Open {
        path: path.display().to_string(),
        source,
    })?;
    conn.busy_timeout(TRY_BUSY).map_err(OpenError::Pragma)?;
    let found = match enable_wal(&conn).and_then(|()| user_version(&conn)) {
        Ok(found) => found,
        Err(OpenError::Pragma(err)) if is_busy(&err) => return Ok(Tried::InUse),
        Err(err) => return Err(err),
    };
    restrict_permissions(path)?;

    if is_older(found) {
        (attempt.reached)(Stage::Due, &mut conn).map_err(OpenError::Pragma)?;
        return if take_exclusive_hold(&conn)? {
            upgrade_under_hold(conn, path, attempt)
        } else {
            Ok(Tried::InUse)
        };
    }

    conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
        .map_err(OpenError::Pragma)?;
    let version = migrate_holding_the_write_lock(&mut conn).map_err(|err| match err {
        MigrateError::VersionTooNew { found, supported } => OpenError::VersionTooNew {
            path: resolved_ledger(path).display().to_string(),
            found,
            supported,
        },
        other => OpenError::Migrate(other),
    })?;
    Ok(Tried::Open(conn, version))
}

fn is_older(version: i64) -> bool {
    (1..SCHEMA_VERSION).contains(&version)
}

fn user_version(conn: &Connection) -> Result<i64, OpenError> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(OpenError::Pragma)
}

fn is_busy(err: &rusqlite::Error) -> bool {
    err.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
}

fn is_full(err: &rusqlite::Error) -> bool {
    err.sqlite_error_code() == Some(ErrorCode::DiskFull)
}

/// Take SQLite's exclusive lock on the ledger, kept until `conn` closes.
/// `false` when another connection is open.
///
/// The pragma alone takes nothing; the write transaction does. `conn` must
/// have read the ledger in WAL mode before: without that first read SQLite
/// keeps the WAL index in private memory instead of the shared file.
fn take_exclusive_hold(conn: &Connection) -> Result<bool, OpenError> {
    conn.busy_timeout(Duration::ZERO)
        .map_err(OpenError::Pragma)?;
    conn.pragma_update_and_check(None, "locking_mode", "EXCLUSIVE", |_| Ok(()))
        .map_err(OpenError::Pragma)?;
    match conn.execute_batch("BEGIN IMMEDIATE") {
        Ok(()) => {
            conn.execute_batch("COMMIT").map_err(OpenError::Pragma)?;
            Ok(true)
        }
        Err(err) if is_busy(&err) => Ok(false),
        Err(err) => Err(OpenError::Pragma(err)),
    }
}

/// Copy, run every step, then remove surplus copies. Consumes the connection,
/// so the hold ends with this call.
fn upgrade_under_hold(
    mut conn: Connection,
    path: &Path,
    attempt: &Attempt<'_>,
) -> Result<Tried, OpenError> {
    // Another process may have upgraded or replaced the ledger before the
    // hold was granted.
    let from_version = user_version(&conn)?;
    if !is_older(from_version) {
        return Ok(Tried::VersionMoved);
    }

    let place = CopyPlace::beside(&resolved_ledger(path));
    remove_partial_copies(&place);
    let needed = room_needed(&conn)?;
    if let Some(available) = (attempt.free_room)(&place.dir)
        && available < needed
    {
        return Err(no_room_for_copy(&place, needed, Some(available)));
    }

    let copy = copy_aside(&conn, &place, from_version, attempt).map_err(|source| {
        if source.kind() == std::io::ErrorKind::StorageFull {
            no_room_for_copy(&place, needed, (attempt.free_room)(&place.dir))
        } else {
            OpenError::CopyAside {
                dir: place.dir.display().to_string(),
                source,
            }
        }
    })?;

    let stepped = (attempt.reached)(Stage::Copied, &mut conn)
        .map_err(MigrateError::from)
        .and_then(|()| migrate_holding_the_write_lock(&mut conn));
    match stepped {
        Ok(_) => {}
        Err(MigrateError::Sqlite(err)) if is_full(&err) => {
            // Closing gives back the room the failed step took.
            drop(conn);
            return Err(OpenError::NoRoomForBuild {
                dir: place.dir.display().to_string(),
                needed,
                available: (attempt.free_room)(&place.dir),
            });
        }
        Err(err) => return Err(OpenError::Migrate(err)),
    }

    (attempt.reached)(Stage::Upgraded, &mut conn).map_err(OpenError::Pragma)?;
    if user_version(&conn)? == SCHEMA_VERSION {
        prune_copies(&place, &copy);
    }
    Ok(Tried::VersionMoved)
}

fn no_room_for_copy(place: &CopyPlace, needed: u64, available: Option<u64>) -> OpenError {
    OpenError::NoRoomForCopy {
        dir: place.dir.display().to_string(),
        needed,
        available,
    }
}

/// Room for a full copy plus the steps.
///
/// Half the ledger is set aside for the steps. Building one covering index
/// over 3 million rows was seen to take a little over a quarter of the
/// ledger's size in temporary files and write-ahead log; the ledger itself can
/// also grow by the index.
fn room_needed(conn: &Connection) -> Result<u64, OpenError> {
    let pragma = |name: &str| -> Result<u64, OpenError> {
        conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
            .map_err(OpenError::Pragma)
    };
    let ledger = pragma("page_count")?.saturating_mul(pragma("page_size")?);
    Ok(ledger.saturating_add(ledger / 2).saturating_add(ROOM_FLOOR))
}
