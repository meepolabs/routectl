//! Which reload of the credentials file ends the refresh pauses: any but the
//! one a file event asks for that finds what this store itself wrote last.

use super::*;
use crate::RenewalFailureReason::NotSaved;
use crate::oauth::file_io::write_fault::{self, WriteFault};

/// The login whose renewal failed. Nothing but a reload ends its pause here.
const PAUSED: &str = "anthropic#paused";
const OTHER: &str = "anthropic#other";
const ADDED: &str = "anthropic#added";

#[derive(Clone, Copy, Debug)]
enum Step {
    /// Login a is renewed and saved.
    Renewal,
    /// The same when the write lands and reports an error.
    RenewalLandsWithAnError,
    ProjectIdStored,
    ProjectIdCleared,
    /// Writes nothing: the file holds another project id or none.
    ProjectIdOfAnotherToClear,
    SignIn,
    Logout,
    /// Writes nothing: the file holds no such login.
    LogoutOfNoLogin,
    /// Another process stores a login of this seat.
    OthersLogin(&'static str),
    OthersLogout(&'static str),
    /// Another process changes only what no token endpoint decides.
    OthersProjectId(&'static str),
    /// Another process writes the content the file has already.
    OthersCopy,
    /// A rejection takes the login another process stored.
    Adoption,
    /// The file is damaged, and a reload meets it.
    DamageIsRead,
    /// The file is damaged and nothing reads it.
    DamageGoesUnread,
    /// The file gets back the content it had before the damage.
    Repair,
    /// The read when the watch of the file starts.
    StartRead,
    FileEvent,
}

struct Saves {
    rig: Rig,
    undamaged: Vec<u8>,
}

impl Saves {
    /// Login a, one login whose renewal is paused, and one more.
    async fn new() -> Self {
        let flow = ScriptedRefreshFlow::new(ScriptedRefresh::Mint(MINTED.into()));
        Self::over(flow).await
    }

    async fn over(flow: ScriptedRefreshFlow) -> Self {
        let rig = Rig::over(login(STORED, 3600), flow, None).await;
        for seat in [PAUSED, OTHER] {
            let written = rig.elsewhere.write_record(seat, login(seat, 3600)).await;
            written.unwrap();
        }
        rig.store.reload_from_disk().await.unwrap();
        let failure = OAuthError::Network("x".into());
        let store = &rig.store;
        store.record_transient_failure("anthropic", PAUSED, &failure);
        Self {
            rig,
            undamaged: Vec::new(),
        }
    }

    async fn run(&mut self, steps: &[Step]) {
        for step in steps {
            self.step(*step).await;
        }
    }

    async fn step(&mut self, step: Step) {
        let store = &self.rig.store;
        let elsewhere = &self.rig.elsewhere;
        match step {
            Step::Renewal => {
                store.force_refresh(SEAT, None).await.unwrap();
            }
            Step::RenewalLandsWithAnError => {
                write_fault::set(&self.rig.path, Some(WriteFault::LandsUnsynced));
                store.force_refresh(SEAT, None).await.unwrap();
                write_fault::set(&self.rig.path, None);
                let failure = store.renewal_failures()[SEAT];
                assert_eq!(failure.reason, NotSaved, "premise");
            }
            Step::ProjectIdStored => store.set_cloud_project_id(SEAT, "own").await.unwrap(),
            Step::ProjectIdCleared => {
                let cleared = store.clear_cloud_project_id_if_matches(SEAT, "own").await;
                assert!(cleared.unwrap(), "premise");
            }
            Step::ProjectIdOfAnotherToClear => {
                let cleared = store.clear_cloud_project_id_if_matches(SEAT, "no").await;
                assert!(!cleared.unwrap(), "premise");
            }
            Step::SignIn => {
                let record = login("tok-own-sign-in", 3600);
                store.write_record(SEAT, record).await.unwrap();
            }
            Step::Logout => assert!(store.logout(SEAT).await.unwrap(), "premise"),
            Step::LogoutOfNoLogin => {
                assert!(!store.logout("codex").await.unwrap(), "premise");
            }
            Step::OthersLogin(seat) => {
                let record = login(NEW_LOGIN, 3600);
                elsewhere.write_record(seat, record).await.unwrap();
            }
            Step::OthersLogout(seat) => {
                assert!(elsewhere.logout(seat).await.unwrap(), "premise");
            }
            Step::OthersProjectId(seat) => {
                let stored = elsewhere.set_cloud_project_id(seat, "others").await;
                stored.unwrap();
            }
            Step::OthersCopy => {
                let content = std::fs::read(&self.rig.path).unwrap();
                write_creds_0600(&self.rig.path, &content);
            }
            Step::Adoption => {
                store.take_newer_login(SEAT, true).await;
                let held = store.read_record(SEAT).await.unwrap();
                assert_eq!(held.access_token.expose(), NEW_LOGIN, "premise");
            }
            Step::DamageIsRead | Step::DamageGoesUnread => {
                self.undamaged = std::fs::read(&self.rig.path).unwrap();
                write_creds_0600(&self.rig.path, b"{");
                if matches!(step, Step::DamageIsRead) {
                    store.reload_after_file_event().await.unwrap_err();
                }
            }
            Step::Repair => write_creds_0600(&self.rig.path, &self.undamaged),
            Step::StartRead => {
                store.reload_from_disk_keeping_pauses().await.unwrap();
            }
            Step::FileEvent => {
                store.reload_after_file_event().await.unwrap();
            }
        }
    }

    fn is_paused(&self) -> bool {
        self.rig.store.cooldown_snapshot(PAUSED).is_some()
    }
}

/// Run each row's steps, then the reload of one file event, and check whether
/// the pause goes on after it.
async fn assert_paused_after_the_event(rows: &[(&str, &[Step])], expected: bool) {
    let mut mismatches = Vec::new();
    for (case, steps) in rows {
        // Arrange
        let mut saves = Saves::new().await;
        saves.run(steps).await;
        let was_paused = saves.is_paused();

        // Act
        saves.step(Step::FileEvent).await;

        // Assert
        if (was_paused, saves.is_paused()) != (true, expected) {
            mismatches.push(*case);
        }
    }
    assert!(
        mismatches.is_empty(),
        "paused before the event, and after it {expected}: {mismatches:#?}"
    );
}

#[tokio::test]
async fn a_file_event_that_finds_the_own_last_write_ends_no_pause() {
    use Step::*;
    let rows: [(&str, &[Step]); 10] = [
        ("a renewal", &[Renewal]),
        ("a sign-in", &[SignIn]),
        ("a logout", &[Logout]),
        ("a project id", &[ProjectIdStored]),
        ("a project id cleared", &[ProjectIdStored, ProjectIdCleared]),
        ("two own writes in one event", &[Renewal, SignIn]),
        ("two events of one write", &[Renewal, FileEvent]),
        (
            "an update that writes nothing after a write",
            &[Renewal, LogoutOfNoLogin],
        ),
        (
            "another process's login found by the read at the start",
            &[OthersLogin(OTHER), StartRead, Renewal],
        ),
        (
            "a write with an error first",
            &[RenewalLandsWithAnError, SignIn],
        ),
    ];
    assert_paused_after_the_event(&rows, true).await;
}

#[tokio::test]
async fn a_file_event_that_finds_another_writers_change_ends_every_pause() {
    use Step::*;
    let rows: [(&str, &[Step]); 12] = [
        ("the same login", &[Renewal, OthersLogin(SEAT)]),
        ("another login", &[Renewal, OthersLogin(OTHER)]),
        ("a third login added", &[Renewal, OthersLogin(ADDED)]),
        ("another login removed", &[Renewal, OthersLogout(OTHER)]),
        ("a project id", &[Renewal, OthersProjectId(OTHER)]),
        ("before the own write", &[OthersLogin(OTHER), Renewal]),
        ("adopted before the event", &[OthersLogin(SEAT), Adoption]),
        (
            "adopted, then an own write",
            &[SignIn, OthersLogin(SEAT), Adoption, ProjectIdStored],
        ),
        ("the same content, nothing written here", &[OthersCopy]),
        (
            "the same content, only an update here that wrote nothing",
            &[LogoutOfNoLogin, OthersCopy],
        ),
        (
            "the first own write, which reports an error",
            &[RenewalLandsWithAnError],
        ),
        (
            "the same content, nothing written here since another's change",
            &[Renewal, OthersLogin(OTHER), StartRead, OthersCopy],
        ),
    ];
    assert_paused_after_the_event(&rows, false).await;
}

/// Four of the writers cache the whole file they found, so the read of the
/// event finds nothing that differs from memory.
#[tokio::test]
async fn another_logins_change_that_an_own_save_took_into_memory_ends_every_pause() {
    use Step::*;
    let rows: [(&str, &[Step]); 10] = [
        ("a project id", &[OthersLogin(OTHER), ProjectIdStored]),
        (
            "a project id cleared",
            &[ProjectIdStored, OthersLogin(OTHER), ProjectIdCleared],
        ),
        (
            "no project id cleared",
            &[OthersLogin(OTHER), ProjectIdOfAnotherToClear],
        ),
        ("a sign-in", &[OthersLogin(OTHER), SignIn]),
        ("a logout", &[OthersLogin(OTHER), Logout]),
        (
            "no login to log out",
            &[OthersLogin(OTHER), LogoutOfNoLogin],
        ),
        (
            "nothing written, after an own write",
            &[Renewal, OthersLogin(OTHER), LogoutOfNoLogin],
        ),
        (
            "two own writes, the change in the first",
            &[OthersLogin(OTHER), SignIn, Renewal],
        ),
        (
            "a login added, two own writes",
            &[OthersLogin(ADDED), SignIn, ProjectIdStored],
        ),
        (
            "the renewed login's own project id",
            &[OthersProjectId(SEAT), Renewal],
        ),
    ];
    assert_paused_after_the_event(&rows, false).await;
}

/// The own save can be the first event after the repair.
#[tokio::test]
async fn a_file_that_can_be_read_again_ends_every_pause_although_the_last_write_is_the_own_one() {
    use Step::*;
    let rows: [(&str, &[Step]); 2] = [
        (
            "repaired to the own write",
            &[Renewal, DamageIsRead, Repair],
        ),
        (
            "an own write after the repair",
            &[Renewal, DamageIsRead, Repair, SignIn],
        ),
    ];
    assert_paused_after_the_event(&rows, false).await;
}

#[tokio::test]
async fn damage_that_no_read_met_is_no_repair() {
    // Arrange
    let mut saves = Saves::new().await;
    let steps = [Step::Renewal, Step::DamageGoesUnread, Step::Repair];

    // Act
    saves.run(&steps).await;
    saves.step(Step::FileEvent).await;

    // Assert
    assert!(saves.is_paused());
}

#[tokio::test]
async fn a_sign_in_of_the_paused_login_by_another_process_ends_its_pause() {
    // Arrange
    let mut saves = Saves::new().await;
    saves.step(Step::Renewal).await;

    // Act
    let steps = [Step::OthersLogin(PAUSED), Step::FileEvent];
    saves.run(&steps).await;

    // Assert
    assert!(!saves.is_paused());
}

#[tokio::test]
async fn a_reload_without_a_file_event_ends_every_pause_after_an_own_save() {
    // Arrange
    let mut saves = Saves::new().await;
    saves.step(Step::Renewal).await;

    // Act
    saves.rig.store.reload_from_disk().await.unwrap();

    // Assert
    assert!(!saves.is_paused());
}

/// Only the pauses depend on who wrote the file.
#[tokio::test]
async fn the_reload_after_an_own_save_does_everything_else() {
    // Arrange
    let mut saves = Saves::new().await;
    saves.step(Step::OthersLogin(SEAT)).await;
    saves.run(&[Step::Adoption, Step::ProjectIdStored]).await;
    let store = saves.rig.store.clone();
    let before = store.reload_generation();

    // Act
    let adopted = store.reload_after_file_event().await.unwrap();
    saves.step(Step::ProjectIdCleared).await;
    let own = store.reload_after_file_event().await.unwrap();

    // Assert
    assert_eq!(adopted.into_iter().collect::<Vec<_>>(), [SEAT]);
    assert!(own.is_empty());
    assert_eq!(store.reload_generation(), before + 2);
}

/// A save that waits its turn is tried again after any reload.
#[tokio::test]
async fn the_reload_after_an_own_save_ends_the_pause_of_the_later_save() {
    // Arrange
    let rig = Saves::new().await.rig;
    write_fault::set(&rig.path, Some(WriteFault::DiskFull));
    rig.store.force_refresh(SEAT, None).await.unwrap();
    write_fault::set(&rig.path, None);
    let is_saved_after_a_request = async || {
        rig.token().await.unwrap();
        let _turn = rig.store.inner.unsaved.turn_for_tests().await;
        rig.store.renewal_failures().is_empty()
    };
    assert!(!is_saved_after_a_request().await, "premise: in its pause");

    // Act
    rig.store.reload_after_file_event().await.unwrap();

    // Assert
    assert!(is_saved_after_a_request().await);
}

/// Whether the write landed is not known, so it says nothing about who wrote
/// the file last: that is this store only if it was before.
#[tokio::test]
async fn a_save_that_lands_with_an_error_costs_a_login_that_fails_one_token_call_at_most() {
    for (is_first_write, expected) in [(true, 2), (false, 1)] {
        // Arrange
        let mut saves = Saves::new().await;
        let failing = login(PAUSED, MINUTES_LEFT);
        let store = saves.rig.store.clone();
        store.write_record(PAUSED, failing).await.unwrap();
        if is_first_write {
            // As at the start: this store has written nothing.
            saves
                .run(&[Step::OthersLogin(OTHER), Step::FileEvent])
                .await;
        }
        let flow = saves.rig.flow.clone();
        let failing_calls = async || {
            flow.set_script(ScriptedRefresh::TokenEndpoint(503));
            let before = flow.post_count();
            let _ = store.refresh_if_due("anthropic", Some("paused")).await;
            flow.set_script(ScriptedRefresh::Mint(MINTED.into()));
            flow.post_count() - before
        };
        let mut calls = failing_calls().await;
        saves.step(Step::RenewalLandsWithAnError).await;

        // Act
        saves.step(Step::FileEvent).await;
        calls += failing_calls().await;
        saves.run(&[Step::Renewal, Step::FileEvent]).await;
        let calls_after_a_save = failing_calls().await;

        // Assert
        let case = format!("first write: {is_first_write}");
        assert_eq!((calls, calls_after_a_save), (expected, 0), "{case}");
    }
}
