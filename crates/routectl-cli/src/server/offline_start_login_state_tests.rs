//! What the start read changes about a login the build could not use, or no
//! longer can: its mark, what requests get and what doctor advises.

use super::*;
use routectl_auth::UnreadableLogins;
use routectl_router::runtime_state::UnusableCause;

const A: Login = ("codex#a", STORED, HOUR);
const O: Login = ("codex", RENEWED, HOUR);
const REBUILT: &str = "credentials reload rebuilt the router";
const REBUILD_FAILED: &str = "credentials reload needed a router rebuild, but it failed";

/// Model `m` on the unlabeled login, outside any pool. It takes the account id
/// from login a, so it loads without its own.
const M: &str = "\n[providers.login-o]\nformat = \"openai-responses\"\n\
     base_url = \"https://chatgpt.com/backend-api/codex\"\n\
     credential = \"oauth://codex\"\naccount_id_ref = \"oauth://codex#a\"\n\
     auth = \"bearer\"\n\n\
     [models.m]\nprovider = \"login-o\"\nupstream = \"gpt-5-codex\"\n";

fn mark_of(router: &Router, model: &str) -> Option<UnusableCause> {
    let targets = router.status_targets(std::time::Instant::now());
    let target = targets.into_iter().find(|t| t.nickname == model);
    let gate = target.expect("a loaded model").gate;
    gate.credential_unusable.map(|mark| mark.cause)
}

/// The accounts marked unusable, with the cause, in the order logged.
fn marked(events: &[CapturedEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|event| event.field("event") == Some("seat_unusable"))
        .map(|event| {
            let field = |name| event.field(name).unwrap_or_default().to_string();
            (field("account"), field("cause"))
        })
        .collect()
}

async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let settled = async {
        while !is_so().await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(WAIT, settled).await.expect(what);
}

/// The rebuild fails when the key of a model that an alias needs is gone.
#[tokio::test]
async fn a_login_outside_a_pool_saved_during_the_start_loses_its_mark_and_serves() {
    for rebuild_fails in [false, true] {
        // Arrange
        let keys = tempfile::tempdir().expect("tempdir");
        let key = keys.path().join("key");
        write_file(&key, "test-key");
        let config_text = format!(
            "{}{M}\n[providers.keyed]\nformat = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:9\"\ncredential = \"file://{}\"\n\
             auth = \"bearer\"\n\n[models.m-key]\nprovider = \"keyed\"\nupstream = \"u\"\n\n\
             [aliases]\nfast = \"m-key\"\n",
            Layout::DirectOnly.config_text(),
            key.display()
        );
        let at_open = File::Holds(&[A]);

        // Act
        let run = async {
            let daemon = start_with(&config_text, at_open, renews(), move |creds, now| {
                File::Holds(&[A, O]).put(creds, now);
                if rebuild_fails {
                    std::fs::remove_file(&key).expect("remove the key");
                }
            })
            .await;
            let answer = daemon.settled_answer("m", false).await;
            let router = daemon.router.clone();
            let is_new_token = daemon.only_the_renewed_token_was_sent().await;
            let calls = daemon.token_endpoint.post_count();
            daemon.stop().await;
            (answer, mark_of(&router.load(), "m"), is_new_token, calls)
        };
        let (outcome, events) = with_capture(Box::pin(run)).await;

        // Assert
        let case = format!("the rebuild fails: {rebuild_fails}");
        assert_eq!(outcome, (Answer::Served, None, true, 0), "{case}");
        let at_the_build = [("codex".to_string(), "not_logged_in".to_string())];
        assert_eq!(marked(&events), at_the_build, "{case}");
        let rebuilds = (count(&events, REBUILT), count(&events, REBUILD_FAILED));
        let failed = usize::from(rebuild_fails);
        assert_eq!(rebuilds, (1 - failed, failed), "{case}");
    }
}

/// Login a in a pool and on its own, and the unlabeled login.
fn every_layout() -> String {
    Layout::PoolAndDirect.config_text() + M
}

fn unreadable_files() -> Vec<(File, UnreadableLogins)> {
    vec![
        (File::Damaged, UnreadableLogins::Damaged),
        #[cfg(unix)]
        (File::Open(&[A, O]), UnreadableLogins::NotPermitted),
    ]
}

#[tokio::test]
async fn a_file_made_readable_during_the_start_brings_every_login_back_and_leaves_no_advice() {
    for (at_open, _) in unreadable_files() {
        // Act
        let good = Some(File::Holds(&[A, O]));
        let daemon = start(&every_layout(), at_open, renews(), good).await;
        let answers = [
            daemon.settled_answer("pooled", false).await,
            daemon.settled_answer("direct", false).await,
            daemon.settled_answer("m", false).await,
        ];

        // Assert
        assert_eq!(answers, [Answer::Served; 3], "{at_open:?}");
        assert_eq!(daemon.printed().await, Vec::<[String; 3]>::new());
        assert_eq!(daemon.token_endpoint.post_count(), 0, "{at_open:?}");
        daemon.stop().await;
    }
}

/// No record changes then, only why the login is out. The pool stands alone: a
/// model that failed to load would ask for the rebuild too.
#[tokio::test]
async fn a_file_repaired_without_a_pool_login_during_the_start_says_it_is_not_stored() {
    // Arrange
    let direct = "[models.direct]\nprovider = \"login-a\"\nupstream = \"gpt-5-codex\"\n\n";
    let both = Layout::PoolAndDirect.config_text();
    let config_text = both.replace(direct, "");
    assert_ne!(config_text, both, "premise: the direct model is gone");

    // Act
    let empty = Some(File::Holds(&[]));
    let daemon = start(&config_text, File::Damaged, renews(), empty).await;
    let is_known =
        async || mark_of(&daemon.router.load(), "pooled") == Some(UnusableCause::NotLoggedIn);
    until("the pool login reads as not stored", is_known).await;

    // Assert
    assert_eq!(daemon.token_endpoint.post_count(), 0);
    daemon.stop().await;
}

/// The advice stands beside the unlabeled login, which was never stored.
#[tokio::test]
async fn a_file_that_goes_bad_during_the_start_names_the_repair_while_the_logins_read_serve() {
    for (file, cause) in unreadable_files() {
        // Act
        let at_open = File::Holds(&[A]);
        let daemon = start(&every_layout(), at_open, renews(), Some(file)).await;
        until("the start read fails", async || {
            daemon.store.unreadable_logins() == Some(cause)
        })
        .await;
        let answers = [
            daemon.send("pooled", false).await,
            daemon.send("direct", false).await,
        ];
        let printed = daemon.printed().await;

        // Assert
        assert_eq!(answers, [Answer::Served; 2], "{file:?}");
        let [[item, _, advice]] = printed.as_slice() else {
            panic!("{file:?}: one item: {printed:?}");
        };
        assert!(item.contains("login-o: Not logged in"), "{item}");
        assert_eq!(*advice, format!("remediation: {}", cause.advice()));
        assert!(!advice.contains("restart"), "{advice}");
        assert_eq!(daemon.token_endpoint.post_count(), 0, "{file:?}");
        daemon.stop().await;
    }
}

/// Nothing is read then, so nothing changes.
#[tokio::test]
async fn a_damaged_file_moved_away_during_the_start_is_still_named_as_the_cause() {
    // Act
    let run = async {
        let missing = Some(File::Missing);
        let daemon = start(&every_layout(), File::Damaged, renews(), missing).await;
        let printed = daemon.printed().await;
        let store = daemon.store.clone();
        let token_endpoint = daemon.token_endpoint.clone();
        // Stopping waits for the reload task, which reads the file first.
        daemon.stop().await;
        (printed, store, token_endpoint.post_count())
    };
    let ((printed, store, calls), events) = with_capture(Box::pin(run)).await;

    // Assert
    let login = SecretRef::parse("oauth://codex#a").expect("a login ref");
    let error = store.get(&login).await.expect_err("no login can be read");
    assert!(error.to_string().contains("is corrupted"), "{error}");
    assert_eq!(store.unreadable_logins(), Some(UnreadableLogins::Damaged));
    let repair = UnreadableLogins::Damaged.advice();
    let is_named = printed
        .iter()
        .any(|[_, _, advice]| advice.contains(&repair));
    assert!(is_named, "{printed:?}");
    assert_eq!(count(&events, "credentials reload"), 0, "{events:?}");
    assert_eq!(calls, 0);
}

#[tokio::test]
async fn a_good_file_written_after_a_damaged_one_was_moved_away_brings_every_login_back() {
    // Arrange
    let missing = Some(File::Missing);
    let daemon = start(&every_layout(), File::Damaged, renews(), missing).await;

    // Act
    File::Holds(&[A, O]).put(daemon.store.path(), unix_now());
    let answers = [
        daemon.settled_answer("pooled", false).await,
        daemon.settled_answer("direct", false).await,
        daemon.settled_answer("m", false).await,
    ];

    // Assert
    assert_eq!(answers, [Answer::Served; 3]);
    assert_eq!(daemon.token_endpoint.post_count(), 0);
    daemon.stop().await;
}
