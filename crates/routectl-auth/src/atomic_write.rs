//! Crate-internal atomic writer for owner-only secret files.
//!
//! One shared implementation of the temp-file + fsync + rename +
//! force-`0o600` sequence used by every routectl-auth writer that puts
//! long-lived secrets on disk (the OAuth credentials store, the
//! secret-capture primitive). It force-sets `0o600`: unlike the
//! operator-owned `config.toml` writer in routectl-router (which
//! PRESERVES the existing mode), a secrets file has one correct mode and
//! a routectl writer always asserts it.
//!
//! Durability: the temp file is fsynced before the rename, and the
//! PARENT DIRECTORY is fsynced after it on unix. `rename` is atomic for
//! concurrent readers, but the new directory entry is not durable across
//! a crash/power loss until the directory itself is flushed -- without
//! the parent fsync a crash right after this returns can roll the
//! directory entry back to the pre-rename file even though the temp
//! file's own contents were already on stable storage. Whether a
//! parent-fsync failure is fatal is a per-caller choice expressed via
//! [`FsyncPolicy`]: secret writers demand [`FsyncPolicy::Strict`], while
//! non-secret consumers may accept the weaker [`FsyncPolicy::BestEffort`]
//! guarantee. Off unix the parent fsync is not attempted, so neither
//! policy can fail on it there.

// This writer stays unconditional (not behind the `oauth` feature)
// because the crate-wide secret-capture primitive consumes it on every
// build, lean or not; the OAuth credentials store is an additional caller
// only when `oauth` is enabled.

use std::ffi::OsStr;
use std::path::Path;

/// How many random ASCII letters and digits end the name of a temp file.
pub(crate) const TEMP_RANDOM_LEN: usize = 6;

/// How a parent-directory fsync failure is treated after the rename.
///
/// The temp-file fsync and the atomic rename are always fatal; this
/// policy governs ONLY the final parent-directory fsync (step 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsyncPolicy {
    /// A parent-directory fsync failure is fatal and returns `Err`. Until
    /// the directory entry is flushed the rename is not durable across a
    /// crash, so secret-file writers demand it.
    Strict,
    /// A parent-directory fsync failure is swallowed. The rename already
    /// succeeded and the file contents were fsynced; the caller accepts
    /// the weaker crash-durability guarantee.
    BestEffort,
}

/// Atomically write `bytes` to `path` as an owner-only (`0o600`) file,
/// treating a parent-directory fsync failure as fatal
/// ([`FsyncPolicy::Strict`]).
///
/// This is the strict entry point used by secret-file writers. Callers
/// that need best-effort parent-fsync semantics call
/// [`write_0600_atomic_with_policy`] with [`FsyncPolicy::BestEffort`].
///
/// Returns a human-readable error string on failure; callers map it to
/// their own error type. After an error `path` holds the old content, or the
/// new one when only the flush of the parent directory failed: the rename
/// comes before it. The temp file is cleaned up by its `Drop`.
pub fn write_0600_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_0600_atomic_with_policy(path, bytes, FsyncPolicy::Strict)
}

/// Atomically write `bytes` to `path` as an owner-only (`0o600`) file.
///
/// Steps:
///   1. Ensure the parent directory exists with `0o700` (idempotent and
///      self-healing on every call).
///   2. Create a temp file in the SAME directory, forcing `0o600` BEFORE
///      any bytes are written so a partial write never has wider perms.
///   3. Write the bytes and fsync the temp file.
///   4. Atomically rename the temp file over `path`.
///   5. Re-chmod `path` to `0o600` as defense-in-depth.
///   6. On unix, fsync the parent directory so the rename is durable --
///      fatal under [`FsyncPolicy::Strict`], swallowed under
///      [`FsyncPolicy::BestEffort`]. Elsewhere this step is skipped.
///
/// Returns a human-readable error string on failure; callers map it to
/// their own error type. After an error `path` holds the old content, or the
/// new one when only the flush of the parent directory failed: the rename
/// comes before it. The temp file is cleaned up by its `Drop`.
pub fn write_0600_atomic_with_policy(
    path: &Path,
    bytes: &[u8],
    fsync_policy: FsyncPolicy,
) -> Result<(), String> {
    write_0600_atomic_via(path, bytes, fsync_policy, OsStr::new(".tmp."))
}

/// [`write_0600_atomic_with_policy`] whose temp file is named `temp_prefix`
/// and [`TEMP_RANDOM_LEN`] random characters.
pub(crate) fn write_0600_atomic_via(
    path: &Path,
    bytes: &[u8],
    fsync_policy: FsyncPolicy,
    temp_prefix: &OsStr,
) -> Result<(), String> {
    use std::io::Write as _;

    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent directory: {}", path.display()))?;

    ensure_dir_0700(parent)?;

    let mut tmp = tempfile::Builder::new()
        .prefix(temp_prefix)
        .rand_bytes(TEMP_RANDOM_LEN)
        .tempfile_in(parent)
        .map_err(|e| format!("tempfile in {}: {e}", parent.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod tempfile: {e}"))?;
    }

    tmp.write_all(bytes)
        .map_err(|e| format!("write tempfile: {e}"))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("fsync tempfile: {e}"))?;

    #[cfg(test)]
    if let Some(hook) = BEFORE_RENAME.get() {
        hook();
    }

    tmp.persist(path)
        .map_err(|e| format!("rename to {}: {e}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }

    let parent_fsync = sync_parent_dir(parent, cfg!(unix), |dir| {
        std::fs::File::open(dir).and_then(|d| d.sync_all())
    });
    match fsync_policy {
        FsyncPolicy::Strict => {
            parent_fsync.map_err(|e| format!("fsync parent {}: {e}", parent.display()))?;
        }
        FsyncPolicy::BestEffort => {
            let _ = parent_fsync;
        }
    }

    Ok(())
}

/// Test seam: runs in every write of this process between the flush of the
/// temp file and the rename. Set it only in a process that runs one test.
#[cfg(test)]
pub(crate) static BEFORE_RENAME: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Run `sync` on `parent` when `is_unix`; otherwise succeed without calling
/// it. Windows has no directory-entry flush through a read-only `File::open`
/// handle (`FlushFileBuffers` needs `GENERIC_WRITE`), so attempting it there
/// would fail every [`FsyncPolicy::Strict`] write.
fn sync_parent_dir(
    parent: &Path,
    is_unix: bool,
    sync: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if !is_unix {
        return Ok(());
    }
    sync(parent)
}

/// Create `dir` (and ancestors) if absent and force `0o700`. Idempotent:
/// re-asserting the mode on every save self-heals a directory the
/// operator chmodded wider by accident.
pub fn ensure_dir_0700(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create_dir_all {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_residue(dir: &Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.contains(".tmp."))
            })
            .collect()
    }

    #[test]
    fn writes_bytes_to_target() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        write_0600_atomic(&path, b"payload").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"payload");
    }

    #[test]
    fn creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("b").join("secret");
        write_0600_atomic(&path, b"x").unwrap();
        assert!(path.exists());
    }

    #[test]
    fn overwrites_and_leaves_no_temp_residue() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        write_0600_atomic(&path, b"first").unwrap();
        write_0600_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        assert!(
            tmp_residue(dir.path()).is_empty(),
            "atomic write left tempfiles: {:?}",
            tmp_residue(dir.path())
        );
    }

    #[test]
    fn error_on_missing_parent_leaves_no_residue() {
        let dir = tempfile::tempdir().unwrap();
        // A path whose parent is a FILE (not a directory) forces the
        // parent-dir creation to fail; nothing must be persisted.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"i am a file").unwrap();
        let path = blocker.join("secret");
        let err = write_0600_atomic(&path, b"x").unwrap_err();
        assert!(err.contains("create_dir_all"), "got: {err}");
        assert!(tmp_residue(dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn sets_0600_on_target_and_0700_on_parent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("nested");
        let path = parent.join("secret");
        write_0600_atomic(&path, b"x").unwrap();

        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "file must be 0600, got {file_mode:o}");

        let dir_mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "parent must be 0700, got {dir_mode:o}");
    }

    #[cfg(unix)]
    #[test]
    fn best_effort_policy_still_writes_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        write_0600_atomic_with_policy(&path, b"payload", FsyncPolicy::BestEffort).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"payload");
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600, "file must be 0600, got {file_mode:o}");
    }

    #[test]
    fn parent_sync_is_skipped_off_unix_without_calling_sync() {
        let dir = tempfile::tempdir().unwrap();
        let mut called = false;
        let result = sync_parent_dir(dir.path(), false, |_| {
            called = true;
            Err(std::io::Error::other("directory flush refused"))
        });
        assert!(result.is_ok(), "got: {result:?}");
        assert!(!called, "the directory sync must not run off unix");
    }

    #[test]
    fn parent_sync_error_propagates_on_unix() {
        let dir = tempfile::tempdir().unwrap();
        let mut synced = None;
        let err = sync_parent_dir(dir.path(), true, |p| {
            synced = Some(p.to_path_buf());
            Err(std::io::Error::other("directory flush refused"))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "directory flush refused");
        assert_eq!(synced.as_deref(), Some(dir.path()));
    }

    #[cfg(unix)]
    #[test]
    fn re_asserts_0700_on_a_widened_parent() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("nested");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = parent.join("secret");
        write_0600_atomic(&path, b"x").unwrap();
        let dir_mode = std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "parent must be re-narrowed to 0700");
    }
}
