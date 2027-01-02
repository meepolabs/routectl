//! A login that cannot be renewed beside one or two healthy ones, each used
//! every 10 s and checked every minute for five minutes. Every renewal of a
//! healthy login writes the credentials file, and its reload follows.

use super::rig::POOL;
use super::*;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow};
use routectl_usage::test_support::start_writer;
use std::time::Duration;

/// A model on each login, login a first and the failing one second.
const LOGINS: [(&str, &str); 3] = [("first", "seat-a"), ("one", POOL[0]), ("two", POOL[1])];
const DUE_LEFT: u64 = 30;
const EXPIRED: u64 = 0;

#[derive(Clone, Copy, Debug)]
struct Beside {
    lifetime: u64,
    left: u64,
    answer: Endpoint,
    logins: usize,
}

impl Beside {
    /// The token calls for each login in five minutes.
    async fn calls(self) -> [usize; 3] {
        let row = Row {
            stored: Stored {
                lifetime: self.lifetime,
                left: self.left,
            },
            lifetime: self.lifetime,
            rejects: Rejects::Nothing,
            ..ROW
        };
        let rig = Rig::new(&row, Clock::Held).await;
        rig.world.failing.set((POOL[0], self.answer)).unwrap();
        let logins = &LOGINS[..self.logins];
        for n in 0..30 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            for (model, _) in logins {
                Traffic::InTurn(1).run(&rig, model, false).await;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            rig.age_all(10).await;
            if n % 6 == 5 {
                rig.check_in_background(1000 + n, logins).await;
            }
        }
        assert!(!rig.world.wire.is_stuck(), "the clock was held: {self:?}");
        let calls = rig.world.calls_by_token.lock().unwrap();
        let calls_of = |prefix: &str| {
            let of_login = calls.iter().filter(|(token, _)| token.starts_with(prefix));
            of_login.map(|(_, calls)| calls).sum()
        };
        let of_the_pool = [POOL[0], POOL[1]].map(|seat| calls_of(&format!("rt-{seat}")));
        let all: usize = calls.values().sum();
        [
            all - of_the_pool[0] - of_the_pool[1],
            of_the_pool[0],
            of_the_pool[1],
        ]
    }
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn a_login_that_cannot_be_renewed_is_asked_for_no_more_often_beside_healthy_ones() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let _spans = tracing::subscriber::set_default(tracing_subscriber::registry());
    let mut faults = Vec::new();
    for lifetime in [HOUR, SHORT, 70] {
        for left in [DUE_LEFT, EXPIRED] {
            for answer in [Endpoint::Answers(503), Endpoint::Refuses] {
                for logins in [2, 3] {
                    let row = Beside {
                        lifetime,
                        left,
                        answer,
                        logins,
                    };

                    // Act
                    let calls = row.calls().await;

                    // Assert
                    let healthy = match lifetime {
                        HOUR => 1,
                        SHORT => 3,
                        _ => 8,
                    };
                    let failing = match answer {
                        Endpoint::Refuses => 2,
                        _ => 8,
                    };
                    let limit = [healthy, failing, if logins == 3 { healthy } else { 0 }];
                    if calls.iter().zip(limit).any(|(calls, limit)| *calls > limit) {
                        faults.push(format!("{calls:?}, at most {limit:?}: {row:?}"));
                    }
                }
            }
        }
    }
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

/// Login b fails and pauses, login a is renewed and saved. What the reload that
/// follows costs login b.
#[tokio::test]
#[serial_test::serial]
async fn a_signal_has_a_login_that_fails_tried_again_after_an_own_save_and_a_file_event_does_not() {
    use file_watch::ReloadRequest::{Credentials, CredentialsOnSignal};
    // The requests that wait together, and the calls once they are done.
    type Batch = (&'static [file_watch::ReloadRequest], u32);
    let rows: [&[Batch]; 6] = [
        &[(&[Credentials], 0)],
        &[(&[CredentialsOnSignal], 1)],
        &[(&[Credentials, CredentialsOnSignal], 1)],
        &[(&[CredentialsOnSignal, Credentials], 1)],
        &[(&[Credentials], 0), (&[CredentialsOnSignal], 1)],
        &[(&[CredentialsOnSignal], 1), (&[Credentials], 0)],
    ];
    let xdg = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", xdg.path());
    for batches in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        let due = Stored {
            lifetime: HOUR,
            left: 240,
        };
        due.write(&creds);
        let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::TokenEndpoint(
            503,
        )));
        let store = Arc::new(
            routectl_auth::OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
                .await
                .unwrap(),
        );
        let check = async |seat| store.refresh_if_due("test-loopback", Some(seat)).await;
        check(POOL[0]).await;
        let minted = ScriptedRefresh::Mint("acc-1".into());
        flow.answer_next_with(minted);
        let renewed = check("seat-a").await;
        assert_eq!(renewed, routectl_auth::RefreshOutcome::Refreshed);
        let before = flow.post_count();
        check(POOL[0]).await;
        assert_eq!(flow.post_count(), before, "premise: in its pause");

        let config = Arc::new(Config::default());
        let secrets: Arc<dyn SecretStore> = store.clone();
        let router = build_router_from_config(config.clone(), secrets.clone())
            .await
            .unwrap();
        let swap = Arc::new(ArcSwap::from_pointee(router));
        let (usage, _writer) = start_writer(dir.path().join("usage.db"), CHANNEL_CAPACITY, 0);

        for (requests, expected) in batches {
            // Act
            let before = flow.post_count();
            let (tx, rx) = mpsc::channel(requests.len());
            for request in *requests {
                tx.send(request.clone()).await.unwrap();
            }
            drop(tx);
            let ctx = ReloadContext {
                config_path: None,
                oauth_store: Some(store.clone()),
                secrets: secrets.clone(),
                router_swap: swap.clone(),
                activation_swap: Arc::new(ArcSwap::from_pointee(ActivationState::default())),
                usage: usage.clone(),
                daemon_meta: crate::handlers::status::DaemonMeta::for_test(),
            };
            run_reload_coordinator(config.clone(), ctx, rx, never_shutdown()).await;
            check(POOL[0]).await;

            // Assert
            let calls = flow.post_count() - before;
            assert_eq!(calls, *expected, "{requests:?} of {batches:?}");
        }
    }
}
