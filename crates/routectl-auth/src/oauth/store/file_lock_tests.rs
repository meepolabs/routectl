//! What the store does while another process holds the lock of the
//! credentials file: a login, a logout and a project id give up after the
//! limit, and a renewed token waits until it is saved.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use routectl_core::AuthRecovery;
use routectl_testkit::with_capture;

use crate::oauth::store::LoadError;
use crate::oauth::store::scripted::ScriptedRefreshFlow;
use crate::oauth::store::test_support::*;
use crate::oauth::token_scope::per_request;

const SEAT: &str = "anthropic";
const OTHER: &str = "anthropic#other";
const STORED: &str = "tok-stored";
const MINTED: &str = "tok-minted";
/// Due, and too close to its expiry to be sent.
const UNSENDABLE: u64 = 8;
/// The limit of one attempt in these tests.
const LIMIT: Duration = Duration::from_millis(100);
/// Longer than two attempts.
const LONG: Duration = Duration::from_millis(350);
/// Far beyond one attempt.
const TOO_LATE: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct Rig {
    store: OAuthStore,
    path: PathBuf,
    flow: Arc<ScriptedRefreshFlow>,
    _dir: Arc<tempfile::TempDir>,
}

impl Rig {
    /// [`SEAT`] with `left` seconds to go, and [`OTHER`], which is not due.
    async fn new(left: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let seed = OAuthStore::open(&path).await.unwrap();
        for (seat, record) in [
            (SEAT, seat_rec(STORED, "rt-0", unix_now() + left)),
            (OTHER, seat_rec("tok-other", "rt-other", unix_now() + 3600)),
        ] {
            seed.write_record(seat, record).await.unwrap();
        }
        let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::MintPair {
            access: MINTED.into(),
            refresh: "rt-1".into(),
            expires_in: Some(3600),
        }));
        let store = open_with_flow(&path, flow.clone()).await;
        store.set_lock_wait_for_tests(LIMIT);
        Self {
            store,
            path,
            flow,
            _dir: Arc::new(dir),
        }
    }

    fn hold(&self) -> File {
        let lock = File::options()
            .write(true)
            .open(self.path.with_file_name("credentials.json.lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }

    async fn token(&self) -> routectl_core::Result<String> {
        per_request(self.store.get(&anthropic_ref())).await
    }

    /// The token is rejected once `goes_on` has let the request go on.
    async fn token_after_a_rejection(
        &self,
        goes_on: impl Future<Output = ()>,
    ) -> routectl_core::Result<String> {
        per_request(async {
            self.store.get(&anthropic_ref()).await?;
            goes_on.await;
            let recovery = self.store.on_auth_failure(&anthropic_ref()).await?;
            assert_eq!(recovery, AuthRecovery::Renewed);
            self.store.get(&anthropic_ref()).await
        })
        .await
    }

    fn on_disk(&self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap()
    }
}

/// Release `held` when the returned guard is dropped, or once nothing may
/// still wait for it, so that a missing limit fails a test instead of hanging
/// it.
fn release_too_late(held: File) -> std::sync::mpsc::Sender<()> {
    let (guard, dropped) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = dropped.recv_timeout(TOO_LATE);
        drop(held);
    });
    guard
}

#[derive(Clone, Copy, Debug)]
enum Write {
    Login,
    Logout,
    ProjectId,
    ClearedProjectId,
}

impl Write {
    const ALL: [Self; 4] = [
        Self::Login,
        Self::Logout,
        Self::ProjectId,
        Self::ClearedProjectId,
    ];

    async fn run(self, store: &OAuthStore) -> OAuthResult<()> {
        match self {
            Self::Login => {
                let record = seat_rec("tok-new", "rt-new", unix_now() + 3600);
                store.write_record(SEAT, record).await
            }
            Self::Logout => store.logout(SEAT).await.map(drop),
            Self::ProjectId => store.set_cloud_project_id(SEAT, "projects/p").await,
            Self::ClearedProjectId => store
                .clear_cloud_project_id_if_matches(SEAT, "projects/p")
                .await
                .map(drop),
        }
    }
}

#[tokio::test]
async fn a_write_gives_up_on_a_held_lock_and_changes_nothing() {
    // The shortest wait a test can set shows that no attempt ends before its
    // limit, so a renewal that tries again does not spin.
    let shortest = Duration::from_millis(1);
    let limits = [LIMIT, shortest];
    for (write, limit) in Write::ALL.into_iter().flat_map(|w| limits.map(|l| (w, l))) {
        // Arrange
        let rig = Rig::new(3600).await;
        rig.store.set_lock_wait_for_tests(limit);
        let before = (rig.on_disk(), rig.store.list().await);
        let started = Instant::now();
        let held = release_too_late(rig.hold());

        // Act
        let failed = write.run(&rig.store).await;

        // Assert
        let took = started.elapsed();
        assert!(matches!(failed, Err(OAuthError::Locked)), "{write:?}");
        assert!(took >= limit && took < TOO_LATE, "{write:?}: {took:?}");
        assert!(before == (rig.on_disk(), rig.store.list().await));
        drop(held);
        rig.store.set_lock_wait_for_tests(TOO_LATE * 2);
        write.run(&rig.store).await.unwrap();
    }
}

#[tokio::test]
async fn a_write_goes_through_when_the_lock_is_released_in_time() {
    for write in Write::ALL {
        // Arrange
        let rig = Rig::new(3600).await;
        rig.store.set_lock_wait_for_tests(LONG * 20);
        let held = rig.hold();
        let started = Instant::now();

        // Act
        let (written, ()) = tokio::join!(write.run(&rig.store), async {
            tokio::time::sleep(LIMIT).await;
            drop(held);
        });

        // Assert
        written.unwrap_or_else(|err| panic!("{write:?}: {err}"));
        let took = started.elapsed();
        assert!(took < TOO_LATE, "{write:?}: {took:?}");
    }
}

#[tokio::test]
async fn an_update_waits_five_seconds_for_the_lock_unless_a_test_says_otherwise() {
    let rig = Rig::new(3600).await;
    let path = &rig.path;

    let store = OAuthStore::open(path).await.unwrap();

    assert_eq!(store.lock_wait(), Duration::from_secs(5));
}

/// The save waits for the lock however long it is held. Everyone who waits
/// takes the new token, ahead of expiry and after a rejection.
#[tokio::test]
async fn a_renewed_token_waits_for_the_lock_and_serves_every_waiting_request() {
    for requests in [1, 8] {
        for is_due in [true, false] {
            // Arrange
            let rig = Rig::new(if is_due { UNSENDABLE } else { 3600 }).await;
            let held = rig.hold();
            let ask = |goes_on: Option<Arc<tokio::sync::Barrier>>| {
                let rig = rig.clone();
                let goes_on = async move {
                    if let Some(barrier) = goes_on {
                        barrier.wait().await;
                    }
                };
                async move {
                    if is_due {
                        goes_on.await;
                        rig.token().await
                    } else {
                        rig.token_after_a_rejection(goes_on).await
                    }
                }
            };
            let first_has_left = Arc::new(tokio::sync::Barrier::new(requests + 1));

            // Act
            let ((answers, left), events) = with_capture(async {
                let asking: tokio::task::JoinSet<_> = (0..requests)
                    .map(|_| ask(Some(first_has_left.clone())))
                    .collect();
                tokio::task::yield_now().await;
                let left = tokio::time::timeout(LIMIT / 2, ask(None)).await;
                first_has_left.wait().await;
                tokio::time::sleep(LONG).await;
                drop(held);
                (asking.join_all().await, left)
            })
            .await;

            // Assert
            let case = format!("{requests} requests, due: {is_due}");
            assert!(left.is_err(), "premise: the client that asked left");
            for answer in answers {
                assert_eq!(answer.as_deref().ok(), Some(MINTED), "{case}");
            }
            assert_eq!(rig.flow.post_count(), 1, "{case}");
            let warnings: Vec<_> = events
                .iter()
                .filter(|event| event.level <= tracing::Level::WARN)
                .map(|event| (event.message.as_str(), event.field("seat")))
                .collect();
            assert_eq!(
                warnings,
                [(
                    "renewed login is waiting to be saved; the credentials file is locked by \
                     another routectl process",
                    Some(SEAT)
                )],
                "{case}"
            );
        }
    }
}

fn other_ref() -> SecretRef {
    SecretRef::OAuth {
        provider: "anthropic".into(),
        label: Some("other".into()),
    }
}

/// The cache is free between two tries of the lock, so no other login waits
/// for the holder, whatever is waiting to be written.
#[tokio::test]
async fn another_login_is_served_at_once_while_a_write_waits_for_the_lock() {
    for write in std::iter::once(None).chain(Write::ALL.map(Some)) {
        // Arrange
        let rig = Rig::new(UNSENDABLE).await;
        rig.store.set_lock_wait_for_tests(TOO_LATE);
        let held = rig.hold();

        // Act
        let writes = async {
            match write {
                Some(write) => write.run(&rig.store).await.is_ok(),
                None => rig.token().await.is_ok(),
            }
        };
        let (was_written, waited) = tokio::join!(writes, async {
            tokio::time::sleep(LIMIT).await;
            let asked = Instant::now();
            per_request(rig.store.get(&other_ref())).await.unwrap();
            let waited = asked.elapsed();
            drop(held);
            waited
        });

        // Assert
        let case = write.map_or("a renewal".into(), |write| format!("{write:?}"));
        assert!(waited < LONG, "{case}: {waited:?}");
        assert!(was_written, "{case}: written once the lock is free");
    }
}

#[tokio::test]
async fn another_login_is_served_at_once_while_ten_project_ids_wait_for_the_lock() {
    // Arrange
    let rig = Rig::new(3600).await;
    rig.store.set_lock_wait_for_tests(TOO_LATE);
    let held = rig.hold();
    let writers: tokio::task::JoinSet<_> = (0..10)
        .map(|_| {
            let rig = rig.clone();
            async move { Write::ProjectId.run(&rig.store).await.is_ok() }
        })
        .collect();
    tokio::time::sleep(LIMIT).await;

    // Act
    let asked = Instant::now();
    let served = per_request(rig.store.get(&other_ref())).await;
    let waited = asked.elapsed();
    drop(held);

    // Assert
    assert!(served.is_ok());
    assert!(waited < LONG, "{waited:?}");
    assert_eq!(writers.join_all().await, [true; 10]);
}

/// The holder is another routectl process that logs the seat in or out: the
/// next attempt compares the grant again.
#[tokio::test]
async fn a_login_or_a_logout_by_the_holder_wins_over_the_waiting_token() {
    for relogin in [true, false] {
        // Arrange
        let rig = Rig::new(UNSENDABLE).await;
        let held = rig.hold();

        // Act
        let (answer, ()) = tokio::join!(rig.token(), async {
            tokio::time::sleep(LONG).await;
            let mut file: serde_json::Value = serde_json::from_slice(&rig.on_disk()).unwrap();
            if relogin {
                file["providers"][SEAT]["access_token"] = "tok-new".into();
                file["providers"][SEAT]["refresh_token"] = "rt-new".into();
                file["providers"][SEAT]["expires_at_unix"] = (unix_now() + 7200).into();
            } else {
                file["providers"].as_object_mut().unwrap().remove(SEAT);
            }
            std::fs::write(&rig.path, serde_json::to_vec(&file).unwrap()).unwrap();
            drop(held);
        });

        // Assert
        assert_eq!(answer.ok().as_deref(), relogin.then_some("tok-new"));
        assert_eq!(rig.flow.post_count(), 1);
        rig.store.reload_from_disk().await.unwrap();
        let stored = rig.store.read_record(SEAT).await.ok();
        let stored = stored.map(|record| record.access_token.expose().to_string());
        assert_eq!(stored.as_deref(), relogin.then_some("tok-new"));
    }
}

#[tokio::test]
async fn a_store_that_becomes_unreadable_ends_the_wait_of_a_renewed_token() {
    // Arrange
    let rig = Rig::new(UNSENDABLE).await;
    rig.store.set_lock_wait_for_tests(TOO_LATE);
    let _held = release_too_late(rig.hold());
    let started = Instant::now();

    // Act
    let (answer, ()) = tokio::join!(rig.token(), async {
        tokio::time::sleep(LONG).await;
        *rig.store.inner.load_error.write().unwrap() =
            Some(LoadError::of(&OAuthError::Internal("planted".into())));
    });

    // Assert
    assert!(answer.is_err());
    assert!(started.elapsed() < TOO_LATE);
    assert_eq!(rig.flow.post_count(), 1);
}

/// The runtime ends while a renewed token waits, in its first attempt and
/// after the first one gave up: it waits for the attempt and no further.
#[test]
fn the_end_of_the_runtime_waits_for_one_attempt_at_most() {
    for waited in [LIMIT / 2, LIMIT + LIMIT / 10, LONG] {
        // Arrange
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let rig = runtime.block_on(Rig::new(UNSENDABLE));
        let _held = release_too_late(rig.hold());
        runtime.block_on(async {
            let _ = tokio::time::timeout(waited, rig.token()).await;
        });
        let before = rig.on_disk();

        // Act
        let started = Instant::now();
        drop(runtime);

        // Assert
        let took = started.elapsed();
        assert!(took < LIMIT * 5, "after {waited:?}: {took:?}");
        assert_eq!(rig.flow.post_count(), 1, "premise: a token waited");
        assert!(before == rig.on_disk());
    }
}

#[test]
fn a_lock_released_while_the_runtime_ends_still_lets_the_renewed_token_be_saved() {
    // Arrange
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let rig = runtime.block_on(Rig::new(UNSENDABLE));
    rig.store.set_lock_wait_for_tests(TOO_LATE);
    let held = rig.hold();
    runtime.block_on(async {
        let _ = tokio::time::timeout(LIMIT, rig.token()).await;
    });
    let releasing = std::thread::spawn(move || {
        std::thread::sleep(LIMIT);
        drop(held);
    });

    // Act
    drop(runtime);

    // Assert
    releasing.join().unwrap();
    let file: serde_json::Value = serde_json::from_slice(&rig.on_disk()).unwrap();
    assert_eq!(file["providers"][SEAT]["access_token"], MINTED);
}

/// What needs a blocking thread and the cache while every blocking thread
/// belongs to a write that waits for the file.
#[derive(Clone, Copy, Debug)]
enum Beside {
    MoreWrites,
    Reload,
    Rejection,
}

#[test]
fn writes_that_fill_the_blocking_threads_end_once_the_lock_is_free() {
    const THREADS: usize = 4;
    for beside in [Beside::MoreWrites, Beside::Reload, Beside::Rejection] {
        // Arrange
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(THREADS)
            .enable_all()
            .build()
            .unwrap();
        let has_ended = runtime.block_on(async {
            let rig = Rig::new(3600).await;
            rig.store.set_lock_wait_for_tests(TOO_LATE);
            let held = rig.hold();
            let mut running = tokio::task::JoinSet::new();
            let write = |running: &mut tokio::task::JoinSet<()>| {
                let rig = rig.clone();
                running.spawn(async move { drop(Write::ProjectId.run(&rig.store).await) });
            };
            (0..THREADS).for_each(|_| write(&mut running));
            tokio::time::sleep(LIMIT).await;
            let store = rig.store.clone();
            match beside {
                Beside::MoreWrites => (0..THREADS).for_each(|_| write(&mut running)),
                Beside::Reload => {
                    running.spawn(async move { drop(store.reload_from_disk().await) });
                }
                Beside::Rejection => {
                    running.spawn(async move {
                        drop(store.on_auth_failure(&anthropic_ref()).await);
                    });
                }
            }
            tokio::time::sleep(LIMIT).await;

            // Act
            drop(held);
            let all = async { while running.join_next().await.is_some() {} };
            let has_ended = tokio::time::timeout(TOO_LATE * 2, all).await.is_ok();
            running.detach_all();
            has_ended
        });
        runtime.shutdown_background();

        // Assert
        assert!(has_ended, "{beside:?}");
    }
}

const HOLD_ENV: &str = "ROUTECTL_TEST_HOLD_LOCK";
/// How long the second process may take to say that it holds the lock.
const TO_START: Duration = Duration::from_secs(20);

/// A second process that holds the lock until its stdin closes, which it
/// does with this one, or until nothing may still wait for it.
struct Holder(Child);

impl Holder {
    fn start(lock: &Path) -> Self {
        let (_, module) = module_path!().split_once("::").unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                &format!("{module}::holds_the_lock_when_run_as_the_second_process"),
                "--exact",
                "--nocapture",
            ])
            .env(HOLD_ENV, lock)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Dropped, and with it the child ended, when it says nothing.
        let mut holder = Self(child);
        let mut stdout = holder.0.stdout.take().unwrap();
        let (says, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let mut byte = [0];
            while !said.ends_with(b"held\n") && matches!(stdout.read(&mut byte), Ok(1)) {
                said.push(byte[0]);
            }
            let _ = says.send((said.ends_with(b"held\n"), stdout));
        });
        let (is_held, stdout) = heard
            .recv_timeout(TO_START)
            .expect("the second process says in time that it holds the lock");
        assert!(is_held, "the second process ended without the lock");
        holder.0.stdout = Some(stdout);
        holder
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn holds_the_lock_when_run_as_the_second_process() {
    let Some(lock) = std::env::var_os(HOLD_ENV) else {
        return;
    };
    let mut lock = fd_lock::RwLock::new(File::options().write(true).open(lock).unwrap());
    let _held = lock.write().unwrap();
    println!("held");
    std::io::stdout().flush().unwrap();
    let (closed, stdin_closed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        let _ = closed.send(());
    });
    let _ = stdin_closed.recv_timeout(TOO_LATE);
}

#[tokio::test]
async fn a_logout_meets_a_lock_held_by_a_second_process() {
    for is_released_in_time in [false, true] {
        // Arrange
        let rig = Rig::new(3600).await;
        let holder = Holder::start(&rig.path.with_file_name("credentials.json.lock"));
        if is_released_in_time {
            rig.store.set_lock_wait_for_tests(LONG * 20);
        }

        // Act
        let release = async {
            if is_released_in_time {
                tokio::time::sleep(LIMIT).await;
                drop(holder);
                None
            } else {
                Some(holder)
            }
        };
        let (answer, _holder) = tokio::join!(rig.store.logout(SEAT), release);

        // Assert
        if is_released_in_time {
            assert!(answer.unwrap());
        } else {
            assert!(matches!(answer, Err(OAuthError::Locked)));
        }
    }
}
