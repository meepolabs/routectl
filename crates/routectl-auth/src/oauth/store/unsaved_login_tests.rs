//! A renewed login that could not be saved: it serves from memory, is saved
//! once the file can be written, and undoes nothing that was stored meanwhile.
//! Every refresh token works once.

use super::*;
use crate::RenewalFailureReason::{
    self, CredentialsDamaged, CredentialsLocked, CredentialsUnreadable, NotSaved, Refused,
};
use crate::oauth::file_io::held_lock;
use crate::oauth::file_io::write_fault::{self, WriteFault};

/// Renews a login for its unspent refresh token only, to `acc-1` and `rt-1`,
/// `acc-2` and `rt-2` and so on.
#[derive(Debug)]
struct WorksOnce {
    unspent: std::sync::Mutex<(String, u32)>,
    life: u64,
}

impl WorksOnce {
    fn flow(life: u64) -> ScriptedRefreshFlow {
        let unspent = std::sync::Mutex::new((format!("rt of {STORED}"), 0));
        ScriptedRefreshFlow::answered_by(Arc::new(Self { unspent, life }))
    }
}

#[async_trait::async_trait]
impl TokenEndpoint for WorksOnce {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        let mut unspent = self.unspent.lock().unwrap();
        if unspent.0 != refresh_token {
            return ScriptedRefresh::RefreshExpired;
        }
        let number = unspent.1 + 1;
        *unspent = (format!("rt-{number}"), number);
        ScriptedRefresh::MintPair {
            access: format!("acc-{number}"),
            refresh: format!("rt-{number}"),
            expires_in: Some(self.life),
        }
    }
}

/// Why the file cannot be written.
#[derive(Clone, Copy, Debug)]
enum Obstacle {
    DiskFull,
    /// The lock file cannot be opened, as in a folder of another owner or on a
    /// file system mounted read-only.
    Folder,
    /// The file is refused before it is parsed, as one of another owner is.
    Unreadable,
    /// The system refuses to open the file.
    Denied,
    Damaged,
}

const OBSTACLES: [(Obstacle, RenewalFailureReason); 5] = [
    (Obstacle::DiskFull, NotSaved),
    (Obstacle::Folder, NotSaved),
    (Obstacle::Unreadable, CredentialsUnreadable),
    (Obstacle::Denied, CredentialsUnreadable),
    (Obstacle::Damaged, CredentialsDamaged),
];

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

impl Rig {
    async fn renewing_once(left: u64, life: u64) -> Self {
        Self::over(login(STORED, left), WorksOnce::flow(life), None).await
    }

    /// Put `obstacle` in the way, and return the file as it was.
    fn obstruct(&self, obstacle: Obstacle) -> Vec<u8> {
        let before = std::fs::read(&self.path).unwrap();
        match obstacle {
            Obstacle::DiskFull => write_fault::set(&self.path, Some(WriteFault::DiskFull)),
            Obstacle::Folder => self.break_saves(),
            Obstacle::Unreadable => set_mode(&self.path, 0o644),
            Obstacle::Denied => {
                set_mode(&self.path, 0o000);
                let refused = std::fs::File::open(&self.path).map_err(|err| err.kind());
                let denied = std::io::ErrorKind::PermissionDenied;
                assert_eq!(refused.err(), Some(denied), "premise: not run as root");
            }
            Obstacle::Damaged => std::fs::write(&self.path, "not json").unwrap(),
        }
        before
    }

    fn clear(&self, obstacle: Obstacle, before: &[u8]) {
        match obstacle {
            Obstacle::DiskFull => write_fault::set(&self.path, None),
            Obstacle::Folder => self.repair_saves(),
            Obstacle::Unreadable | Obstacle::Denied => set_mode(&self.path, 0o600),
            Obstacle::Damaged => std::fs::write(&self.path, before).unwrap(),
        }
    }

    async fn sent(&self) -> Option<String> {
        self.token().await.ok()
    }

    /// The access token the file holds for the login.
    async fn in_file(&self) -> Option<String> {
        let file = file_io::load(&self.path).await.unwrap();
        Some(file.get(SEAT)?.access_token.expose().to_string())
    }
}

impl Rig {
    /// A login renewed once to `acc-1`, which the full disk kept from being
    /// saved.
    async fn unsaved(life: u64) -> Self {
        let rig = Self::renewing_once(MINUTES_LEFT, life).await;
        rig.fail_writes(Some(WriteFault::DiskFull));
        assert_eq!(rig.sent().await.as_deref(), Some("acc-1"), "premise");
        assert_eq!(rig.in_file().await.as_deref(), Some(STORED), "premise");
        rig
    }

    fn fail_writes(&self, fault: Option<WriteFault>) {
        write_fault::set(&self.path, fault);
    }

    fn reason(&self) -> Option<RenewalFailureReason> {
        self.store.renewal_failures().get(SEAT).map(|f| f.reason)
    }

    async fn check(&self) -> RefreshOutcome {
        self.store.refresh_if_due(SEAT, None).await
    }

    /// What the cache holds for the login.
    async fn in_memory(&self) -> Option<String> {
        let held = self.store.read_record(SEAT).await.ok()?;
        Some(held.access_token.expose().to_string())
    }

    /// Wait until no save that a request started runs any more.
    async fn after_the_save(&self) {
        let _turn = self.store.inner.unsaved.turn_for_tests().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_renewed_login_that_cannot_be_saved_serves_and_is_saved_later() {
    for (obstacle, reason) in OBSTACLES {
        for left in [MINUTES_LEFT, TOO_LITTLE, 0] {
            // Arrange
            let case = format!("{obstacle:?}, {left} s left");
            let rig = Rig::renewing_once(left, 3600).await;
            let before = rig.obstruct(obstacle);

            // Act
            let sent = [rig.sent().await, rig.sent().await];
            let while_unsaved = rig.reason();
            rig.clear(obstacle, &before);
            let checked = rig.check().await;

            // Assert
            assert_eq!(sent, [Some("acc-1".into()), Some("acc-1".into())], "{case}");
            assert_eq!(while_unsaved, Some(reason), "{case}");
            assert_eq!(checked, RefreshOutcome::NotDue, "{case}");
            assert_eq!(rig.reason(), None, "{case}");
            let restarted = open_with_flow(&rig.path, rig.flow.clone()).await;
            let after_a_restart = per_request(restarted.get(&anthropic_ref())).await;
            assert_eq!(after_a_restart.ok().as_deref(), Some("acc-1"), "{case}");
            assert_eq!(rig.flow.post_count(), 1, "{case}");
        }
    }
}

/// A write replaces the file and heals its folder's mode, so neither being
/// read-only stops one.
#[cfg(unix)]
#[tokio::test]
async fn a_read_only_file_or_folder_of_the_same_owner_stops_no_save() {
    for is_folder in [false, true] {
        // Arrange
        let rig = Rig::renewing_once(MINUTES_LEFT, 3600).await;
        if is_folder {
            set_mode(rig.path.parent().unwrap(), 0o500);
        } else {
            set_mode(&rig.path, 0o400);
        }

        // Act
        let sent = rig.sent().await;

        // Assert
        assert_eq!(sent.as_deref(), Some("acc-1"), "folder: {is_folder}");
        assert_eq!(rig.in_file().await.as_deref(), Some("acc-1"));
    }
}

/// What happens to the login in the file or in the store while the renewed one
/// waits to be saved.
#[derive(Clone, Copy, Debug)]
enum Meanwhile {
    Reload,
    SignInHere,
    /// Also what a renewal by another process looks like.
    SignInElsewhere {
        is_reloaded: bool,
    },
    LogoutHere,
    LogoutElsewhere {
        is_reloaded: bool,
    },
    FileDeleted {
        is_reloaded: bool,
    },
    /// Beside the access token the file held.
    AnotherRefreshTokenElsewhere,
    ProjectIdHere,
    ProjectIdElsewhere,
    OtherLoginHere,
    OtherLoginElsewhere,
    /// The renewed login is rejected, and renewed with its own refresh token.
    RenewedAgain,
}

impl Rig {
    async fn meanwhile(&self, event: Meanwhile) {
        let new_login = || login(NEW_LOGIN, 3600);
        match event {
            Meanwhile::Reload => {}
            Meanwhile::SignInHere => {
                self.store.write_record(SEAT, new_login()).await.unwrap();
            }
            Meanwhile::SignInElsewhere { .. } => {
                let written = self.elsewhere.write_record(SEAT, new_login()).await;
                written.unwrap();
            }
            Meanwhile::AnotherRefreshTokenElsewhere => {
                let refresh_token = new_login().refresh_token;
                let record = TokenRecord {
                    refresh_token,
                    ..login(STORED, 3600)
                };
                self.elsewhere.write_record(SEAT, record).await.unwrap();
            }
            Meanwhile::LogoutHere => assert!(self.store.logout(SEAT).await.unwrap()),
            Meanwhile::LogoutElsewhere { .. } => {
                assert!(self.elsewhere.logout(SEAT).await.unwrap());
            }
            Meanwhile::FileDeleted { .. } => std::fs::remove_file(&self.path).unwrap(),
            Meanwhile::ProjectIdHere => {
                let stored = self.store.set_cloud_project_id(SEAT, "project").await;
                stored.unwrap();
            }
            Meanwhile::ProjectIdElsewhere => {
                let stored = self.elsewhere.set_cloud_project_id(SEAT, "project").await;
                stored.unwrap();
            }
            Meanwhile::OtherLoginHere => {
                self.store.write_record("codex", new_login()).await.unwrap();
            }
            Meanwhile::OtherLoginElsewhere => {
                let written = self.elsewhere.write_record("codex", new_login()).await;
                written.unwrap();
            }
            Meanwhile::RenewedAgain => self.rejected().await,
        }
        let is_reloaded = match event {
            Meanwhile::SignInElsewhere { is_reloaded }
            | Meanwhile::LogoutElsewhere { is_reloaded }
            | Meanwhile::FileDeleted { is_reloaded } => is_reloaded,
            Meanwhile::Reload | Meanwhile::ProjectIdElsewhere | Meanwhile::OtherLoginElsewhere => {
                true
            }
            _ => false,
        };
        if is_reloaded {
            self.store.reload_from_disk().await.unwrap();
        }
    }
}

/// The login each change leaves in the file, in the cache and under "Needs
/// attention", before a later save ran and after it.
#[tokio::test]
async fn a_later_save_undoes_nothing_that_was_stored_meanwhile() {
    use Meanwhile::*;
    let renewed = Some("acc-1");
    let signed_in = Some(NEW_LOGIN);
    let rows = [
        (Reload, renewed),
        (SignInHere, signed_in),
        (SignInElsewhere { is_reloaded: true }, signed_in),
        (SignInElsewhere { is_reloaded: false }, signed_in),
        (AnotherRefreshTokenElsewhere, Some(STORED)),
        (LogoutHere, None),
        (LogoutElsewhere { is_reloaded: true }, None),
        (LogoutElsewhere { is_reloaded: false }, None),
        (FileDeleted { is_reloaded: true }, None),
        (FileDeleted { is_reloaded: false }, None),
        (ProjectIdHere, renewed),
        (ProjectIdElsewhere, renewed),
        (OtherLoginHere, renewed),
        (OtherLoginElsewhere, renewed),
        (RenewedAgain, Some("acc-2")),
    ];
    for (event, expected) in rows {
        for is_saved_before in [false, true] {
            for was_renewed_twice in [false, true] {
                // Arrange
                let case = format!(
                    "{event:?}, saved before: {is_saved_before}, twice: {was_renewed_twice}"
                );
                let rig = Rig::unsaved(3600).await;
                if was_renewed_twice {
                    rig.rejected().await;
                    assert_eq!(rig.in_memory().await.as_deref(), Some("acc-2"), "{case}");
                    rig.served().await;
                }
                rig.fail_writes(None);
                if is_saved_before {
                    rig.check().await;
                    assert_eq!(rig.reason(), None, "{case}: premise, saved");
                }
                let expected = expected.map(|token| match (token, was_renewed_twice) {
                    ("acc-1", true) => "acc-2",
                    ("acc-2", true) => "acc-3",
                    (token, _) => token,
                });

                // Act
                rig.meanwhile(event).await;
                rig.check().await;
                let in_file = rig.in_file().await;
                rig.store.reload_from_disk().await.unwrap();

                // Assert
                assert_eq!(in_file.as_deref(), expected, "{case}: file");
                assert_eq!(rig.in_memory().await.as_deref(), expected, "{case}: cache");
                assert_eq!(rig.reason(), None, "{case}");
                let file = file_io::load(&rig.path).await.unwrap();
                if matches!(event, ProjectIdHere | ProjectIdElsewhere) {
                    let project = file.get(SEAT).unwrap().cloud_project_id.as_deref();
                    assert_eq!(project, Some("project"), "{case}");
                }
                let has_other = matches!(event, OtherLoginHere | OtherLoginElsewhere);
                assert_eq!(file.get("codex").is_some(), has_other, "{case}");
            }
        }
    }
}

/// The same changes while the file still cannot be written by this process:
/// the renewed login stays in use, or ends at once.
#[tokio::test]
async fn a_change_seen_while_the_file_cannot_be_written_wins_or_leaves_the_login_unsaved() {
    use Meanwhile::*;
    let rows = [
        (Reload, Some("acc-1"), Some(NotSaved)),
        (SignInElsewhere { is_reloaded: true }, Some(NEW_LOGIN), None),
        (LogoutElsewhere { is_reloaded: true }, None, None),
        (FileDeleted { is_reloaded: true }, None, None),
        (OtherLoginElsewhere, Some("acc-1"), Some(NotSaved)),
        (RenewedAgain, Some("acc-2"), Some(NotSaved)),
    ];
    for (event, held, reason) in rows {
        // Arrange
        let rig = Rig::unsaved(3600).await;

        // Act: another process can write, this one cannot.
        rig.fail_writes(None);
        if matches!(event, RenewedAgain) {
            rig.fail_writes(Some(WriteFault::DiskFull));
            rig.meanwhile(event).await;
        } else {
            rig.meanwhile(event).await;
            rig.fail_writes(Some(WriteFault::DiskFull));
        }
        rig.check().await;

        // Assert
        assert_eq!(rig.in_memory().await.as_deref(), held, "{event:?}");
        assert_eq!(rig.reason(), reason, "{event:?}");
    }
}

/// Another process signs in or logs out while the save waits for the lock: the
/// comparison is made under the lock.
#[tokio::test]
async fn a_change_that_lands_while_a_save_runs_wins() {
    for expected in [Some(NEW_LOGIN), None] {
        // Arrange
        let rig = Rig::unsaved(3600).await;
        rig.fail_writes(None);
        let lock = rig.hold_the_file();

        // Act
        let (_, ()) = tokio::join!(rig.check(), async {
            until("the save finds the lock held", || {
                held_lock::attempts(&rig.path) > 0
            })
            .await;
            let mut file = file_io::load(&rig.path).await.unwrap();
            match expected {
                Some(access) => file.upsert(SEAT, login(access, 3600)),
                None => {
                    file.remove(SEAT);
                }
            }
            std::fs::write(&rig.path, serde_json::to_vec(&file).unwrap()).unwrap();
            drop(lock);
        });

        // Assert
        assert_eq!(rig.in_file().await.as_deref(), expected);
        assert_eq!(rig.reason(), None, "{expected:?}");
        rig.store.reload_from_disk().await.unwrap();
        assert_eq!(rig.in_memory().await.as_deref(), expected);
    }
}

/// The write put the new login in place and then reported an error. That login
/// is this store's own, also once another one has taken its place.
#[tokio::test]
async fn a_login_whose_write_landed_with_an_error_is_known_as_our_own() {
    for renewed_again in [
        None,
        Some(WriteFault::DiskFull),
        Some(WriteFault::LandsUnsynced),
    ] {
        // Arrange
        let rig = Rig::renewing_once(MINUTES_LEFT, 3600).await;
        rig.fail_writes(Some(WriteFault::LandsUnsynced));
        let first = rig.sent().await;
        assert_eq!(rig.in_file().await.as_deref(), Some("acc-1"), "premise");
        assert_eq!(rig.reason(), Some(NotSaved), "premise");
        let expected = if let Some(fault) = renewed_again {
            rig.fail_writes(Some(fault));
            rig.rejected().await;
            "acc-2"
        } else {
            "acc-1"
        };

        // Act
        rig.store.reload_from_disk().await.unwrap();
        let after_the_reload = rig.in_memory().await;
        rig.fail_writes(None);
        rig.check().await;

        // Assert
        let case = format!("{renewed_again:?}");
        assert_eq!(first.as_deref(), Some("acc-1"), "{case}");
        assert_eq!(after_the_reload.as_deref(), Some(expected), "{case}");
        assert_eq!(rig.in_file().await.as_deref(), Some(expected), "{case}");
        assert_eq!(rig.in_memory().await.as_deref(), Some(expected), "{case}");
        assert_eq!(rig.reason(), None, "{case}");
        let calls = 1 + u32::from(renewed_again.is_some());
        assert_eq!(rig.flow.post_count(), calls, "{case}");
    }
}

/// Which write put a renewed login in place and then reported an error.
#[derive(Clone, Copy, Debug)]
enum Landed {
    FirstWrite,
    LaterSave,
    SecondRenewal,
}

/// The next renewal cannot even read the file, so only the memory of what this
/// store tried to write tells its own login there from a newer one.
#[tokio::test]
async fn a_login_whose_write_landed_is_known_after_a_renewal_that_could_not_read_the_file() {
    for (landed, in_place, renewed) in [
        (Landed::FirstWrite, "acc-1", "acc-2"),
        (Landed::LaterSave, "acc-1", "acc-2"),
        (Landed::SecondRenewal, "acc-2", "acc-3"),
    ] {
        // Arrange
        let rig = Rig::renewing_once(MINUTES_LEFT, 3600).await;
        let lands = Some(WriteFault::LandsUnsynced);
        if matches!(landed, Landed::FirstWrite) {
            rig.fail_writes(lands);
            rig.sent().await;
        } else {
            rig.fail_writes(Some(WriteFault::DiskFull));
            rig.sent().await;
            rig.fail_writes(lands);
            if matches!(landed, Landed::LaterSave) {
                rig.check().await;
            } else {
                rig.rejected().await;
            }
        }
        assert_eq!(rig.in_file().await.as_deref(), Some(in_place), "{landed:?}");
        rig.fail_writes(None);
        rig.break_saves();

        // Act: unlike one after a rejection, this renewal reads no file before
        // its call, as one ahead of expiry.
        rig.store.force_refresh(SEAT, None).await.unwrap();
        rig.store.reload_from_disk().await.unwrap();
        let after_the_reload = rig.in_memory().await;
        rig.repair_saves();
        rig.check().await;

        // Assert
        assert_eq!(after_the_reload.as_deref(), Some(renewed), "{landed:?}");
        assert_eq!(rig.in_file().await.as_deref(), Some(renewed), "{landed:?}");
        assert_eq!(rig.reason(), None, "{landed:?}");
    }
}

/// However often it is renewed, the store remembers three grants of an unsaved
/// login at most.
#[tokio::test]
async fn an_unsaved_login_renewed_often_remembers_no_more_than_three_grants() {
    for is_locked_out in [false, true] {
        // Arrange
        let rig = Rig::unsaved(3600).await;
        if is_locked_out {
            rig.fail_writes(None);
            rig.break_saves();
        }
        let mut most = 0;

        // Act
        for _ in 0..5 {
            rig.store.force_refresh(SEAT, None).await.unwrap();
            most = most.max(rig.store.inner.unsaved.expected_for_tests(SEAT));
            rig.check().await;
            rig.rejected().await;
            most = most.max(rig.store.inner.unsaved.expected_for_tests(SEAT));
            rig.served().await;
        }

        // Assert
        assert!(
            (2..=3).contains(&most),
            "locked out: {is_locked_out}, {most}"
        );
        assert_eq!(rig.flow.post_count(), 11, "premise: renewed each time");
        assert_eq!(rig.in_file().await.as_deref(), Some(STORED));
    }
}

/// The read when the watch starts meets a login that waits to be saved.
#[tokio::test]
async fn the_read_at_the_start_keeps_an_unsaved_login_unless_the_file_holds_another() {
    type Changed = std::collections::BTreeSet<String>;
    let seat = || Changed::from([SEAT.to_string()]);
    let rows = [
        (None, Some("acc-1"), Changed::new(), Some(NotSaved)),
        (
            Some(Meanwhile::FileDeleted { is_reloaded: false }),
            Some("acc-1"),
            Changed::new(),
            Some(NotSaved),
        ),
        (
            Some(Meanwhile::SignInElsewhere { is_reloaded: false }),
            Some(NEW_LOGIN),
            seat(),
            None,
        ),
        (
            Some(Meanwhile::LogoutElsewhere { is_reloaded: false }),
            None,
            seat(),
            None,
        ),
    ];
    for (event, held, changed, reason) in rows {
        // Arrange
        let rig = Rig::unsaved(3600).await;
        rig.fail_writes(None);
        if let Some(event) = event {
            rig.meanwhile(event).await;
        }
        let writes = write_fault::attempts(&rig.path);
        rig.fail_writes(Some(WriteFault::DiskFull));

        // Act
        let read = rig.store.reload_from_disk_keeping_pauses().await.unwrap();
        rig.sent().await;
        rig.after_the_save().await;

        // Assert
        assert_eq!(read.records, changed, "{event:?}");
        assert_eq!(rig.in_memory().await.as_deref(), held, "{event:?}");
        assert_eq!(rig.reason(), reason, "{event:?}");
        let after = write_fault::attempts(&rig.path);
        assert_eq!(after, writes, "{event:?}: the pause of the save goes on");
    }
}

/// A sign-in still wins over a login whose write landed.
#[tokio::test]
async fn a_sign_in_over_a_login_whose_write_landed_wins() {
    // Arrange
    let rig = Rig::renewing_once(MINUTES_LEFT, 3600).await;
    rig.fail_writes(Some(WriteFault::LandsUnsynced));
    rig.sent().await;
    rig.fail_writes(Some(WriteFault::DiskFull));
    rig.rejected().await;
    rig.fail_writes(None);

    // Act
    rig.meanwhile(Meanwhile::SignInElsewhere { is_reloaded: false })
        .await;
    rig.check().await;

    // Assert
    assert_eq!(rig.in_file().await.as_deref(), Some(NEW_LOGIN));
    assert_eq!(rig.in_memory().await.as_deref(), Some(NEW_LOGIN));
}

/// The rejected token is the unsaved one. The file offers only the spent login
/// it replaced, which is no newer one.
#[tokio::test]
async fn a_rejection_of_the_unsaved_login_renews_it_with_its_own_refresh_token() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.served().await;

    // Act
    let recovered = per_request(async {
        rig.store.get(&anthropic_ref()).await?;
        rig.store.on_auth_failure(&anthropic_ref()).await?;
        rig.store.get(&anthropic_ref()).await
    })
    .await;

    // Assert
    assert_eq!(recovered.ok().as_deref(), Some("acc-2"));
    assert_eq!(rig.flow.post_count(), 2);
    assert_eq!(rig.in_file().await.as_deref(), Some(STORED));
}

/// Another client spent the refresh token of the unsaved login. It needs a
/// sign-in, which a save would not cure, and which cures it.
#[tokio::test]
async fn an_unsaved_login_that_is_finally_refused_needs_a_sign_in() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.flow.answer_next_with(ScriptedRefresh::RefreshExpired);

    // Act
    rig.rejected().await;
    let refused = rig.reason();
    let in_file = rig.in_file().await;
    let held = rig.in_memory().await;
    rig.fail_writes(None);
    rig.check().await;
    let after_the_save = (rig.in_file().await, rig.reason());
    rig.store
        .write_record(SEAT, login(NEW_LOGIN, 3600))
        .await
        .unwrap();

    // Assert
    assert_eq!(refused, Some(Refused));
    assert_eq!(in_file.as_deref(), Some(STORED));
    assert_eq!(held.as_deref(), Some("acc-1"));
    assert_eq!(after_the_save, (Some("acc-1".into()), Some(Refused)));
    assert_eq!(rig.sent().await.as_deref(), Some(NEW_LOGIN));
    assert_eq!(rig.reason(), None);
}

/// Requests start a save after 5, 10 and 20 s, however many there are, and a
/// reload ends the pause.
#[tokio::test]
async fn requests_start_one_save_after_each_pause_and_wait_for_none() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    let writes = || write_fault::attempts(&rig.path);
    let mut seen = vec![writes()];

    // Act
    for at in [4, 5, 14, 15, 34, 35] {
        rig.store.set_cooldown_clock_for_tests(START + at);
        let sent = futures_join((0..8).map(|_| rig.sent())).await;
        assert_eq!(sent, vec![Some("acc-1".to_string()); 8], "after {at} s");
        rig.after_the_save().await;
        seen.push(writes());
    }
    rig.store.reload_from_disk().await.unwrap();
    rig.sent().await;
    rig.after_the_save().await;
    seen.push(writes());

    // Assert
    assert_eq!(seen, [1, 1, 2, 2, 3, 3, 4, 5]);
    assert_eq!(rig.flow.post_count(), 1);
}

/// The save waits for the locked file until every request is answered.
#[tokio::test]
async fn no_request_waits_for_the_later_save() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.fail_writes(None);
    rig.store.set_lock_wait_for_tests(Duration::from_mins(1));
    rig.store.set_cooldown_clock_for_tests(START + 60);
    let lock = rig.hold_the_file();

    // Act
    let sent = futures_join((0..8).map(|_| rig.sent())).await;
    let is_save_running = rig.store.inner.unsaved.is_saving_for_tests();
    drop(lock);
    rig.after_the_save().await;

    // Assert
    assert_eq!(sent, vec![Some("acc-1".to_string()); 8]);
    assert!(
        is_save_running,
        "the requests were answered during the save"
    );
    assert_eq!(rig.in_file().await.as_deref(), Some("acc-1"));
    assert_eq!(rig.reason(), None);
}

/// A later save that gives up on a locked file names that as the reason.
#[tokio::test]
async fn a_later_save_that_finds_the_file_locked_says_so_until_it_is_free() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.fail_writes(None);
    rig.store.set_lock_wait_for_tests(Duration::from_millis(50));
    let lock = rig.hold_the_file();

    // Act
    rig.check().await;
    let while_locked = rig.reason();
    drop(lock);
    rig.check().await;

    // Assert
    assert_eq!(while_locked, Some(CredentialsLocked));
    assert_eq!(rig.reason(), None);
    assert_eq!(rig.in_file().await.as_deref(), Some("acc-1"));
}

/// A check saves whatever the pause is, and makes no token call for it.
#[tokio::test]
async fn a_check_does_not_look_at_the_pause_of_the_save() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    for _ in 0..6 {
        rig.check().await;
    }
    rig.fail_writes(None);

    // Act
    rig.check().await;

    // Assert
    assert_eq!(rig.in_file().await.as_deref(), Some("acc-1"));
    assert_eq!(rig.flow.post_count(), 1);
}

const NOT_SAVED_KEPT: &str = "renewed login could not be saved; it is used from memory and saved \
     once credentials.json can be written";

/// One line when it begins, one when the reason changes, one when it is over.
/// The item stays all along and dates from the beginning.
#[tokio::test]
async fn an_unsaved_login_is_logged_once_for_each_reason_and_when_it_is_saved() {
    // Arrange
    let rig = Rig::renewing_once(MINUTES_LEFT, 3600).await;
    rig.fail_writes(Some(WriteFault::DiskFull));

    // Act
    let (since, events) = with_capture(async {
        rig.sent().await;
        let since = rig.since_ms();
        rig.check().await;
        rig.rejected().await;
        rig.check().await;
        let file = std::fs::read(&rig.path).unwrap();
        std::fs::write(&rig.path, "not json").unwrap();
        rig.check().await;
        rig.check().await;
        let since = [since, rig.since_ms()];
        std::fs::write(&rig.path, file).unwrap();
        rig.fail_writes(None);
        rig.check().await;
        rig.check().await;
        since
    })
    .await;

    // Assert
    let lines: Vec<_> = events
        .iter()
        .filter(|event| event.message.starts_with("renewed login"))
        .map(|event| (event.message.as_str(), event.field("failure_class")))
        .collect();
    assert_eq!(
        lines,
        [
            (NOT_SAVED_KEPT, Some("credentials_file")),
            (NOT_SAVED_KEPT, Some("credentials_damaged")),
            ("renewed login saved", None),
        ]
    );
    assert!(since[0].is_some());
    assert_eq!(since[0], since[1]);
    let logged = format!("{events:?}");
    let home = rig.path.parent().unwrap().to_str().unwrap();
    for secret in ["acc-", "rt-", STORED, home] {
        assert!(!logged.contains(secret), "a value in the log");
    }
}

/// A file that cannot be written is closed to routectl as well, and opened
/// again before it can be written. The reason is the one that holds now.
#[cfg(unix)]
#[tokio::test]
async fn the_reason_of_an_unsaved_login_follows_what_is_wrong_with_the_file() {
    for mode in [0o644, 0o000] {
        // Arrange
        let rig = Rig::unsaved(3600).await;
        set_mode(&rig.path, mode);
        if mode == 0 && std::fs::read(&rig.path).is_ok() {
            continue;
        }
        let since = rig.since_ms();

        // Act
        let mut reasons = Vec::new();
        for obstacle in [None, Some(Obstacle::Unreadable), Some(Obstacle::DiskFull)] {
            if let Some(cleared) = obstacle {
                rig.clear(cleared, &[]);
            }
            rig.check().await;
            reasons.push((rig.reason(), rig.since_ms()));
        }

        // Assert
        let expected = [
            (Some(CredentialsUnreadable), since),
            (Some(NotSaved), since),
            (None, None),
        ];
        assert_eq!(reasons, expected, "{mode:o}");
        assert_eq!(rig.in_file().await.as_deref(), Some("acc-1"), "{mode:o}");
        assert_eq!(rig.flow.post_count(), 1, "{mode:o}");
    }
}

/// The process that ends goes on with its stop although the write has not come
/// back.
#[tokio::test]
async fn the_last_save_is_not_waited_for_when_the_disk_does_not_answer() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.fail_writes(Some(WriteFault::Stalls));

    // Act
    let last_save = rig.store.save_before_exit();
    let stop = tokio::time::timeout(Duration::from_secs(20), last_save).await;
    let while_stalled = rig.in_file().await;
    rig.fail_writes(None);

    // Assert
    assert!(stop.is_ok(), "the stop goes on");
    assert_eq!(while_stalled.as_deref(), Some(STORED), "premise");
}

/// The token call is still open at the last save. Its login is saved if the
/// process lives to hear the answer and lost otherwise; the file is whole.
#[test]
fn a_renewal_that_ends_after_the_last_save_leaves_a_whole_file() {
    for (is_answered, expected) in [(true, MINTED), (false, STORED)] {
        // Arrange
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mints = ScriptedRefresh::Mint(MINTED.into());
        let rig = runtime.block_on(Rig::held(login(STORED, MINUTES_LEFT), mints));
        let store = rig.store.clone();
        runtime.spawn(async move { per_request(store.get(&anthropic_ref())).await });
        runtime.block_on(rig.until_token_call(1));

        // Act
        runtime.block_on(async {
            rig.store.save_before_exit().await;
            if is_answered {
                rig.held.as_ref().unwrap().is_open.send_replace(true);
                let _done = rig.store.lock_refresh(SEAT).await;
            }
        });
        drop(runtime);

        // Assert
        let file = std::fs::read(&rig.path).unwrap();
        let file: CredentialsFile = serde_json::from_slice(&file).unwrap();
        let stored = file.get(SEAT).unwrap().access_token.expose();
        assert_eq!(stored, expected, "answered: {is_answered}");
    }
}

/// Two logins that could not be saved are saved together.
#[tokio::test]
async fn every_unsaved_login_is_saved_by_the_save_of_one() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.fail_writes(None);
    let other = login("tok-other", MINUTES_LEFT);
    rig.elsewhere.write_record("codex", other).await.unwrap();
    rig.store.reload_from_disk().await.unwrap();
    rig.fail_writes(Some(WriteFault::DiskFull));
    rig.flow
        .answer_next_with(ScriptedRefresh::Mint("acc-other".into()));
    per_request(rig.store.get(&oauth_ref("codex")))
        .await
        .unwrap();
    assert_eq!(rig.store.renewal_failures().len(), 2, "premise");
    rig.fail_writes(None);

    // Act
    rig.check().await;

    // Assert
    let file = file_io::load(&rig.path).await.unwrap();
    let held = |seat| file.get(seat).unwrap().access_token.expose().to_string();
    assert_eq!([held(SEAT), held("codex")], ["acc-1", "acc-other"]);
    assert!(rig.store.renewal_failures().is_empty());
}

/// Why a command renews the login.
#[derive(Clone, Copy, Debug)]
enum Renewal {
    AheadOfExpiry { left: u64 },
    AfterARejection,
    ByTheOperator,
}

/// A command ends before a later save. The refresh token in the file is spent,
/// so a success would hide a lost login. Another login of the same command
/// works.
#[tokio::test]
async fn a_command_that_cannot_save_a_renewed_login_fails_at_every_use_of_it() {
    let rows = [
        Renewal::AheadOfExpiry { left: MINUTES_LEFT },
        Renewal::AheadOfExpiry { left: TOO_LITTLE },
        Renewal::AheadOfExpiry { left: 0 },
        Renewal::AfterARejection,
        Renewal::ByTheOperator,
    ];
    for renewal in rows {
        // Arrange
        let case = format!("{renewal:?}");
        let left = match renewal {
            Renewal::AheadOfExpiry { left } => left,
            Renewal::AfterARejection | Renewal::ByTheOperator => 3600,
        };
        let rig = Rig::renewing_once(left, 3600).await;
        let other = login("tok-other", 3600);
        rig.elsewhere.write_record("codex", other).await.unwrap();
        let flow = rig.flow.clone();
        let command = OAuthStore::open_with_scripted_refresh_for_tests(&rig.path, flow)
            .await
            .unwrap();
        rig.fail_writes(Some(WriteFault::DiskFull));

        // Act
        let (first, events) = with_capture(per_request(async {
            match renewal {
                Renewal::AheadOfExpiry { .. } => command.get(&anthropic_ref()).await,
                Renewal::AfterARejection => {
                    command.get(&anthropic_ref()).await?;
                    command.on_auth_failure(&anthropic_ref()).await?;
                    command.get(&anthropic_ref()).await
                }
                Renewal::ByTheOperator => {
                    let forced = command.force_refresh(SEAT, None).await;
                    Err(forced.expect_err("nothing was saved").error)
                }
            }
        }))
        .await;
        let next = per_request(command.get(&anthropic_ref())).await;
        let forced = command.force_refresh(SEAT, None).await;
        let probed = command.probe_credential(&anthropic_ref()).await;
        let other = per_request(command.get(&oauth_ref("codex"))).await;

        // Assert
        let not_saved = "the renewed login could not be saved";
        let shown = match renewal {
            Renewal::ByTheOperator => "No space left on device",
            _ => not_saved,
        };
        assert!(is_passing_failure(&first, shown), "{case}: {first:?}");
        assert!(is_passing_failure(&next, not_saved), "{case}: {next:?}");
        assert!(forced.is_err(), "{case}");
        assert_eq!(probed, Err(CredentialProbeFailure::Unreadable), "{case}");
        assert_eq!(other.ok().as_deref(), Some("tok-other"), "{case}");
        assert_eq!(rig.flow.post_count(), 1, "{case}");
        let warnings: Vec<_> = events
            .iter()
            .filter(|event| event.level <= tracing::Level::WARN)
            .map(|event| {
                let fields = ["provider", "seat", "failure_class"].map(|name| event.field(name));
                (event.message.as_str(), fields)
            })
            .collect();
        let dropped = "renewed login could not be saved; its new token is dropped";
        let fields = [Some(SEAT), Some(SEAT), Some("credentials_file")];
        assert_eq!(warnings, [(dropped, fields)], "{case}");
    }
}

/// The one who waits is told once, whenever it begins to wait, and it finds the
/// login in use and not locked.
#[tokio::test]
async fn renewals_that_are_not_saved_are_told_as_one_until_somebody_waits() {
    // Arrange
    let rig = Rig::unsaved(3600).await;
    rig.rejected().await;
    let is_told = async || {
        let told = tokio::time::timeout(Duration::from_millis(50), rig.store.renewed_unsaved());
        told.await.is_ok()
    };

    // Act
    let first = is_told().await;
    let held = rig.in_memory().await;
    let second = is_told().await;
    rig.served().await;
    rig.rejected().await;
    let after_another = is_told().await;
    rig.fail_writes(None);
    rig.served().await;
    rig.rejected().await;
    let after_a_saved_one = is_told().await;

    // Assert
    assert_eq!(held.as_deref(), Some("acc-2"));
    assert_eq!(rig.in_file().await.as_deref(), Some("acc-4"), "premise");
    let told = [first, second, after_another, after_a_saved_one];
    assert_eq!(told, [true, false, true, false]);
}
