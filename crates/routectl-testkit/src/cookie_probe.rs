//! A probe at a cookie-jar path inside a test's own scratch tree that
//! reports, independently, whether a process opened the path for reading and
//! whether the file at the path was replaced.
//!
//! Detection limits:
//!
//! - Read detection sees only BLOCKING opens for reading. The path is a FIFO
//!   with a watcher thread blocked opening it for writing; a reader's open
//!   completes that open. A non-blocking open, or a `stat`, goes unseen.
//! - Write detection is a change of inode or file type at the path, which is
//!   what an atomic temp-file-plus-rename save produces. An in-place write
//!   through an existing descriptor goes unseen.
//!
//! Unix only: a FIFO is the read detector.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The variable that overrides the default cookie-jar path.
const OVERRIDE_ENV: &str = "ROUTECTL_COOKIE_FILE";

/// Run `body` in a child of this test binary (see
/// [`crate::child_process::in_child`]) whose `ROUTECTL_COOKIE_FILE` names a
/// not-yet-existing `chatgpt.json` in a scratch folder the parent owns for the
/// whole child run. `body` gets that override path and the child's scratch
/// config home; the parent's environment is never changed.
pub fn in_child_with_cookie_override(module: &str, test: &str, body: impl FnOnce(&Path, &Path)) {
    let scratch = tempfile::tempdir().expect("override scratch");
    let folder = scratch.path().join("override");
    std::fs::create_dir(&folder).expect("override folder");
    let planned = folder.join("chatgpt.json").display().to_string();
    crate::child_process::in_child(module, test, &[(OVERRIDE_ENV, planned)], |home| {
        let named = std::env::var_os(OVERRIDE_ENV).expect("the child carries the override");
        body(Path::new(&named), home);
    });
}

/// How long the drop waits for the watcher thread to see its release.
const RELEASE_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);

/// A FIFO at a cookie-jar path, watched for reads and replacement.
pub struct CookieFileProbe {
    path: PathBuf,
    release_link: PathBuf,
    inode: (u64, u64),
    reads: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

impl CookieFileProbe {
    /// Create a FIFO at `path` and start watching it. `path` must be absolute,
    /// must not exist yet, and its parent folder must exist under the
    /// process temp dir, so the probe only ever sits in a scratch tree the
    /// caller owns.
    ///
    /// # Panics
    ///
    /// When `path` fails those conditions or the FIFO cannot be made.
    pub fn arm(path: &Path) -> Self {
        assert_in_scratch(path);
        let name = path.file_name().expect("a file name").to_string_lossy();
        let release_link = path.with_file_name(format!(".{name}.probe-release"));
        make_fifo(&release_link);
        std::fs::hard_link(&release_link, path).expect("link the probe FIFO at the path");
        let inode = inode_of(path).expect("stat the armed probe");
        let reads = Arc::new(AtomicUsize::new(0));
        let released = Arc::new(AtomicBool::new(false));
        let watcher = spawn_watcher(&release_link, Arc::clone(&reads), Arc::clone(&released));
        Self {
            path: path.to_path_buf(),
            release_link,
            inode,
            reads,
            released,
            watcher: Some(watcher),
        }
    }

    /// The probed path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True once a blocking open for reading of the FIFO completed, polled
    /// until `within` passes. `Duration::ZERO` checks once.
    pub fn was_read_within(&self, within: Duration) -> bool {
        poll_until(within, || self.reads.load(Ordering::SeqCst) > 0)
    }

    /// True once the path no longer names the armed FIFO (another inode, or
    /// nothing), polled until `within` passes. `Duration::ZERO` checks once.
    pub fn was_replaced_within(&self, within: Duration) -> bool {
        poll_until(within, || inode_of(&self.path) != Some(self.inode))
    }
}

impl Drop for CookieFileProbe {
    fn drop(&mut self) {
        self.released.store(true, Ordering::SeqCst);
        // A read-write open of a FIFO never blocks on Linux and completes the
        // watcher's pending write open. The link still names the FIFO after
        // a rename replaced the probed path.
        let release = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.release_link);
        let Some(watcher) = self.watcher.take() else {
            return;
        };
        let deadline = Instant::now() + RELEASE_GRACE;
        while !watcher.is_finished() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
        drop(release);
        if watcher.is_finished() {
            let _ = watcher.join();
        } else {
            eprintln!(
                "cookie probe watcher at {} did not see its release; detached",
                self.path.display()
            );
        }
    }
}

fn assert_in_scratch(path: &Path) {
    assert!(path.is_absolute(), "probe path must be absolute");
    assert!(
        std::fs::symlink_metadata(path).is_err(),
        "probe path {} already exists",
        path.display()
    );
    let parent = path
        .parent()
        .expect("a parent folder")
        .canonicalize()
        .expect("the probe's parent folder exists");
    let temp = std::env::temp_dir()
        .canonicalize()
        .expect("resolve the temp dir");
    assert!(
        parent.starts_with(&temp) && parent != temp,
        "probe path {} is not inside a scratch folder under {}",
        path.display(),
        temp.display()
    );
}

fn make_fifo(path: &Path) {
    let status = std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(
        status.success(),
        "mkfifo {} failed: {status}",
        path.display()
    );
    let file_type = std::fs::symlink_metadata(path)
        .expect("stat the FIFO")
        .file_type();
    assert!(file_type.is_fifo(), "{} is not a FIFO", path.display());
}

fn inode_of(path: &Path) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

/// Opens the FIFO through `fifo`, a second link that keeps naming it after
/// the probed path is replaced, so a regular file renamed over the probed
/// path never counts as a read.
fn spawn_watcher(
    fifo: &Path,
    reads: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
) -> JoinHandle<()> {
    let fifo = fifo.to_path_buf();
    std::thread::Builder::new()
        .name("cookie-probe-watcher".into())
        .spawn(move || {
            loop {
                let opened: std::io::Result<File> = OpenOptions::new().write(true).open(&fifo);
                if released.load(Ordering::SeqCst) {
                    return;
                }
                if opened.is_err() {
                    std::thread::sleep(POLL);
                    continue;
                }
                reads.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("start the probe watcher")
}

fn poll_until(within: Duration, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
#[path = "cookie_probe_tests.rs"]
mod tests;
