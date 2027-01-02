//! How much room this user can still write in a directory.

use std::io;
use std::path::Path;

/// Bytes this user can still write in `dir`, or `None` when the system does
/// not say. `None` is neither "none left" nor "plenty".
pub fn free_room(dir: &Path) -> Option<u64> {
    match available(dir) {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            tracing::debug!(
                target: "routectl_usage::db",
                error = %error,
                "free room beside the usage db is unknown"
            );
            None
        }
    }
}

#[cfg(unix)]
fn available(dir: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(dir)?;
    stat.f_bavail
        .checked_mul(stat.f_frsize)
        .ok_or_else(|| io::Error::other("the reported room does not fit in 64 bits"))
}

#[cfg(windows)]
fn available(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    wide.push(0);
    let mut available = 0_u64;
    // SAFETY: `wide` ends in its only NUL and outlives the call; `available`
    // is a live, writable, aligned u64; the call accepts null for the two
    // outputs that are not wanted.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_has_a_known_room_and_a_missing_one_is_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");

        assert!(free_room(dir.path()).is_some_and(|bytes| bytes > 0));
        assert_eq!(free_room(&dir.path().join("missing")), None);
    }

    #[test]
    fn a_path_with_an_inner_nul_is_unknown() {
        assert_eq!(free_room(Path::new("/\0/tmp")), None);
    }
}
