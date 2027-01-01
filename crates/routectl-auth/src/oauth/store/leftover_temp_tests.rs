//! The temp files that a killed save of the credentials file left beside it:
//! the next update that can read that file removes them, also one that writes
//! nothing, and opening a store changes nothing on disk.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use routectl_testkit::{CapturedEvent, block_on_with_capture};

use crate::oauth::file_io::stuck_leftovers;
use crate::oauth::file_io::write_fault::{self, WriteFault};
use crate::oauth::store::scripted::ScriptedRefreshFlow;
use crate::oauth::store::test_support::*;

const PREFIX: &str = ".credentials.json.routectl.tmp.";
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

    /// Save one more login, as another process does.
    async fn save(&self) {
        let store = OAuthStore::open(&self.path).await.unwrap();
        store
            .write_record("xai", rec_at(unix_now() + 3600))
            .await
            .unwrap();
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

/// What each removal logged: the files removed, and those that stayed.
fn removals_in(events: &[CapturedEvent]) -> Vec<(&str, &str)> {
    events
        .iter()
        .filter_map(|event| Some((event.field("removed")?, event.field("failed")?)))
        .collect()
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
async fn no_open_removes_a_leftover_also_beside_a_damaged_file() {
    for open in Open::ALL {
        for is_damaged in [false, true] {
            // Arrange
            let folder = Folder::new().await;
            if is_damaged {
                write_creds_0600(&folder.path, b"not json");
            }
            folder.put(LEFTOVER);
            let before = folder.names();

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
async fn the_logout_of_an_absent_login_removes_a_leftover_and_writes_nothing() {
    // Arrange
    let folder = Folder::new().await;
    let idle = folder.names();
    let file = std::fs::read(&folder.path).unwrap();
    folder.put(LEFTOVER);
    let store = OAuthStore::open(&folder.path).await.unwrap();

    // Act
    let was_present = store.logout("codex").await.unwrap();

    // Assert
    assert!(!was_present);
    assert_eq!(folder.names(), idle);
    assert_eq!(std::fs::read(&folder.path).unwrap(), file);
}

#[tokio::test]
async fn an_update_without_a_login_file_removes_a_leftover_and_creates_no_file() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(LEFTOVER), b"left by a save").unwrap();
    let store = OAuthStore::open(dir.path().join("credentials.json"))
        .await
        .unwrap();

    // Act
    let was_present = store.logout("codex").await.unwrap();

    // Assert
    assert!(!was_present);
    assert_eq!(names_in(dir.path()), ["credentials.json.lock"]);
}

#[tokio::test]
async fn a_save_that_fails_on_a_full_disk_has_removed_a_leftover() {
    // Arrange
    let folder = Folder::new().await;
    let idle = folder.names();
    let file = std::fs::read(&folder.path).unwrap();
    let store = OAuthStore::open(&folder.path).await.unwrap();
    write_fault::set(&folder.path, Some(WriteFault::DiskFull));
    folder.put(LEFTOVER);

    // Act
    let login = rec_at(unix_now() + 3600);
    let saved = store.write_record("xai", login).await;

    // Assert
    assert!(matches!(saved, Err(OAuthError::Io(_))), "{saved:?}");
    assert_eq!(folder.names(), idle);
    assert_eq!(std::fs::read(&folder.path).unwrap(), file);
}

#[derive(Clone, Copy, Debug)]
enum Unreadable {
    Damaged,
    OtherSchema,
    #[cfg(unix)]
    OpenToOthers,
}

#[tokio::test]
async fn an_update_that_cannot_read_the_login_file_leaves_a_leftover_to_one_that_can() {
    for unreadable in [
        Unreadable::Damaged,
        Unreadable::OtherSchema,
        #[cfg(unix)]
        Unreadable::OpenToOthers,
    ] {
        // Arrange
        let folder = Folder::new().await;
        let idle = folder.names();
        let good = std::fs::read(&folder.path).unwrap();
        let store = OAuthStore::open(&folder.path).await.unwrap();
        match unreadable {
            Unreadable::Damaged => write_creds_0600(&folder.path, b"not json"),
            Unreadable::OtherSchema => {
                write_creds_0600(&folder.path, br#"{"schema_version":99,"providers":{}}"#);
            }
            #[cfg(unix)]
            Unreadable::OpenToOthers => set_mode(&folder.path, 0o644),
        }
        let file = std::fs::read(&folder.path).unwrap();
        let leftover = folder.put(LEFTOVER);
        let before = folder.names();

        // Act
        let login = rec_at(unix_now() + 3600);
        let saved = store.write_record("xai", login.clone()).await;

        // Assert
        let is_expected = match unreadable {
            Unreadable::Damaged => matches!(saved, Err(OAuthError::CorruptedFile { .. })),
            Unreadable::OtherSchema => matches!(saved, Err(OAuthError::SchemaMismatch { .. })),
            #[cfg(unix)]
            Unreadable::OpenToOthers => matches!(saved, Err(OAuthError::NotPermitted(_))),
        };
        assert!(is_expected, "{unreadable:?}: {saved:?}");
        assert_eq!(folder.names(), before, "{unreadable:?}");
        assert_eq!(std::fs::read(&folder.path).unwrap(), file, "{unreadable:?}");
        let kept = std::fs::read(&leftover).unwrap();
        assert_eq!(kept, b"left by a save", "{unreadable:?}");

        write_creds_0600(&folder.path, &good);
        store.write_record("xai", login).await.unwrap();
        assert_eq!(folder.names(), idle, "{unreadable:?}");
    }
}

#[tokio::test]
async fn a_save_removes_nothing_that_only_resembles_a_leftover() {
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
    folder.save().await;

    // Assert
    assert_eq!(folder.names(), before);
}

#[tokio::test]
async fn an_open_does_not_wait_for_a_held_lock() {
    // Arrange
    let folder = Folder::new().await;
    let lock = File::options()
        .write(true)
        .open(folder.dir.path().join("credentials.json.lock"))
        .unwrap();
    lock.lock().unwrap();

    // Act
    let opened = tokio::time::timeout(TOO_LATE, OAuthStore::open(&folder.path)).await;
    lock.unlock().unwrap();

    // Assert
    let store = opened
        .expect("the open does not wait for the lock")
        .unwrap();
    assert_eq!(store.list().await.len(), 1);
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
async fn a_save_leaves_the_temp_file_of_a_save_under_way_in_a_second_process() {
    // Arrange
    let folder = Folder::new().await;
    let idle = folder.names();
    let saving = start_a_save(&folder.path);
    let during = folder.names();
    assert_eq!(during.len(), idle.len() + 1, "{during:?}");
    let store = OAuthStore::open(&folder.path).await.unwrap();
    store.set_lock_wait_for_tests(TOO_LATE);

    // Act
    let second_save = store.write_record("xai", rec_at(unix_now() + 3600));
    let first_save = async {
        let second_waits = async {
            while file_io::held_lock::attempts(&folder.path) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let is_waiting = tokio::time::timeout(TOO_LATE, second_waits).await.is_ok();
        (is_waiting, folder.names(), saving.finish())
    };
    let (second, (is_waiting, beside_both, first)) = tokio::join!(second_save, first_save);

    // Assert
    assert!(is_waiting);
    assert_eq!(beside_both, during);
    assert!(first.success());
    second.unwrap();
    assert_eq!(folder.names(), idle);
    let store = OAuthStore::open(&folder.path).await.unwrap();
    assert_eq!(store.list().await.len(), 3, "both saves completed");
}

#[tokio::test]
async fn a_save_removes_what_a_second_process_killed_while_saving_left() {
    // Arrange
    let folder = Folder::new().await;
    let idle = folder.names();
    drop(start_a_save(&folder.path));
    assert_eq!(folder.names().len(), idle.len() + 1);

    // Act
    folder.save().await;

    // Assert
    assert_eq!(folder.names(), idle);
    let store = OAuthStore::open(&folder.path).await.unwrap();
    assert_eq!(store.list().await.len(), 2);
}

/// An update sets the mode of the folder itself, so no mode can refuse the
/// removal. A directory that takes the place of the file does, for every user.
#[test]
fn a_leftover_that_cannot_be_removed_changes_no_result_and_keeps_no_other() {
    for is_login in [false, true] {
        // Arrange and act
        let (stuck, events) = block_on_with_capture(async {
            let folder = Folder::new().await;
            let idle = folder.names();
            let file = std::fs::read(&folder.path).unwrap();
            let store = OAuthStore::open(&folder.path).await.unwrap();
            // As many of each, so that one that stays comes before one that goes.
            let stuck: Vec<String> = (0..8).map(|n| format!("{PREFIX}stuck{n}")).collect();
            for (n, name) in stuck.iter().enumerate() {
                stuck_leftovers::add(&folder.put(name));
                folder.put(&format!("{PREFIX}goes0{n}"));
            }

            if is_login {
                let login = rec_at(unix_now() + 3600);
                store.write_record("xai", login).await.unwrap();
            } else {
                assert!(!store.logout("codex").await.unwrap());
                assert_eq!(std::fs::read(&folder.path).unwrap(), file);
            }

            // Assert
            let logins = OAuthStore::open(&folder.path).await.unwrap().list().await;
            assert_eq!(logins.len(), 1 + usize::from(is_login));
            assert_eq!(folder.names(), [stuck.clone(), idle].concat(), "{is_login}");
            stuck
        });
        let removals = removals_in(&events);
        assert_eq!(removals, [("8", "8")], "{is_login}");
        assert!(!format!("{events:?}").contains(&stuck[0]), "{events:?}");
    }
}

#[test]
fn a_folder_that_cannot_be_listed_stops_nothing() {
    let dir = tempfile::tempdir().unwrap();

    file_io::remove_leftover_temp_files(&dir.path().join("absent").join("credentials.json"));

    assert!(names_in(dir.path()).is_empty());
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

        // Act
        let opened = OAuthStore::open(&folder.path).await;
        let after = std::fs::metadata(folder.dir.path()).unwrap().permissions();
        set_mode(folder.dir.path(), 0o700);

        // Assert
        assert_eq!(opened.unwrap().list().await.len(), 1, "{mode:o}");
        assert_eq!(after.mode() & 0o777, mode);
        assert!(leftover.exists(), "{mode:o}");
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
        folder.save().await;
        folder
    });

    assert_eq!(removals_in(&events), [("2", "0")]);
    let logged = format!("{events:?}");
    for private in [".routectl.tmp.", folder.dir.path().to_str().unwrap()] {
        assert!(!logged.contains(private), "{logged}");
    }
}
