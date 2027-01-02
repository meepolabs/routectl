//! Usage-DB connection open: path handling, WAL, file perms, migrations.
//!
//! `open` creates the parent directory if missing, opens (or creates)
//! the SQLite file in WAL mode, tightens the file mode to 0600 on Unix,
//! and runs the migrate-on-open ladder. It returns a `UsageDb` wrapper
//! that owns the connection; a later writer task takes ownership of it.
//! Normal failures return an `OpenError` so the caller can degrade
//! gracefully rather than panicking.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, TransactionBehavior};

use crate::migrate::{MigrateError, migrate_to_current};
use crate::schema::SCHEMA_VERSION;
use crate::upgrade::{Attempt, Stage, open_with};

/// Owns an open usage-DB connection. The later writer task takes
/// ownership of this wrapper.
///
/// A database written by an older build may carry `meta` rows under keys this
/// build no longer defines. They are inert: nothing reads or rewrites them, and
/// no migration step removes them.
pub struct UsageDb {
    conn: Connection,
    path: PathBuf,
}

impl UsageDb {
    pub(crate) const fn new(conn: Connection, path: PathBuf) -> Self {
        Self { conn, path }
    }

    /// Borrow the underlying connection.
    pub const fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Borrow the underlying connection mutably, for connection-level state
    /// such as a progress handler.
    pub const fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// The on-disk path this DB was opened from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Consume the wrapper and return the owned connection.
    pub fn into_conn(self) -> Connection {
        self.conn
    }
}

/// Errors raised while opening the usage DB. Each is a normal,
/// recoverable failure path -- the caller degrades (disables usage
/// capture) rather than crashing the proxy.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// Creating the parent directory failed.
    #[error("failed to create usage db directory {path}: {source}")]
    CreateDir {
        /// Directory path that could not be created.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Opening the SQLite file failed.
    #[error("failed to open usage db {path}: {source}")]
    Open {
        /// Path that could not be opened.
        path: String,
        /// The underlying SQLite error.
        #[source]
        source: rusqlite::Error,
    },

    /// A required PRAGMA (e.g. WAL) did not take effect.
    #[error("failed to configure usage db: {0}")]
    Pragma(#[source] rusqlite::Error),

    /// Tightening the file permissions failed (Unix only).
    #[error("failed to set usage db permissions {path}: {source}")]
    Permissions {
        /// Path whose permissions could not be set.
        path: String,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The migrate-on-open ladder failed.
    #[error(
        "usage db migration failed: {0}; usage is not being recorded; fix the cause and restart"
    )]
    Migrate(#[from] MigrateError),

    /// The read-only viewer found no usage data yet: either the file is
    /// absent or the `requests` table has never been created. The CLI can
    /// turn this into a friendly "no usage data yet" message.
    #[error("no usage data yet at {path}")]
    NoData {
        /// Path that held no usage data.
        path: String,
    },

    /// The on-disk DB reports a schema version newer than this binary
    /// understands. The migrating open refuses to write a forward-versioned
    /// file and a read-only viewer refuses to guess at a future layout. The
    /// message carries the restore steps for the file at `path`.
    #[error(
        "usage db schema version {found} is newer than supported {supported}. {}",
        restore_steps(Some(Path::new(.path)), *.found, *.supported)
    )]
    VersionTooNew {
        /// Path of the forward-versioned ledger file. When the path opened
        /// is a symbolic link, the file it points to.
        path: String,
        /// On-disk schema version.
        found: i64,
        /// Highest version this binary understands.
        supported: i64,
    },

    /// The on-disk DB predates this binary (found < supported). A read-only
    /// viewer refuses to query an unmigrated layout; start the service once
    /// to migrate it, then retry.
    #[error(
        "usage db schema version {found} predates this binary (supported {supported}); \
         start the service once to migrate it"
    )]
    VersionTooOld {
        /// On-disk schema version.
        found: i64,
        /// Version this binary requires.
        supported: i64,
    },

    /// A fast-fail read-only open found a journal mode other than WAL. A
    /// viewer must not flip journal modes on a live writer's DB, and a
    /// non-WAL journal means readers and the writer would contend, so the
    /// viewer fails closed rather than risk it.
    #[error("usage db journal mode is '{found}', expected 'wal'")]
    NotWal {
        /// The journal mode actually found.
        found: String,
    },

    /// Copying the ledger aside before a schema step failed for a reason
    /// other than a full disk, so no step ran and the ledger is exactly as it
    /// was. Each later open retries the copy.
    #[error("{}", copy_aside_message(.dir, .source))]
    CopyAside {
        /// Directory the copy was being written to: the ledger's own, or the
        /// link target's when the ledger path is a symbolic link.
        dir: String,
        /// The underlying cause.
        #[source]
        source: std::io::Error,
    },

    /// A schema step is due and another process kept the ledger open for the
    /// whole wait. Nothing was copied or changed.
    #[error(
        "usage db not upgraded: another process still had {path} open after {} s; usage is not \
         being recorded; stop the other routectl, then restart this one",
        .waited.as_secs()
    )]
    InUse {
        /// Path of the ledger.
        path: String,
        /// How long the open waited.
        waited: Duration,
    },

    /// There is no room for the copy a schema step needs first. No step ran
    /// and the ledger is exactly as it was.
    #[error(
        "usage db not upgraded: no room to copy it aside in {dir}; {}",
        room_advice(*.needed, *.available)
    )]
    NoRoomForCopy {
        /// Directory the copy goes to.
        dir: String,
        /// Bytes an upgrade needs, copy and steps together.
        needed: u64,
        /// Bytes free there, when known.
        available: Option<u64>,
    },

    /// The disk filled up while a schema step ran. That step was undone and
    /// the copy made before it was kept.
    #[error(
        "usage db upgrade not finished: no room to build it in {dir} or in the system's \
         temporary folder; {}",
        room_advice(*.needed, *.available)
    )]
    NoRoomForBuild {
        /// Directory of the ledger and its copy.
        dir: String,
        /// Bytes the next attempt needs, a new copy and the steps together.
        needed: u64,
        /// Bytes free there after the failure, when known.
        available: Option<u64>,
    },
}

/// What to do about a full disk, with the amount.
fn room_advice(needed: u64, available: Option<u64>) -> String {
    let missing = available.map_or(0, |available| needed.saturating_sub(available));
    let action = if missing == 0 {
        format!("make sure about {} is free", shown_size(needed))
    } else {
        format!(
            "free about {} (the upgrade needs about {})",
            shown_size(missing),
            shown_size(needed)
        )
    };
    format!(
        "usage is not being recorded; {action}, then restart; older {COPY_INFIX}<N> copies can \
         be moved to another disk"
    )
}

/// `bytes` rounded up, in MB below 1 GB and in tenths of a GB from there.
fn shown_size(bytes: u64) -> String {
    const MB: u64 = 1_000_000;
    if bytes < 1000 * MB {
        format!("{} MB", bytes.div_ceil(MB))
    } else {
        let tenths = bytes.div_ceil(100 * MB);
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

/// The `CopyAside` message: names the directory, says the ledger was not
/// upgraded, and gives the remedy.
fn copy_aside_message(dir: &str, source: &std::io::Error) -> String {
    format!(
        "usage db not upgraded: copying it aside in {dir} failed: {source}; usage is not being \
         recorded; fix the cause and restart"
    )
}

/// Current wall-clock time as epoch milliseconds. Saturates to 0 if the
/// clock is before the epoch (should not happen on a sane host).
fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Create the parent directory of `path` if it does not yet exist.
pub fn ensure_parent_dir(path: &Path) -> Result<(), OpenError> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || parent.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(parent).map_err(|source| OpenError::CreateDir {
        path: parent.display().to_string(),
        source,
    })
}

/// Pre-create the DB file with mode 0600 before SQLite opens it, closing
/// the window where `Connection::open` would otherwise create a
/// world-readable file (umask) ahead of the post-open chmod. SQLite then
/// opens the existing 0600 file and the WAL `-wal`/`-shm` sidecars inherit
/// that mode at creation. No-op if the file already exists. No-op on
/// non-Unix platforms.
#[cfg(unix)]
pub fn precreate_restricted(path: &Path) -> Result<(), OpenError> {
    use std::os::unix::fs::OpenOptionsExt;

    let result = std::fs::OpenOptions::new()
        .mode(0o600)
        .create(true)
        .truncate(false)
        .write(true)
        .open(path);
    match result {
        Ok(_handle) => Ok(()),
        Err(source) => Err(OpenError::Permissions {
            path: path.display().to_string(),
            source,
        }),
    }
}

#[cfg(not(unix))]
pub const fn precreate_restricted(_path: &Path) -> Result<(), OpenError> {
    Ok(())
}

/// Append `suffix` to the file name of `path` (e.g. ".db" -> ".db-wal").
/// Unlike `with_extension`, this preserves the existing extension.
#[cfg(any(unix, test))]
fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Tighten the DB file mode to 0600 (owner read/write only) and do the
/// same for any existing `-wal`/`-shm` sidecars. The main-file chmod
/// covers the upgrade path for installs whose file predates the
/// pre-create step; the sidecar chmod is belt-and-suspenders. No-op on
/// non-Unix platforms.
#[cfg(unix)]
pub fn restrict_permissions(path: &Path) -> Result<(), OpenError> {
    use std::os::unix::fs::PermissionsExt;

    let chmod_0600 = |target: &Path| -> Result<(), OpenError> {
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(target, perms).map_err(|source| OpenError::Permissions {
            path: target.display().to_string(),
            source,
        })
    };

    chmod_0600(path)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(path, suffix);
        if sidecar.exists() {
            chmod_0600(&sidecar)?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
pub const fn restrict_permissions(_path: &Path) -> Result<(), OpenError> {
    Ok(())
}

/// Open (or create) the usage DB at `path` and bring it to the current
/// schema. Steps: ensure the parent dir, pre-create the file 0600 on
/// Unix, open the file, enable + verify WAL, set a busy timeout, restrict
/// perms (upgrade path + sidecars), then run the migration ladder.
///
/// When a schema step is due on an existing ledger, the copy and every step
/// run under SQLite's exclusive lock. While another process has the ledger
/// open this waits up to a minute, then fails with
/// [`OpenError::InUse`]. It copies the ledger aside first; without a complete
/// copy no step runs.
pub fn open(path: impl AsRef<Path>) -> Result<UsageDb, OpenError> {
    open_with(path.as_ref(), &Attempt::default())
}

/// A copy is `<ledger file name>` + `COPY_INFIX` + `<from version>-<stamp>` +
/// `COPY_SUFFIX`, e.g. `usage.db.pre-v22-20261208T101500Z.bak`. The shape is
/// user-facing (the docs, the INFO line, the `VersionTooNew` text).
const COPY_INFIX: &str = ".pre-v";
const COPY_SUFFIX: &str = ".bak";
/// A copy is written under its final name plus this suffix and renamed into
/// place only once verified.
const PARTIAL_SUFFIX: &str = ".partial";
/// How many copies of one ledger are kept, the one just published included;
/// older ones are removed once an upgrade has finished.
const COPIES_KEPT: usize = 2;
/// Width of the UTC stamp `YYYYMMDDTHHMMSSZ`. Fixed width makes name order
/// chronological.
const STAMP_LEN: usize = 16;
/// The stamp's layout, as `copy_stamp` writes it.
const STAMP_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    time::macros::format_description!("[year][month][day]T[hour][minute][second]Z");

/// The restore steps both `VersionTooNew` errors carry, for a binary that
/// understands up to `supported` and a ledger at schema `found`. `ledger` is
/// the forward-versioned file when the caller knows it; without it the steps
/// name the file `<ledger>`.
///
/// The steps are conditional on a usable copy being there: when none is, the
/// ledger and its sidecars must stay as they are, since they are the only
/// copy of the history.
///
/// The copy to restore is the one with the highest version at most
/// `supported`, not one named for `supported`: a ledger that skipped
/// releases was copied under the version it had, and this binary upgrades
/// an older copy itself. The version decides before the stamp because
/// pruning keeps the copy just made whatever its stamp, so after the clock
/// was set back an older-version copy can carry the later stamp.
///
/// A relative ledger path is shown made absolute against the current
/// directory, so the steps still name the right directory when read from
/// another shell.
pub fn restore_steps(ledger: Option<&Path>, found: i64, supported: i64) -> String {
    let (dir, name) = ledger.map_or_else(
        || ("the ledger's directory".to_owned(), "<ledger>".to_owned()),
        |path| (shown_dir(path), shown_name(path)),
    );
    format!(
        "To return to the ledger as it was before the upgrade, stop routectl and look in \
         {dir} for copies named {name}{COPY_INFIX}<N>-<UTC time>{COPY_SUFFIX} whose <N> is \
         {supported} or lower. If such a copy is there, take the one with the highest <N> (if \
         two share that <N>, the one with the later UTC time), replace {name} with it, \
         delete {name}-wal and {name}-shm, and start the previous routectl again; usage \
         recorded since the upgrade is not in that copy. If no such copy is there, leave \
         {name}, {name}-wal and {name}-shm as they are and run a routectl release that \
         supports schema {found}, or restore a backup of your own."
    )
}

/// The file SQLite reads and writes for `ledger`: the target when `ledger`
/// is a symbolic link, because SQLite resolves the link and keeps the
/// `-wal` and `-shm` files beside the target. Falls back to `ledger` as
/// given when the link cannot be resolved.
pub fn resolved_ledger(ledger: &Path) -> PathBuf {
    let is_link = std::fs::symlink_metadata(ledger).is_ok_and(|m| m.file_type().is_symlink());
    if is_link {
        std::fs::canonicalize(ledger).unwrap_or_else(|_| ledger.to_path_buf())
    } else {
        ledger.to_path_buf()
    }
}

/// The directory holding `ledger`, absolute when the current directory can
/// be read; symlinks are left as written.
fn shown_dir(ledger: &Path) -> String {
    let absolute = if ledger.is_absolute() {
        None
    } else {
        std::path::absolute(ledger).ok()
    };
    match absolute.as_deref().unwrap_or(ledger).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.display().to_string(),
        _ => ".".to_owned(),
    }
}

/// The file name of `ledger` as shown, or the whole path when it has none.
fn shown_name(ledger: &Path) -> String {
    ledger.file_name().map_or_else(
        || ledger.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// `YYYYMMDDTHHMMSSZ` for `now` in UTC.
fn copy_stamp(now: SystemTime) -> String {
    let t = time::OffsetDateTime::from(now);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    )
}

/// Whether `stamp` is exactly `YYYYMMDDTHHMMSSZ` and names a real UTC time.
fn is_stamp(stamp: &str) -> bool {
    stamp.len() == STAMP_LEN && time::PrimitiveDateTime::parse(stamp, STAMP_FORMAT).is_ok()
}

/// The stamp of `name` when it is a copy of the ledger called `ledger`, else
/// `None`. Only the exact shape matches, so a lookalike is never touched.
fn copy_stamp_of<'a>(name: &'a str, ledger: &str) -> Option<&'a str> {
    let rest = name
        .strip_prefix(ledger)?
        .strip_prefix(COPY_INFIX)?
        .strip_suffix(COPY_SUFFIX)?;
    let (version, stamp) = rest.split_once('-')?;
    let is_version = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
    (is_version && is_stamp(stamp)).then_some(stamp)
}

/// Whether `name` is an unfinished copy of the ledger called `ledger`, or one
/// of the SQLite sidecars of such a copy.
fn is_partial_copy(name: &str, ledger: &str) -> bool {
    let unfinished = ["", "-journal", "-wal", "-shm"]
        .iter()
        .find_map(|sidecar| name.strip_suffix(sidecar)?.strip_suffix(PARTIAL_SUFFIX));
    unfinished.is_some_and(|copy| copy_stamp_of(copy, ledger).is_some())
}

/// Map a SQLite failure to an I/O one; `SQLITE_FULL` becomes
/// `StorageFull`, the same kind a full disk gives a plain file write.
fn copy_io_error(err: rusqlite::Error) -> std::io::Error {
    let kind = if err.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        std::io::ErrorKind::StorageFull
    } else {
        std::io::ErrorKind::Other
    };
    std::io::Error::new(kind, err)
}

/// Where the copies of one ledger go: its directory and its file name.
pub struct CopyPlace {
    pub dir: PathBuf,
    ledger: String,
}

impl CopyPlace {
    pub fn beside(ledger: &Path) -> Self {
        let dir = match ledger.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let ledger = ledger
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self { dir, ledger }
    }

    /// The first name from `now` on, second by second, that nothing has. Only
    /// the process holding the ledger exclusively makes copies, so the name
    /// stays free until it is used. A name that cannot be looked up is an
    /// error, not a free one.
    fn free_name(&self, from_version: i64, now: SystemTime) -> std::io::Result<String> {
        let mut stamp = now;
        loop {
            let name = format!(
                "{}{COPY_INFIX}{from_version}-{}{COPY_SUFFIX}",
                self.ledger,
                copy_stamp(stamp)
            );
            match std::fs::symlink_metadata(self.dir.join(&name)) {
                Ok(_) => stamp += Duration::from_secs(1),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(name),
                Err(error) => return Err(error),
            }
        }
    }
}

/// Copy the ledger open on `src` aside before a schema step: back up into
/// `<copy>.partial`, verify it, rename it into place, log it. Returns the
/// copy's file name. A failure after the partial copy was created tries to
/// remove this ledger's unfinished copies and never a finished one; something
/// already at the partial copy's path is a failure and stays.
pub fn copy_aside(
    src: &Connection,
    place: &CopyPlace,
    from_version: i64,
    attempt: &Attempt<'_>,
) -> std::io::Result<String> {
    let unfinished = place.free_name(from_version, attempt.now)? + PARTIAL_SUFFIX;
    let partial = place.dir.join(&unfinished);
    create_restricted_empty(&partial).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("could not create {unfinished}: {error}"),
        )
    })?;

    let published = write_verified_copy(src, &partial, from_version, attempt).and_then(|()| {
        let name = place.free_name(from_version, attempt.now)?;
        std::fs::rename(&partial, place.dir.join(&name))?;
        Ok(name)
    });
    let name = published.inspect_err(|_| remove_partial_copies(place))?;
    let copy = place.dir.join(&name);

    tracing::info!(
        target: "routectl_usage::db",
        path = %copy.display(),
        from_version,
        to_version = SCHEMA_VERSION,
        "copied usage db aside before upgrading it"
    );
    Ok(name)
}

/// Back up `src` into the empty file at `partial` in one pass, then check
/// the result opens, passes `quick_check` and carries `from_version`.
fn write_verified_copy(
    src: &Connection,
    partial: &Path,
    from_version: i64,
    attempt: &Attempt<'_>,
) -> std::io::Result<()> {
    let mut dst = Connection::open(partial).map_err(copy_io_error)?;
    (attempt.reached)(Stage::CopyOpened, &mut dst).map_err(copy_io_error)?;
    {
        let backup = rusqlite::backup::Backup::new(src, &mut dst).map_err(copy_io_error)?;
        let step = backup.step(-1).map_err(copy_io_error)?;
        if step != rusqlite::backup::StepResult::Done {
            return Err(std::io::Error::other(format!(
                "the copy did not finish ({step:?})"
            )));
        }
    }
    let quick: String = dst
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(copy_io_error)?;
    let version: i64 = dst
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(copy_io_error)?;
    if quick != "ok" || version != from_version {
        return Err(std::io::Error::other(format!(
            "the copy did not verify (quick_check {quick}, schema version {version})"
        )));
    }
    dst.close().map_err(|(_, err)| copy_io_error(err))
}

/// Create `path` empty with mode 0600 on Unix, so the copy is never readable
/// by others while written. Fails when anything is there, a link included.
fn create_restricted_empty(path: &Path) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map(drop)
}

/// The regular files in `dir`, by name.
fn regular_file_names(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

/// Remove `name` in `dir`, logging (not failing on) an error: cleanup never
/// turns a published copy into a refused upgrade.
fn remove_logged(dir: &Path, name: &str) {
    let target = dir.join(name);
    if let Err(error) = std::fs::remove_file(&target) {
        tracing::warn!(
            target: "routectl_usage::db",
            path = %target.display(),
            error = %error,
            "could not remove an old usage db copy"
        );
    }
}

/// Remove every unfinished copy at `place`. Only for the process that holds
/// the ledger exclusively: anyone else's copy could still be in the making.
pub fn remove_partial_copies(place: &CopyPlace) {
    let CopyPlace { dir, ledger } = place;
    match regular_file_names(dir) {
        Ok(names) => names
            .iter()
            .filter(|n| is_partial_copy(n, ledger))
            .for_each(|n| remove_logged(dir, n)),
        Err(error) => warn_unlisted(dir, &error),
    }
}

/// Keep `published` and the newest `COPIES_KEPT - 1` other copies of
/// the ledger at `place`, ordered by the stamp in the name (never by mtime), and
/// remove the rest. `published` is kept whatever its stamp: a clock set back
/// gives it the oldest one, and it is the only copy of the state just
/// upgraded.
pub fn prune_copies(place: &CopyPlace, published: &str) {
    let CopyPlace { dir, ledger } = place;
    let names = match regular_file_names(dir) {
        Ok(names) => names,
        Err(error) => return warn_unlisted(dir, &error),
    };
    let mut others: Vec<(&str, &String)> = names
        .iter()
        .filter(|n| n.as_str() != published)
        .filter_map(|n| copy_stamp_of(n, ledger).map(|stamp| (stamp, n)))
        .collect();
    others.sort_unstable();
    let surplus = others.len().saturating_sub(COPIES_KEPT - 1);
    for (_, name) in &others[..surplus] {
        remove_logged(dir, name);
    }
}

fn warn_unlisted(dir: &Path, error: &std::io::Error) {
    tracing::warn!(
        target: "routectl_usage::db",
        path = %dir.display(),
        error = %error,
        "could not list old usage db copies"
    );
}

/// Run the migration ladder with every step's transaction begun IMMEDIATE.
///
/// A step reads the schema before it alters it. A DEFERRED transaction that
/// upgrades from that read to a write while another connection holds the write
/// lock gets `SQLITE_BUSY` at once, without consulting the busy handler; an
/// IMMEDIATE begin takes the write lock first and so waits out the busy
/// timeout. The connection returns to DEFERRED afterwards so later
/// transactions on it (read snapshots included) do not take the write lock.
pub fn migrate_holding_the_write_lock(conn: &mut Connection) -> Result<i64, MigrateError> {
    conn.set_transaction_behavior(TransactionBehavior::Immediate);
    let migrated = migrate_to_current(conn, now_epoch_ms());
    conn.set_transaction_behavior(TransactionBehavior::Deferred);
    migrated
}

/// Open the usage DB at `path` for reading only. Unlike `open`, this does
/// NOT create the database file, chmod it, switch journal modes, or migrate:
/// the daemon is the sole writer and may be live, and a viewer must not mutate
/// the file out from under it. One side effect remains: opening a WAL
/// database while its `-wal` / `-shm` sidecars are missing (daemon stopped)
/// creates an empty `-wal` and a 32 KB `-shm`. They are never deleted and no
/// data is written to them. WAL readers do not block the writer, but a busy
/// timeout is still set for safety. A missing file or a missing `requests`
/// table surfaces as `NoData` so the CLI can print a friendly message; a
/// DB whose schema version does not exactly match this binary surfaces as
/// `VersionTooNew` or `VersionTooOld` rather than being misread or crashing
/// on a missing column.
pub fn open_readonly(path: impl AsRef<Path>) -> Result<UsageDb, OpenError> {
    open_readonly_with_timeout(path, BUSY_TIMEOUT_MS, false)
}

/// Open the usage DB at `path` for reading only with a small busy timeout,
/// for the status surface that polls under load. Like `open_readonly` it
/// does NOT create the database file, chmod, migrate, or switch journal
/// modes (the daemon is the sole writer and may be live), though it too
/// creates an empty `-wal` and a 32 KB `-shm` when a WAL database's sidecars
/// are missing (never deleting them or writing data to them). It classifies a missing file /
/// missing `requests` table / schema mismatch identically (`NoData`,
/// `VersionTooNew`, `VersionTooOld`). It differs in two ways: the busy
/// timeout is `FASTFAIL_BUSY_TIMEOUT_MS` (well under the CLI viewer's 5s) so
/// a poll loop sheds to a busy error instead of holding a request open for
/// seconds; and it confirms WAL by READING the journal-mode pragma without
/// mutating it, failing closed with `NotWal` on any other mode rather than
/// risk reader/writer contention on a live writer's DB.
pub fn open_readonly_fastfail(path: impl AsRef<Path>) -> Result<UsageDb, OpenError> {
    open_readonly_with_timeout(path, FASTFAIL_BUSY_TIMEOUT_MS, true)
}

/// Shared read-only open sequence behind [`open_readonly`] and
/// [`open_readonly_fastfail`]: reject a missing file as `NoData`, open the
/// file `SQLITE_OPEN_READ_ONLY` (never `CREATE`, so a missing database file is
/// still rejected and never created or migrated). It then applies
/// `busy_timeout_ms`, verifies the schema version matches this binary, and
/// treats a missing `requests` table as `NoData`. When `check_wal` is set it
/// additionally confirms WAL by READING the journal-mode pragma (never writing
/// it), failing closed with `NotWal`. Neither path creates the database file,
/// chmods, migrates, or switches journal modes, because the daemon is the sole
/// writer and may be live. The one file-system side effect is SQLite's own:
/// reading a WAL database whose `-wal` / `-shm` sidecars are missing (daemon
/// stopped) creates an empty `-wal` and a 32 KB `-shm`, which this open never
/// deletes or writes data to.
fn open_readonly_with_timeout(
    path: impl AsRef<Path>,
    busy_timeout_ms: u64,
    check_wal: bool,
) -> Result<UsageDb, OpenError> {
    let path = path.as_ref().to_path_buf();
    if !path.exists() {
        return Err(OpenError::NoData {
            path: path.display().to_string(),
        });
    }

    let conn =
        Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|source| {
            OpenError::Open {
                path: path.display().to_string(),
                source,
            }
        })?;

    conn.busy_timeout(Duration::from_millis(busy_timeout_ms))
        .map_err(OpenError::Pragma)?;

    verify_readable_version(&conn, &path)?;
    ensure_requests_table(&conn, &path)?;
    if check_wal {
        verify_wal_readonly(&conn)?;
    }

    Ok(UsageDb { conn, path })
}

/// Reject a DB whose on-disk `PRAGMA user_version` is out of range for this
/// binary. Too-new means the layout is unknown; too-old means the schema has
/// unmigrated columns that would produce raw SQLite errors on first query.
/// Equal is the only readable state for a non-migrating viewer.
fn verify_readable_version(conn: &Connection, path: &Path) -> Result<(), OpenError> {
    let found: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(OpenError::Pragma)?;
    if found > SCHEMA_VERSION {
        return Err(OpenError::VersionTooNew {
            path: resolved_ledger(path).display().to_string(),
            found,
            supported: SCHEMA_VERSION,
        });
    }
    if found < SCHEMA_VERSION {
        return Err(OpenError::VersionTooOld {
            found,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(())
}

/// Treat a DB that exists but has no `requests` table (a fresh,
/// never-written file) as having no usage data yet. A missing table makes
/// the existence probe return zero rows (`QueryReturnedNoRows`); any other
/// SQLite error (corruption, I/O, lock) is a real failure and must surface
/// as such rather than being masked as "no data".
fn ensure_requests_table(conn: &Connection, path: &Path) -> Result<(), OpenError> {
    match conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='requests'",
        [],
        |_| Ok(()),
    ) {
        Ok(()) => Ok(()),
        Err(rusqlite::Error::QueryReturnedNoRows) => Err(OpenError::NoData {
            path: path.display().to_string(),
        }),
        Err(source) => Err(OpenError::Open {
            path: path.display().to_string(),
            source,
        }),
    }
}

/// Confirm the connection's journal mode is WAL by READING the pragma,
/// never writing it. Unlike `enable_wal`, which uses a writing pragma, a
/// read-only viewer must not flip journal modes on a live writer's DB; a
/// non-WAL journal risks reader/writer contention, so this fails closed
/// with `NotWal` rather than proceeding.
fn verify_wal_readonly(conn: &Connection) -> Result<(), OpenError> {
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .map_err(OpenError::Pragma)?;
    if mode.eq_ignore_ascii_case("wal") {
        Ok(())
    } else {
        Err(OpenError::NotWal { found: mode })
    }
}

/// SQLite busy timeout for this open path, in milliseconds. The
/// one-writer/N-reader contract must not rely on a crate default.
pub const BUSY_TIMEOUT_MS: u64 = 5000;

/// SQLite busy timeout, in milliseconds, for work that must give up quickly
/// rather than wait for a lock. The fast-fail read-only open path uses it
/// because the status surface polls under load and must not hold a request open
/// for seconds; the one-time clear uses it for each lock it waits for. Far
/// smaller than `BUSY_TIMEOUT_MS`.
pub const FASTFAIL_BUSY_TIMEOUT_MS: u64 = 50;

const _: () = assert!(FASTFAIL_BUSY_TIMEOUT_MS < BUSY_TIMEOUT_MS);

/// Switch the connection to WAL and confirm the mode actually took. On
/// some filesystems the pragma is silently ignored and the journal stays
/// e.g. "delete"; the daemon-writer + direct-CLI-reader concurrency
/// contract depends on WAL, so a non-WAL result is a hard error.
pub fn enable_wal(conn: &Connection) -> Result<(), OpenError> {
    let mode: String = conn
        .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
        .map_err(OpenError::Pragma)?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(OpenError::Pragma(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some(format!("journal_mode is '{mode}', expected 'wal'")),
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "db_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "db_copy_aside_tests.rs"]
mod copy_aside_tests;
