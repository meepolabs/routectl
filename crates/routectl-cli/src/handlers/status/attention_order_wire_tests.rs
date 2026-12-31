//! Reads of `/status` and `/status/attention` that reach the attention memory
//! out of the order they observed in, driven through the real routes with
//! test holds, never by timing. A read's router and daemon sample is ordered
//! by its ticket and its doctor result by its gather; each reply renders its
//! own coverage and instant, never a state the memory has moved past.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use routectl_auth::atomic_write::write_0600_atomic;
use routectl_router::runtime_state::UnusableCause;
use routectl_testkit::ScopedEnv;
use serde_json::Value;
use tower::ServiceExt;

use super::super::test_hooks::StatusTestHooks;
use super::super::{DaemonMeta, StatusState, status_router};
use super::tests::{LONG_UP, seats_config, seats_router, swap_of};
use super::*;
use crate::server::AppState;

const ROUTES: [&str; 2] = ["/status", "/status/attention"];
const UNUSABLE_KEY: &str = "account_unusable:anthropic#work";
const DOCTOR_KEY: &str = "doctor_failure:auth/oauth credentials";

/// A daemon over two seats on one login, with an on-disk config and a
/// credential store under a scoped config home that a test breaks and
/// repairs. The store starts absent, which the doctor passes.
struct Daemon {
    state: Arc<StatusState>,
    router: Arc<arc_swap::ArcSwap<routectl_router::Router>>,
    creds: std::path::PathBuf,
    _xdg: ScopedEnv,
    _dir: tempfile::TempDir,
}

impl Daemon {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let config_path = dir.path().join("config.toml");
        std::fs::write(&config_path, seats_config()).expect("write config");
        let creds = dir.path().join("routectl").join("credentials.json");
        std::fs::create_dir_all(creds.parent().expect("parent")).expect("mkdir");
        let router = swap_of(seats_router());
        let app = AppState::for_test(Arc::clone(&router));
        let mut status = StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test())
            .with_test_hooks(StatusTestHooks::default());
        status.attention = Arc::new(AttentionState::started_at(
            std::time::Instant::now()
                .checked_sub(LONG_UP)
                .expect("the uptime fits the monotonic clock"),
        ));
        status.usage_db_path = dir.path().join("absent-usage.db");
        Self {
            state: Arc::new(status),
            router,
            creds,
            _xdg: xdg,
            _dir: dir,
        }
    }

    fn hooks(&self) -> &StatusTestHooks {
        &self.state.test_hooks
    }

    /// The doctor fails its auth section.
    fn break_store(&self) {
        write_0600_atomic(&self.creds, b"not json").expect("write a malformed credential store");
    }

    /// The doctor passes again.
    fn repair_store(&self) {
        std::fs::remove_file(&self.creds).expect("remove the credential store");
    }

    fn mark_unusable(&self) {
        assert!(
            self.router
                .load()
                .mark_credential_unusable_for_tests("m-b", UnusableCause::NotLoggedIn)
        );
    }

    fn clear_unusable(&self) {
        assert!(self.router.load().reset_credential_for_tests("m-b"));
    }

    /// The attention panel of one read of `uri`.
    async fn read(&self, uri: &'static str) -> Value {
        attention_of(&self.state, uri).await
    }

    /// A read of `uri` running on its own task.
    fn spawn_read(&self, uri: &'static str) -> tokio::task::JoinHandle<Value> {
        let state = Arc::clone(&self.state);
        tokio::spawn(async move { attention_of(&state, uri).await })
    }
}

async fn attention_of(state: &Arc<StatusState>, uri: &str) -> Value {
    let resp = status_router()
        .with_state(Arc::clone(state))
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).expect("a JSON body");
    if uri == "/status" {
        body["panels"]["attention"].clone()
    } else {
        body
    }
}

/// The item under `key`: its state, `since_ms` and `recovered_at_ms`.
fn item(panel: &Value, key: &str) -> Option<(String, Value, Value)> {
    items(panel)
        .iter()
        .find(|item| item["key"] == key)
        .map(|item| {
            (
                item["state"].as_str().expect("state").to_string(),
                item["since_ms"].clone(),
                item["recovered_at_ms"].clone(),
            )
        })
}

fn items(panel: &Value) -> &Vec<Value> {
    panel["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items: {panel}"))
}

/// `(broken, degraded, recovered, doctor_fail)`.
fn counts(panel: &Value) -> [u64; 4] {
    let counts = &panel["data"]["counts"];
    ["broken", "degraded", "recovered", "doctor_fail"].map(|name| {
        counts[name]
            .as_u64()
            .unwrap_or_else(|| panic!("{name}: {panel}"))
    })
}

fn as_of_ms(panel: &Value) -> i64 {
    let text = panel["as_of"]
        .as_str()
        .unwrap_or_else(|| panic!("as_of: {panel}"));
    let parsed = time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|err| panic!("as_of {text}: {err}"));
    i64::try_from(parsed.unix_timestamp_nanos() / 1_000_000).expect("fits")
}

/// Every reply is consistent with itself: each key once, the counts are the
/// listed items', no recovery before its start, and no date after the
/// reply's own instant (to its second).
fn assert_self_consistent(panel: &Value, case: &str) {
    let listed = items(panel);
    let keys: BTreeSet<&str> = listed
        .iter()
        .map(|i| i["key"].as_str().expect("key"))
        .collect();
    assert_eq!(
        keys.len(),
        listed.len(),
        "{case}: a key is listed twice: {panel}"
    );
    let tally = |state: &str, severity: Option<&str>| {
        listed
            .iter()
            .filter(|i| i["state"] == state && severity.is_none_or(|s| i["severity"] == s))
            .count() as u64
    };
    let doctor_fail = listed
        .iter()
        .filter(|i| i["state"] == "active" && i["kind"] == "doctor_failure")
        .count() as u64;
    assert_eq!(
        counts(panel),
        [
            tally("active", Some("broken")),
            tally("active", Some("degraded")),
            tally("recovered", None),
            doctor_fail
        ],
        "{case}: {panel}"
    );
    let latest = as_of_ms(panel) + 999;
    for i in listed {
        let since = i["since_ms"].as_i64();
        let recovered = i["recovered_at_ms"].as_i64();
        assert!(
            recovered.is_none_or(|at| since.is_none_or(|s| at >= s)),
            "{case}: recovered before its start: {i}"
        );
        assert!(
            since.is_none_or(|at| at <= latest) && recovered.is_none_or(|at| at <= latest),
            "{case}: a date after the reply's own instant: {i}"
        );
    }
}

fn wall_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after the epoch");
    i64::try_from(since.as_millis()).expect("fits")
}

/// A read whose router sample is older reaches the memory after a newer
/// read that changed a router item. It renders its own coverage and instant
/// but lists the item as the newer read recorded it: newly unusable stays
/// active though the older sample saw it usable, newly cleared stays
/// recovered though the older sample saw it unusable. A date after its own
/// instant is shown as none, and its counts are its listed items'. The next
/// read shows what the newer read did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_stale_router_sample_lists_what_the_newer_read_recorded_on_both_routes() {
    // (name, before the reads, the change between them, the newer read shows)
    type Step = fn(&Daemon);
    let rows: [(&str, Step, Step, &str); 2] = [
        ("newly unusable", |_| {}, Daemon::mark_unusable, "active"),
        (
            "newly cleared",
            Daemon::mark_unusable,
            Daemon::clear_unusable,
            "recovered",
        ),
    ];
    for uri in ROUTES {
        for (name, before, change, newer_state) in rows {
            // Arrange
            let case = format!("{uri} {name}");
            let daemon = Daemon::new();
            before(&daemon);
            daemon.read(uri).await;
            daemon.hooks().hold_before_reconcile.arm();
            let stale = daemon.spawn_read(uri);
            daemon.hooks().hold_before_reconcile.arrived().await;
            change(&daemon);
            let newer = daemon.read(uri).await;

            // Act
            daemon.hooks().hold_before_reconcile.release();
            let stale = stale.await.expect("the stale read finishes");
            let next = daemon.read(uri).await;

            // Assert
            let newer_item = item(&newer, UNUSABLE_KEY);
            assert_eq!(
                newer_item.as_ref().map(|i| i.0.as_str()),
                Some(newer_state),
                "premise {case}: {newer}"
            );
            let (state, since, recovered) = newer_item.clone().expect("premise");
            let (stale_state, stale_since, stale_recovered) =
                item(&stale, UNUSABLE_KEY).unwrap_or_else(|| panic!("{case}: {stale}"));
            assert_eq!(stale_state, state, "{case}: {stale}");
            assert!(
                stale_since == since || stale_since.is_null(),
                "{case}: the newer read's start or none: {stale}"
            );
            assert!(
                stale_recovered == recovered || stale_recovered.is_null(),
                "{case}: the newer read's recovery or none: {stale}"
            );
            assert_eq!(stale["data"]["coverage"]["doctor"], "current", "{case}");
            assert!(
                as_of_ms(&stale) <= as_of_ms(&newer),
                "{case}: its own instant"
            );
            assert_self_consistent(&stale, &case);
            assert_eq!(item(&next, UNUSABLE_KEY), newer_item, "{case}: {next}");
        }
    }
}

/// A doctor result whose gather overlapped an applied one, carried by a read
/// whose router sample is the newest: its router change applies (the account
/// marked unusable after the fresh read is listed from it and kept by the
/// next read), while the failure its older gather saw does not undo the
/// fresh read's recovery: it lists the recovery as stored and changes no
/// doctor history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_read_only_doctor_result_on_the_newest_sample_still_applies_its_router_change() {
    for uri in ROUTES {
        // Arrange
        let daemon = Daemon::new();
        daemon.break_store();
        let first = daemon.read(uri).await;
        daemon.hooks().hold_before_sample.arm();
        let stale_doctor = daemon.spawn_read(uri);
        daemon.hooks().hold_before_sample.arrived().await;
        daemon.repair_store();
        let fresh = daemon.read(uri).await;
        daemon.mark_unusable();

        // Act
        daemon.hooks().hold_before_sample.release();
        let shown = stale_doctor.await.expect("the read finishes");
        let next = daemon.read(uri).await;

        // Assert
        let first_doctor = item(&first, DOCTOR_KEY).expect("premise: the doctor fails");
        assert_eq!(
            item(&fresh, DOCTOR_KEY).map(|i| i.0),
            Some("recovered".to_string()),
            "premise {uri}"
        );
        let unusable = item(&shown, UNUSABLE_KEY).unwrap_or_else(|| panic!("{uri}: {shown}"));
        assert_eq!(unusable.0, "active", "{uri}");
        assert_eq!(
            item(&shown, DOCTOR_KEY),
            item(&fresh, DOCTOR_KEY),
            "{uri}: the fresh read's recovery, not its own older finding"
        );
        let [_, _, recovered, doctor_fail] = counts(&shown);
        assert_eq!((recovered, doctor_fail), (1, 0), "{uri}: {shown}");
        assert_self_consistent(&shown, uri);
        assert_eq!(item(&next, UNUSABLE_KEY), Some(unusable), "{uri}");
        assert_eq!(
            item(&next, DOCTOR_KEY),
            Some((
                "recovered".to_string(),
                first_doctor.1,
                item(&fresh, DOCTOR_KEY).expect("premise").2
            )),
            "{uri}: the recovery and its dates stand"
        );
    }
}

/// Read A gathers a doctor failure and samples, then waits; read B samples
/// later with no doctor report and sees the account newly unusable; A then
/// reaches the memory. A's finding is recorded from A's own instant, A's
/// reply also lists B's newer account, B's account stands, a clear read C
/// records the recovery from its instant, and the read after C shows no
/// recurrence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn an_older_sample_s_doctor_finding_applies_around_a_newer_read_with_no_report() {
    for uri in ROUTES {
        // Arrange
        let daemon = Daemon::new();
        daemon.read(uri).await;
        daemon.break_store();
        daemon.hooks().hold_before_reconcile.arm();
        let a = daemon.spawn_read(uri);
        daemon.hooks().hold_before_reconcile.arrived().await;
        daemon.mark_unusable();
        daemon
            .hooks()
            .fail_next_doctor_gather
            .store(true, Ordering::SeqCst);
        let b = daemon.read(uri).await;

        // Act
        daemon.hooks().hold_before_reconcile.release();
        let a = a.await.expect("read A finishes");
        daemon.repair_store();
        let c = daemon.read(uri).await;
        let after = daemon.read(uri).await;

        // Assert
        assert_eq!(
            b["data"]["coverage"]["doctor"], "unavailable",
            "premise {uri}"
        );
        assert_eq!(
            item(&b, DOCTOR_KEY),
            None,
            "{uri}: B records no doctor item"
        );
        let b_unusable = item(&b, UNUSABLE_KEY).unwrap_or_else(|| panic!("premise {uri}: {b}"));
        let a_doctor = item(&a, DOCTOR_KEY).unwrap_or_else(|| panic!("{uri}: {a}"));
        assert_eq!(a_doctor.0, "active", "{uri}");
        let a_since = a_doctor.1.as_i64().expect("dated from A");
        assert!(
            a_since <= as_of_ms(&a) + 999 && a_since < as_of_ms(&b) + 999,
            "{uri}"
        );
        let a_unusable = item(&a, UNUSABLE_KEY).unwrap_or_else(|| panic!("{uri}: {a}"));
        assert_eq!(a_unusable.0, "active", "{uri}: A lists B's account");
        assert!(
            a_unusable.1 == b_unusable.1 || a_unusable.1.is_null(),
            "{uri}: B's start or none: {a}"
        );
        assert_self_consistent(&a, uri);
        assert_eq!(
            item(&c, UNUSABLE_KEY),
            Some(b_unusable),
            "{uri}: B's state stands"
        );
        let recovery = item(&c, DOCTOR_KEY).unwrap_or_else(|| panic!("{uri}: {c}"));
        assert_eq!(recovery.0, "recovered", "{uri}");
        assert_eq!(recovery.1, a_doctor.1, "{uri}: first seen by A");
        assert!(recovery.2.as_i64().expect("dated") >= a_since, "{uri}");
        assert_eq!(
            item(&after, DOCTOR_KEY),
            Some(recovery),
            "{uri}: no recurrence"
        );
    }
}

/// The mixed case on the routes: read D gathers first, read R gathers after
/// D's gather ended and sees the doctor changed; R samples before D, and D
/// reaches the memory first. R's doctor change applies, dated no earlier
/// than D's transition, so no recovery precedes its first sighting and no
/// recurrence precedes its recovery. R's reply shows no date after its own
/// instant, and the next read shows the history with the later date.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_newer_doctor_result_on_an_older_sample_keeps_the_transitions_in_order() {
    for uri in ROUTES {
        for repair in [true, false] {
            // Arrange
            let case = format!("{uri} {}", if repair { "repair" } else { "break" });
            let daemon = Daemon::new();
            daemon.break_store();
            daemon.read(uri).await;
            if repair {
                daemon.repair_store();
                daemon.read(uri).await;
                daemon.break_store();
            } else {
                daemon.repair_store();
            }
            daemon.hooks().hold_before_sample.arm();
            let d = daemon.spawn_read(uri);
            daemon.hooks().hold_before_sample.arrived().await;
            if repair {
                daemon.repair_store();
            } else {
                daemon.break_store();
            }
            daemon.hooks().hold_before_reconcile.arm();
            let r = daemon.spawn_read(uri);
            daemon.hooks().hold_before_reconcile.arrived().await;
            daemon.hooks().hold_before_sample.release();
            let d = d.await.expect("read D finishes");

            // Act
            daemon.hooks().hold_before_reconcile.release();
            let r = r.await.expect("read R finishes");
            let next = daemon.read(uri).await;

            // Assert
            let d_item = item(&d, DOCTOR_KEY).unwrap_or_else(|| panic!("premise {case}: {d}"));
            let r_item = item(&r, DOCTOR_KEY).unwrap_or_else(|| panic!("{case}: {r}"));
            let next_item = item(&next, DOCTOR_KEY).unwrap_or_else(|| panic!("{case}: {next}"));
            let (seen, d_transition) = if repair {
                ("recovered", d_item.1.as_i64().expect("D's first sighting"))
            } else {
                ("active", d_item.2.as_i64().expect("D's recovery"))
            };
            assert_eq!(
                d_item.0,
                if repair { "active" } else { "recovered" },
                "premise {case}"
            );
            assert_eq!(r_item.0, seen, "{case}: R's own finding");
            assert_self_consistent(&r, &case);
            assert_eq!(next_item.0, seen, "{case}: {next}");
            let recorded = if repair {
                next_item.2.as_i64()
            } else {
                next_item.1.as_i64()
            };
            assert!(
                recorded.expect("the next read dates it") >= d_transition,
                "{case}: the change predates D's: {next_item:?} after {d_item:?}"
            );
            assert_self_consistent(&next, &case);
        }
    }
}

/// In order, nothing changes: each read dates what it newly saw at its own
/// sample, taken after its gather, so a doctor failure first seen by a read
/// is dated no earlier than the moment that read's gather was let go, and
/// its recovery by the clearing read the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn sequential_reads_date_each_change_at_the_read_that_saw_it() {
    for uri in ROUTES {
        // Arrange
        let daemon = Daemon::new();
        daemon.read(uri).await;
        daemon.break_store();
        daemon.hooks().hold_before_sample.arm();
        let failing = daemon.spawn_read(uri);
        daemon.hooks().hold_before_sample.arrived().await;
        let failing_released = wall_ms();

        // Act
        daemon.hooks().hold_before_sample.release();
        let failing = failing.await.expect("the read finishes");
        daemon.repair_store();
        let cleared_from = wall_ms();
        let cleared = daemon.read(uri).await;
        let next = daemon.read(uri).await;

        // Assert
        let seen = item(&failing, DOCTOR_KEY).unwrap_or_else(|| panic!("{uri}: {failing}"));
        let since = seen.1.as_i64().expect("dated");
        assert!(
            since >= failing_released,
            "{uri}: dated at the sample, not the gather"
        );
        assert_eq!(
            since / 1000,
            as_of_ms(&failing) / 1000,
            "{uri}: its own instant"
        );
        let recovered = item(&cleared, DOCTOR_KEY).unwrap_or_else(|| panic!("{uri}: {cleared}"));
        assert_eq!(recovered.1, seen.1, "{uri}");
        let at = recovered.2.as_i64().expect("dated");
        assert!(at >= cleared_from, "{uri}");
        assert_eq!(
            at / 1000,
            as_of_ms(&cleared) / 1000,
            "{uri}: its own instant"
        );
        assert_eq!(item(&next, DOCTOR_KEY), Some(recovered), "{uri}");
    }
}

/// Many reads of both routes run at once while the doctor verdict and an
/// account flip between them. Every reply is consistent with itself and
/// dates nothing after its own instant, and once the flips stop the next
/// read's history is ordered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[serial_test::serial]
async fn many_concurrent_readers_on_both_routes_stay_self_consistent() {
    // Arrange
    let daemon = Daemon::new();
    daemon.read("/status").await;

    // Act
    let mut replies = Vec::new();
    for round in 0..12 {
        let breaks = round % 2 == 0;
        let readers: Vec<_> = (0..8).map(|n| daemon.spawn_read(ROUTES[n % 2])).collect();
        if breaks {
            daemon.break_store();
            daemon.mark_unusable();
        } else {
            daemon.repair_store();
            daemon.clear_unusable();
        }
        for reader in readers {
            replies.push(reader.await.expect("a read finishes"));
        }
        if breaks {
            // Only after the readers: a read whose gather overlaps an applied
            // one shows the failure without recording it.
            let settled = daemon.read(ROUTES[round / 2 % 2]).await;
            let recorded = item(&settled, DOCTOR_KEY);
            assert!(
                recorded
                    .as_ref()
                    .is_some_and(|(state, since, _)| state == "active" && since.is_i64()),
                "round {round}: the doctor failure is recorded: {settled}"
            );
            replies.push(settled);
        }
    }
    let next = daemon.read("/status/attention").await;

    // Assert
    assert_eq!(replies.len(), 102);
    for (n, reply) in replies.iter().enumerate() {
        assert_self_consistent(reply, &format!("reply {n}"));
    }
    assert_self_consistent(&next, "next");
    assert!(
        items(&next).iter().any(|i| i["key"] == DOCTOR_KEY),
        "control: the doctor flips reached the memory: {next}"
    );
}
