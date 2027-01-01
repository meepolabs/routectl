//! What an open does with the temp files that a killed save of the
//! credentials file left beside it.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use routectl_testkit::block_on_with_capture;

use crate::oauth::store::scripted::ScriptedRefreshFlow;
use crate::oauth::store::test_support::*;

const LEFTOVER: &str = ".credentials.json.routectl.tmp.aZ09bY";
const OLD_NAME: &str = ".tmp.aZ09bY";
/// Ends an open that waits for good.
const TOO_LATE: Duration = Duration::from_mins(1);

/// A folder where one login was saved.
struct Folder {
    dir: tempfile::TempDir,
    path: PathBuf,
}

impl Folder {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let store = OAuthStore::open(&path).await.unwrap();
        store
            .write_record("anthropic", rec_at(unix_now() + 3600))
            .await
            .unwrap();
        Self { dir, path }
    }

    fn put(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, b"left by a save").unwrap();
        path
    }

    fn names(&self) -> Vec<String> {
        names_in(self.dir.path())
    }
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[derive(Clone, Copy, Debug)]
enum Open {
    Strict,
    OrDegraded,
    Scripted,
}

impl Open {
    const ALL: [Self; 3] = [Self::Strict, Self::OrDegraded, Self::Scripted];

    async fn run(self, path: &Path) -> OAuthResult<OAuthStore> {
        match self {
            Self::Strict => OAuthStore::open(path).await,
            Self::OrDegraded => OAuthStore::open_or_degraded(path).await,
            Self::Scripted => {
                let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::Transient));
                OAuthStore::open_with_scripted_refresh_for_tests(path, flow).await
            }
        }
    }
}

#[tokio::test]
async fn every_open_removes_a_leftover_also_beside_a_damaged_file() {
    for open in Open::ALL {
        for is_damaged in [false, true] {
            // Arrange
            let folder = Folder::new().await;
            if is_damaged {
                write_creds_0600(&folder.path, b"not json");
            }
            let before = folder.names();
            folder.put(LEFTOVER);

            // Act
            let opened = open.run(&folder.path).await;

            // Assert
            let must_open = !is_damaged || matches!(open, Open::OrDegraded);
            assert_eq!(opened.is_ok(), must_open, "{open:?} {is_damaged}");
            assert_eq!(folder.names(), before, "{open:?} {is_damaged}");
        }
    }
}

#[tokio::test]
async fn an_open_removes_nothing_that_only_resembles_a_leftover() {
    // Arrange
    let folder = Folder::new().await;
    let kept = [
        OLD_NAME,
        ".credentials.json.routectl.tmp.",
        ".credentials.json.routectl.tmp.aZ09b",
        ".credentials.json.routectl.tmp.aZ09bYx",
        ".credentials.json.routectl.tmp.aZ09b-",
        ".credentials.json.routectl.tmp.aZ09\u{e9}",
        ".credentials.json.routectl.tmp.aZ09b\u{e9}",
        ".credentials.json.routectl.tmp.aZ09bY.bak",
        ".other.json.routectl.tmp.aZ09bY",
        "credentials.json.routectl.tmp.aZ09bY",
        "x.credentials.json.routectl.tmp.aZ09bY",
    ];
    for name in kept {
        folder.put(name);
    }
    let directory = ".credentials.json.routectl.tmp.folder";
    std::fs::create_dir(folder.dir.path().join(directory)).unwrap();
    #[cfg(unix)]
    {
        let target = folder.put("target");
        let link = folder
            .dir
            .path()
            .join(".credentials.json.routectl.tmp.symlnk");
        std::os::unix::fs::symlink(target, link).unwrap();
    }
    let before = folder.names();
    folder.put(LEFTOVER);

    // Act
    OAuthStore::open(&folder.path).await.unwrap();

    // Assert
    assert_eq!(folder.names(), before);
}

#[tokio::test]
async fn an_open_neither_waits_for_a_held_lock_nor_removes_anything_under_it() {
    // Arrange
    let folder = Folder::new().await;
    let leftover = folder.put(LEFTOVER);
    let lock = File::options()
        .write(true)
        .open(folder.dir.path().join("credentials.json.lock"))
        .unwrap();
    lock.lock().unwrap();

    // Act
    let opened = tokio::time::timeout(TOO_LATE, OAuthStore::open(&folder.path)).await;
    let is_kept = leftover.exists();
    // Closing it is not enough: a process that another test starts can hold a
    // copy of the descriptor for a moment.
    lock.unlock().unwrap();

    // Assert
    let store = opened
        .expect("the open does not wait for the lock")
        .unwrap();
    assert_eq!(store.list().await.len(), 1);
    assert!(is_kept);
    OAuthStore::open(&folder.path).await.unwrap();
    assert!(!leftover.exists(), "the free lock lets it be removed");
}

const SAVE_ENV: &str = "ROUTECTL_TEST_SAVE_LOGIN";

/// A second process that is saving a login: its temp file is written and not
/// yet renamed.
fn start_a_save(path: &Path) -> SecondProcess {
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::saves_a_login_when_run_as_the_second_process");
    SecondProcess::start(&test, SAVE_ENV, path, "written\n")
}

#[test]
fn saves_a_login_when_run_as_the_second_process() {
    let Some(path) = std::env::var_os(SAVE_ENV) else {
        return;
    };
    crate::atomic_write::BEFORE_RENAME
        .set(|| say_and_wait_to_go_on("written\n", TO_START))
        .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let store = OAuthStore::open(PathBuf::from(path)).await.unwrap();
        store
            .write_record("codex", rec_at(unix_now() + 3600))
            .await
            .unwrap();
    });
}

#[tokio::test]
async fn an_open_leaves_the_temp_file_of_a_save_in_a_second_process() {
    // Arrange
    let folder = Folder::new().await;
    let idle = folder.names();
    let saving = start_a_save(&folder.path);
    let during = folder.names();
    assert_eq!(during.len(), idle.len() + 1, "{during:?}");

    // Act
    OAuthStore::open(&folder.path).await.unwrap();

    // Assert
    assert_eq!(folder.names(), during);
    assert!(saving.finish().success());
    assert_eq!(folder.names(), idle);
    let store = OAuthStore::open(&folder.path).await.unwrap();
    assert_eq!(store.list().await.len(), 2, "the save completed");
}

#[tokio::test]
async fn an_open_removes_what_a_second_process_killed_while_saving_left() {
    // Arrange
    let folder = Folder::new().await;
    let idle = folder.names();
    drop(start_a_save(&folder.path));
    assert_eq!(folder.names().len(), idle.len() + 1);

    // Act
    let store = OAuthStore::open(&folder.path).await.unwrap();

    // Assert
    assert_eq!(folder.names(), idle);
    assert_eq!(store.list().await.len(), 1);
}

/// Whether this user can list `dir` and create a file in it. Root can,
/// whatever the mode.
#[cfg(unix)]
fn can_list_and_change(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok() && tempfile::tempfile_in(dir).is_ok()
}

#[cfg(unix)]
#[tokio::test]
async fn an_open_succeeds_when_the_folder_cannot_be_listed_or_changed() {
    use std::os::unix::fs::PermissionsExt;
    for mode in [0o300, 0o500] {
        // Arrange
        let folder = Folder::new().await;
        let leftover = folder.put(LEFTOVER);
        set_mode(folder.dir.path(), mode);
        let is_removable = can_list_and_change(folder.dir.path());

        // Act
        let opened = OAuthStore::open(&folder.path).await;
        let after = std::fs::metadata(folder.dir.path()).unwrap().permissions();
        set_mode(folder.dir.path(), 0o700);

        // Assert
        assert_eq!(opened.unwrap().list().await.len(), 1, "{mode:o}");
        assert_eq!(after.mode() & 0o777, mode);
        assert_eq!(leftover.exists(), !is_removable, "{mode:o}");
    }
}

#[tokio::test]
async fn an_open_creates_neither_a_folder_nor_a_lock_file() {
    for open in Open::ALL {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("absent");
        let present = dir.path().join("present");
        std::fs::create_dir(&present).unwrap();
        #[cfg(unix)]
        set_mode(&present, 0o755);
        std::fs::write(present.join(LEFTOVER), b"left by a save").unwrap();

        // Act
        for folder in [&absent, &present] {
            open.run(&folder.join("credentials.json")).await.unwrap();
        }

        // Assert
        assert!(!absent.exists(), "{open:?}");
        assert_eq!(names_in(&present), [LEFTOVER], "{open:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&present).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755, "{open:?}");
        }
    }
}

#[test]
fn a_removal_logs_its_count_and_no_name() {
    let (folder, events) = block_on_with_capture(async {
        let folder = Folder::new().await;
        folder.put(LEFTOVER);
        folder.put(".credentials.json.routectl.tmp.000000");
        OAuthStore::open(&folder.path).await.unwrap();
        folder
    });

    let removals: Vec<_> = events
        .iter()
        .filter(|event| event.field("removed").is_some())
        .collect();
    assert_eq!(removals.len(), 1, "{events:?}");
    assert_eq!(removals[0].field("removed"), Some("2"));
    let logged = format!("{events:?}");
    for private in [".routectl.tmp.", folder.dir.path().to_str().unwrap()] {
        assert!(!logged.contains(private), "{logged}");
    }
}
