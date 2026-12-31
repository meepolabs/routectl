//! Login b is renewed and cannot be saved. Once the cause is gone the
//! background check saves it, beside login a, which is due and fails: what the
//! file event of that save costs login a.

use super::*;

/// Why login b cannot be saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// The lock file cannot be opened. Every read works.
    NoLockFile,
    /// Other users can read the file when the daemon starts, so the read when
    /// its watch starts is refused.
    #[cfg(unix)]
    ReadableByOthersAtTheStart,
    /// The same once the daemon runs. Nothing but the save meets it.
    #[cfg(unix)]
    ReadableByOthersLater,
}

impl Fault {
    const fn is_set_later(self) -> bool {
        match self {
            Self::NoLockFile => false,
            #[cfg(unix)]
            Self::ReadableByOthersAtTheStart => false,
            #[cfg(unix)]
            Self::ReadableByOthersLater => true,
        }
    }

    fn set(self, creds: &Path) {
        let lock = creds.with_file_name("credentials.json.lock");
        match self {
            Self::NoLockFile => std::fs::create_dir(lock).expect("block the lock file"),
            #[cfg(unix)]
            Self::ReadableByOthersAtTheStart | Self::ReadableByOthersLater => {
                set_mode(creds, 0o644);
            }
        }
    }

    fn cure(self, creds: &Path) {
        let lock = creds.with_file_name("credentials.json.lock");
        match self {
            Self::NoLockFile => std::fs::remove_dir(lock).expect("free the lock file"),
            #[cfg(unix)]
            Self::ReadableByOthersAtTheStart | Self::ReadableByOthersLater => {
                set_mode(creds, 0o600);
            }
        }
    }
}

#[cfg(unix)]
fn set_mode(creds: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(creds, mode).expect("chmod");
}

/// The token calls for login a after the start, after requests, after a
/// background check and after further requests.
async fn calls_beside_a_late_save(fault: Fault) -> [usize; 4] {
    // Arrange
    let is_later = fault.is_set_later();
    let at_open = if is_later {
        File::Holds(&[A_DUE, ("codex#b", STORED, HOUR)])
    } else {
        File::Holds(&[A_DUE, B_DUE])
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials.json");
    at_open.put(&creds, unix_now());
    let endpoint = Arc::new(Endpoint {
        answer: FAILS,
        answer_for_b: Some(renews()),
        calls: Mutex::default(),
        gate: None,
    });
    let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
    let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
        .await
        .expect("open the store");
    if !is_later {
        fault.set(&creds);
    }

    // Act
    let daemon = Daemon::start_on(&config_text(false, true), dir, store, flow, |_| {}).await;
    if is_later {
        await_reload(&daemon.store).await;
        fault.set(&creds);
        let renewed = daemon.store.force_refresh("codex", Some("b")).await;
        renewed.expect("login b is renewed");
    }
    let requests = async || {
        for model in ["pooled", "direct", "b-direct"] {
            assert_eq!(daemon.send(model, false).await, Answer::Served, "{fault:?}");
        }
        endpoint.calls_for("codex#a")
    };
    let mut calls = [endpoint.calls_for("codex#a"), requests().await, 0, 0];
    let is_unsaved = || daemon.store.renewal_failures().contains_key("codex#b");
    assert!(is_unsaved(), "{fault:?}: premise");
    fault.cure(&creds);
    let reloads = daemon.store.reload_generation();
    daemon.sweep(1).await;
    assert!(!is_unsaved(), "{fault:?}: the check saves login b");
    let deadline = tokio::time::Instant::now() + WAIT;
    while daemon.store.reload_generation() == reloads {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{fault:?}: no event"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    calls[2] = endpoint.calls_for("codex#a");
    calls[3] = requests().await;
    daemon.stop().await;

    // Assert
    assert_eq!(endpoint.calls_for("codex#b"), 1, "{fault:?}");
    calls
}

#[tokio::test]
async fn a_late_save_costs_another_login_that_fails_no_token_call() {
    assert_eq!(
        calls_beside_a_late_save(Fault::NoLockFile).await,
        [1, 1, 2, 2]
    );
}

/// Corrected permissions raise no file event, so the save is the first one
/// after them. It tells that the file can be read again, and that ends every
/// pause: whoever corrected the file may have cured more than login b.
#[cfg(unix)]
#[tokio::test]
async fn a_late_save_after_a_refused_read_has_every_login_that_fails_tried_again() {
    let calls = calls_beside_a_late_save(Fault::ReadableByOthersAtTheStart).await;
    assert_eq!(calls, [1, 1, 2, 3]);
}

/// No read failed, so nothing was repaired.
#[cfg(unix)]
#[tokio::test]
async fn a_file_closed_while_the_daemon_runs_that_only_a_save_met_ends_no_pause() {
    let calls = calls_beside_a_late_save(Fault::ReadableByOthersLater).await;
    assert_eq!(calls, [1, 1, 2, 2]);
}
