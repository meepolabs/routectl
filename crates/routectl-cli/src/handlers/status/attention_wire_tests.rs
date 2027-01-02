//! `/status/attention` on the wire: the aggregate member serializes what the
//! standalone route does, the aggregate runs one doctor gather, a read whose
//! doctor gather overlapped a newer read's renders its own findings without
//! changing doctor history,
//! the closed token sets are welded to their enums, and the populated
//! fixtures carry every item state and both doctor coverage states.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use routectl_auth::atomic_write::write_0600_atomic;
use routectl_router::{CURRENT_CONFIG_VERSION, Config, Router};
use routectl_testkit::ScopedEnv;
use serde::Serialize;
use serde_json::Value;
use tower::ServiceExt;

use super::super::test_hooks::StatusTestHooks;
use super::super::{DaemonMeta, StatusState, status_router};
use super::fixture::{populated_attention, populated_attention_doctor_unavailable};
use crate::commands::doctor::attention::{
    AttentionKind, ItemState, Severity, VerdictSeverity, ViewTarget,
};
use crate::server::AppState;

/// Keeps a scoped config home alive for one test.
struct Home {
    _xdg: ScopedEnv,
    _dir: tempfile::TempDir,
    /// The credential store the doctor's auth section reads.
    creds: std::path::PathBuf,
}

impl Home {
    /// Make the credential store unparseable, which the doctor fails.
    fn break_store(&self) {
        write_0600_atomic(&self.creds, b"not json").expect("write a malformed credential store");
    }

    /// Remove the credential store, which the doctor passes on a config
    /// naming no credential.
    fn repair_store(&self) {
        std::fs::remove_file(&self.creds).expect("remove the credential store");
    }
}

/// A daemon with an on-disk config and a malformed credential store under a
/// scoped config home, so its doctor report builds without reading the
/// operator's own store and fails one finding. Returns the state, the gather
/// count and the home.
fn doctor_state() -> (Arc<StatusState>, Arc<AtomicUsize>, Home) {
    let dir = tempfile::tempdir().expect("tempdir");
    let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {CURRENT_CONFIG_VERSION}\n"),
    )
    .expect("write config");
    let creds = dir.path().join("routectl").join("credentials.json");
    std::fs::create_dir_all(creds.parent().expect("parent")).expect("mkdir");
    let router = Router::new(Arc::new(Config::default()));
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let hooks = StatusTestHooks::default();
    let gathers = Arc::clone(&hooks.doctor_gathers);
    let mut status = StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test())
        .with_test_hooks(hooks);
    status.usage_db_path = dir.path().join("absent-usage.db");
    let home = Home {
        _xdg: xdg,
        _dir: dir,
        creds,
    };
    home.break_store();
    (Arc::new(status), gathers, home)
}

async fn get(state: &Arc<StatusState>, uri: &str) -> Value {
    let resp = status_router()
        .with_state(Arc::clone(state))
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).expect("a JSON body")
}

/// The envelope without its read time, which differs between two reads.
fn without_as_of(mut envelope: Value) -> Value {
    assert!(envelope["as_of"].is_string(), "{envelope}");
    envelope
        .as_object_mut()
        .expect("an envelope object")
        .remove("as_of");
    envelope
}

/// One daemon state read through `panels.attention` on `/status` and then
/// through `/status/attention` serializes the same v1 payload, doctor
/// failures included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_aggregate_member_serializes_the_standalone_payload() {
    // Arrange
    let (state, _gathers, _home) = doctor_state();

    // Act
    let aggregate = get(&state, "/status").await;
    let standalone = get(&state, "/status/attention").await;

    // Assert
    let member = without_as_of(aggregate["panels"]["attention"].clone());
    let route = without_as_of(standalone);
    assert_eq!(member["schema_version"], 1);
    assert_eq!(member["data"]["coverage"]["doctor"], "current");
    let has_doctor_item = member["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .any(|item| item["kind"] == "doctor_failure");
    assert!(
        has_doctor_item,
        "control: the shared report reached the list: {member}"
    );
    assert_eq!(member, route);
}

/// A `/status` read runs the no-network doctor gather once, shared by the
/// doctor and attention panels; the standalone attention route runs its own
/// (control: the counter sees a gather the aggregate did not share).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn one_aggregate_read_runs_one_doctor_gather() {
    // Arrange
    let (state, gathers, _home) = doctor_state();

    // Act
    let aggregate = get(&state, "/status").await;
    let after_aggregate = gathers.load(Ordering::SeqCst);
    let _ = get(&state, "/status/attention").await;
    let after_standalone = gathers.load(Ordering::SeqCst);

    // Assert
    assert_eq!(aggregate["panels"]["doctor"]["unavailable"], Value::Null);
    assert_eq!(
        aggregate["panels"]["attention"]["data"]["coverage"]["doctor"],
        "current"
    );
    assert_eq!(after_aggregate, 1, "one gather per aggregate read");
    assert_eq!(after_standalone, 2, "control: the standalone route gathers");
}

/// `state`, `since_ms` and `recovered_at_ms` of each doctor item in an
/// attention payload, by key.
fn doctor_items(attention: &Value) -> BTreeMap<String, (Value, Value, Value)> {
    attention["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items: {attention}"))
        .iter()
        .filter(|item| item["kind"] == "doctor_failure")
        .map(|item| {
            (
                item["key"].as_str().expect("key").to_string(),
                (
                    item["state"].clone(),
                    item["since_ms"].clone(),
                    item["recovered_at_ms"].clone(),
                ),
            )
        })
        .collect()
}

/// The attention panel of a read of `uri`.
async fn attention_of(state: &Arc<StatusState>, uri: &'static str) -> Value {
    let body = get(state, uri).await;
    if uri == "/status" {
        body["panels"]["attention"].clone()
    } else {
        body
    }
}

/// Which way the doctor verdict changes between the two reads.
#[derive(Debug, Clone, Copy)]
enum Change {
    /// The credential store goes from broken to repaired.
    Repair,
    /// The credential store goes from fine to broken.
    Break,
}

impl Change {
    fn before(self, home: &Home) {
        if matches!(self, Self::Break) {
            home.repair_store();
        }
    }

    fn apply(self, home: &Home) {
        match self {
            Self::Repair => home.repair_store(),
            Self::Break => home.break_store(),
        }
    }

    /// Put the credential store back the way it was before the change.
    fn undo(self, home: &Home) {
        match self {
            Self::Repair => home.break_store(),
            Self::Break => home.repair_store(),
        }
    }

    /// The doctor item's state once the change is seen.
    const fn seen(self) -> &'static str {
        match self {
            Self::Repair => "recovered",
            Self::Break => "active",
        }
    }
}

/// Whether a read-only reply's doctor items are `recorded`, the items the
/// applied read listed: the same keys in the same states, each date that
/// read's or none (a date after the reply's own instant is never shown).
fn lists_as_recorded(
    shown: &BTreeMap<String, (Value, Value, Value)>,
    recorded: &BTreeMap<String, (Value, Value, Value)>,
) -> bool {
    shown.len() == recorded.len()
        && shown.iter().all(|(key, (state, since, recovered))| {
            recorded
                .get(key)
                .is_some_and(|(r_state, r_since, r_recovered)| {
                    state == r_state
                        && (since == r_since || since.is_null())
                        && (recovered == r_recovered || recovered.is_null())
                })
        })
}

/// `(doctor_fail, recovered)` of the doctor items in `items`.
fn doctor_tally(items: &BTreeMap<String, (Value, Value, Value)>) -> (u64, u64) {
    let of = |state: &str| items.values().filter(|(s, _, _)| s == state).count() as u64;
    (of("active"), of("recovered"))
}

/// How the two reads overlap. In both, the stale read observes the doctor
/// before the change and reaches the memory after the fresh read has.
#[derive(Debug, Clone, Copy)]
enum Overlap {
    /// The stale read gathers first; the fresh read starts, gathers and
    /// finishes while the stale one waits to sample.
    StaleGathersFirst,
    /// The fresh read starts first but stalls before its gather; the stale
    /// read starts later, gathers, and waits to sample while the fresh one
    /// gathers and finishes.
    FreshStallsBeforeGather,
    /// The stale read has built its report and stalls inside its gather,
    /// before the gather is marked ended; the fresh read gathers and finishes
    /// within that interval.
    ConcurrentGathers,
}

/// The attention panels of the stale and the fresh read of `uri`, driven
/// through `overlap` with `change` landing between the two doctor gathers.
async fn stale_and_fresh(
    state: &Arc<StatusState>,
    home: &Home,
    uri: &'static str,
    change: Change,
    overlap: Overlap,
) -> (Value, Value) {
    let hooks = &state.test_hooks;
    let spawn_read = || {
        let state = Arc::clone(state);
        tokio::spawn(async move { attention_of(&state, uri).await })
    };
    match overlap {
        Overlap::StaleGathersFirst => {
            hooks.hold_before_sample.arm();
            let stale = spawn_read();
            hooks.hold_before_sample.arrived().await;
            change.apply(home);
            let fresh = attention_of(state, uri).await;
            hooks.hold_before_sample.release();
            (stale.await.expect("the stale read finishes"), fresh)
        }
        Overlap::FreshStallsBeforeGather => {
            hooks.hold_before_gather.arm();
            let fresh = spawn_read();
            hooks.hold_before_gather.arrived().await;
            hooks.hold_before_sample.arm();
            let stale = spawn_read();
            hooks.hold_before_sample.arrived().await;
            change.apply(home);
            hooks.hold_before_gather.release();
            let fresh = fresh.await.expect("the fresh read finishes");
            hooks.hold_before_sample.release();
            (stale.await.expect("the stale read finishes"), fresh)
        }
        Overlap::ConcurrentGathers => {
            hooks.hold_in_gather.arm();
            let stale = spawn_read();
            hooks.hold_in_gather.arrived().await;
            change.apply(home);
            let fresh = attention_of(state, uri).await;
            hooks.hold_in_gather.release();
            (stale.await.expect("the stale read finishes"), fresh)
        }
    }
}

/// A read whose doctor gather observed the doctor before a change reaches the
/// memory only after a read that observed the change. Its gather overlapped
/// the applied one, so its result is read-only: it lists the doctor item as
/// the fresh read recorded it, never its own older observation (an older
/// failure does not undo the fresh recovery, an older pass does not hide
/// the fresh failure), and its counts match what it lists. The next read
/// shows exactly what the fresh read did: state, first sighting and
/// recovery time stand. Both the aggregate and the standalone route,
/// whichever read started first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_read_with_an_older_doctor_gather_cannot_reverse_a_doctor_item() {
    let mut failures = Vec::new();
    for uri in ["/status", "/status/attention"] {
        for change in [Change::Repair, Change::Break] {
            for overlap in [
                Overlap::StaleGathersFirst,
                Overlap::FreshStallsBeforeGather,
                Overlap::ConcurrentGathers,
            ] {
                // Arrange
                let case = format!("{uri} {change:?} {overlap:?}");
                let (state, _gathers, home) = doctor_state();
                change.before(&home);
                let first = attention_of(&state, uri).await;

                // Act
                let (stale, fresh) = stale_and_fresh(&state, &home, uri, change, overlap).await;
                let next = attention_of(&state, uri).await;

                // Assert
                let fresh_items = doctor_items(&fresh);
                assert!(
                    !fresh_items.is_empty()
                        && fresh_items
                            .values()
                            .all(|(seen, _, _)| seen == change.seen()),
                    "premise {case}: the fresh read saw the change: first {first} fresh {fresh}"
                );
                let stale_items = doctor_items(&stale);
                let stale_counts = &stale["data"]["counts"];
                let (doctor_fail, recovered) = doctor_tally(&fresh_items);
                if !lists_as_recorded(&stale_items, &fresh_items)
                    || stale_counts["doctor_fail"] != doctor_fail
                    || stale_counts["recovered"] != recovered
                {
                    failures.push(format!(
                        "{case}: stale reply {stale_items:?} counts {stale_counts}, \
                         expected the fresh read's {fresh_items:?}"
                    ));
                }
                let next_items = doctor_items(&next);
                if next_items != fresh_items {
                    failures.push(format!(
                        "{case}: next read {next_items:?}, fresh {fresh_items:?}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A read whose doctor report is complete is ordered from that moment, not
/// from when the rest of its panel work ends. Read A builds its report while
/// the doctor fails and stalls before its remaining panel work; the store is
/// repaired; read B, on the other route, gathers the repair and waits before
/// it samples; A finishes; B then finishes. B's gather began after A's report
/// was complete, so B's result applies: its reply shows the recovery, dated,
/// and the next read keeps that date. Each route as A.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_gather_that_begins_after_a_completed_report_applies_after_that_read() {
    let pairs: [(&'static str, &'static str); 2] = [
        ("/status", "/status/attention"),
        ("/status/attention", "/status"),
    ];
    for (a_uri, b_uri) in pairs {
        // Arrange
        let case = format!("A {a_uri}, B {b_uri}");
        let (state, _gathers, home) = doctor_state();
        let hooks = &state.test_hooks;
        let first = attention_of(&state, b_uri).await;
        let spawn_read = |uri: &'static str| {
            let state = Arc::clone(&state);
            tokio::spawn(async move { attention_of(&state, uri).await })
        };

        // Act
        hooks.hold_after_gather.arm();
        let a = spawn_read(a_uri);
        hooks.hold_after_gather.arrived().await;
        home.repair_store();
        hooks.hold_before_sample.arm();
        let b = spawn_read(b_uri);
        hooks.hold_before_sample.arrived().await;
        hooks.hold_after_gather.release();
        let a = a.await.expect("A finishes");
        hooks.hold_before_sample.release();
        let b = b.await.expect("B finishes");
        let next = attention_of(&state, b_uri).await;

        // Assert
        let failing = doctor_items(&first);
        assert!(
            !failing.is_empty() && failing.values().all(|(seen, _, _)| seen == "active"),
            "premise {case}: {first}"
        );
        assert_eq!(
            doctor_items(&a),
            failing,
            "premise {case}: A saw the failure"
        );
        let b_items = doctor_items(&b);
        assert!(
            !b_items.is_empty()
                && b_items
                    .values()
                    .all(|(seen, _, recovered)| seen == "recovered" && recovered.is_i64()),
            "{case}: B's result applies: {b}"
        );
        assert_eq!(doctor_items(&next), b_items, "{case}: next read {next}");
    }
}

/// A gather that began while an applied read was still inside its own
/// gather is read-only, even when it observed a change and reaches the memory
/// last. Read A has built its report and stalls inside its gather, before the
/// gather is marked ended; the change lands; read B gathers it and waits
/// before it samples; A finishes and applies; B then finishes. B's reply
/// lists the doctor items as A recorded them, so the repair B saw does not
/// hide A's failure; a failure B saw that A recorded nothing for is listed
/// from B, undated. B records nothing, so once the change is undone the next
/// read shows exactly what A did. Both routes, both directions of change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_gather_that_began_inside_an_applied_gather_is_read_only() {
    let mut failures = Vec::new();
    for uri in ["/status", "/status/attention"] {
        for change in [Change::Repair, Change::Break] {
            // Arrange
            let case = format!("{uri} {change:?}");
            let (state, _gathers, home) = doctor_state();
            let hooks = &state.test_hooks;
            change.before(&home);
            let first = attention_of(&state, uri).await;
            let spawn_read = || {
                let state = Arc::clone(&state);
                tokio::spawn(async move { attention_of(&state, uri).await })
            };

            // Act
            hooks.hold_in_gather.arm();
            let a = spawn_read();
            hooks.hold_in_gather.arrived().await;
            change.apply(&home);
            hooks.hold_before_sample.arm();
            let b = spawn_read();
            hooks.hold_before_sample.arrived().await;
            hooks.hold_in_gather.release();
            let a = a.await.expect("A finishes");
            hooks.hold_before_sample.release();
            let b = b.await.expect("B finishes");
            change.undo(&home);
            let next = attention_of(&state, uri).await;

            // Assert
            let a_items = doctor_items(&a);
            assert_eq!(
                a_items,
                doctor_items(&first),
                "premise {case}: A saw the doctor before the change: first {first} A {a}"
            );
            let b_items = doctor_items(&b);
            let b_counts = &b["data"]["counts"];
            let expected = match change {
                Change::Repair => a_items.clone(),
                Change::Break => b_items
                    .keys()
                    .map(|key| {
                        (
                            key.clone(),
                            (Value::from("active"), Value::Null, Value::Null),
                        )
                    })
                    .collect(),
            };
            assert!(
                !expected.is_empty(),
                "premise {case}: one doctor item: A {a} B {b}"
            );
            let (doctor_fail, recovered) = doctor_tally(&expected);
            if b["data"]["coverage"]["doctor"] != "current"
                || !lists_as_recorded(&b_items, &expected)
                || b_counts["doctor_fail"] != doctor_fail
                || b_counts["recovered"] != recovered
            {
                failures.push(format!(
                    "{case}: B reply {b_items:?} counts {b_counts}, expected A's {a_items:?}"
                ));
            }
            let next_items = doctor_items(&next);
            if next_items != a_items {
                failures.push(format!("{case}: next read {next_items:?}, A {a_items:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Every variant of an enum, guarded by an exhaustive match so an added
/// variant fails to compile here until its token is pinned below.
fn severities() -> [Severity; 2] {
    let all = [Severity::Degraded, Severity::Broken];
    for value in all {
        match value {
            Severity::Degraded | Severity::Broken => {}
        }
    }
    all
}

fn verdict_severities() -> [VerdictSeverity; 3] {
    let all = [
        VerdictSeverity::Ok,
        VerdictSeverity::Degraded,
        VerdictSeverity::Broken,
    ];
    for value in all {
        match value {
            VerdictSeverity::Ok | VerdictSeverity::Degraded | VerdictSeverity::Broken => {}
        }
    }
    all
}

fn item_states() -> [ItemState; 2] {
    let all = [ItemState::Active, ItemState::Recovered];
    for value in all {
        match value {
            ItemState::Active | ItemState::Recovered => {}
        }
    }
    all
}

fn view_targets() -> [ViewTarget; 4] {
    let all = [
        ViewTarget::Accounts,
        ViewTarget::Models,
        ViewTarget::Traffic,
        ViewTarget::Doctor,
    ];
    for value in all {
        match value {
            ViewTarget::Accounts
            | ViewTarget::Models
            | ViewTarget::Traffic
            | ViewTarget::Doctor => {}
        }
    }
    all
}

/// The tokens `values` serialize to, each checked against its `as_str`.
fn tokens<T: Serialize + Copy>(values: &[T], as_str: fn(T) -> &'static str) -> Vec<String> {
    values
        .iter()
        .map(|value| {
            let wire = serde_json::to_value(value).expect("a token serializes");
            assert_eq!(
                wire,
                Value::from(as_str(*value)),
                "wire token equals as_str"
            );
            as_str(*value).to_string()
        })
        .collect()
}

fn pinned(tokens: &[&str]) -> Vec<String> {
    tokens.iter().map(|token| (*token).to_string()).collect()
}

/// The closed kind, severity, state and target sets are pinned: each token is
/// its enum's `as_str` and the serialized form, and a removed or renamed
/// token changes a pinned list, which is a schema bump. An added kind is
/// additive; add it here without one.
#[test]
fn the_closed_token_sets_are_welded_to_their_enums() {
    assert_eq!(
        tokens(&AttentionKind::ALL, AttentionKind::as_str),
        pinned(&[
            "pool_empty",
            "provider_failing",
            "route_circuit_open",
            "request_limit_reached",
            "model_not_loaded",
            "account_unusable",
            "account_parked",
            "account_refresh_failing",
            "driver_stopped",
            "account_near_limit",
            "account_overage",
            "usage_poll_failing",
            "records_dropped",
            "doctor_failure",
        ])
    );
    assert_eq!(
        tokens(&severities(), Severity::as_str),
        pinned(&["degraded", "broken"])
    );
    assert_eq!(
        tokens(&verdict_severities(), VerdictSeverity::as_str),
        pinned(&["ok", "degraded", "broken"])
    );
    assert_eq!(
        tokens(&item_states(), ItemState::as_str),
        pinned(&["active", "recovered"])
    );
    assert_eq!(
        tokens(&view_targets(), ViewTarget::as_str),
        pinned(&["accounts", "models", "traffic", "doctor"])
    );
}

fn token_set(values: Vec<String>) -> BTreeSet<String> {
    values.into_iter().collect()
}

/// Every token the populated payloads carry is in its closed set.
#[test]
fn the_populated_payloads_carry_only_closed_tokens() {
    let kinds = token_set(tokens(&AttentionKind::ALL, AttentionKind::as_str));
    let severity = token_set(tokens(&severities(), Severity::as_str));
    let verdict = token_set(tokens(&verdict_severities(), VerdictSeverity::as_str));
    let states = token_set(tokens(&item_states(), ItemState::as_str));
    let targets = token_set(tokens(&view_targets(), ViewTarget::as_str));
    let coverage = token_set(pinned(&["current", "unavailable"]));
    let text = |value: &Value| value.as_str().unwrap_or("<not a string>").to_string();

    for payload in [
        populated_attention(),
        populated_attention_doctor_unavailable(),
    ] {
        let data = &payload["data"];
        assert!(
            verdict.contains(&text(&data["verdict"]["severity"])),
            "{data}"
        );
        assert!(
            targets.contains(&text(&data["verdict"]["target"])),
            "{data}"
        );
        assert!(
            coverage.contains(&text(&data["coverage"]["doctor"])),
            "{data}"
        );
        for item in data["items"].as_array().expect("items") {
            assert!(kinds.contains(&text(&item["kind"])), "{item}");
            assert!(severity.contains(&text(&item["severity"])), "{item}");
            assert!(states.contains(&text(&item["state"])), "{item}");
            assert!(targets.contains(&text(&item["target"])), "{item}");
        }
    }
}

fn items_where(payload: &Value, state: &str, severity: &str) -> Vec<String> {
    payload["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["state"] == state && item["severity"] == severity)
        .map(|item| item["key"].as_str().expect("key").to_string())
        .collect()
}

/// The populated fixture has an active broken item, several active degraded
/// ones, a recovered one and current doctor coverage; its doctor-unavailable
/// twin says so and still holds the earlier doctor failure as active.
#[test]
fn the_fixtures_carry_every_item_state_and_both_doctor_coverages() {
    let current = populated_attention();
    let unavailable = populated_attention_doctor_unavailable();

    assert_eq!(
        items_where(&current, "active", "broken"),
        ["pool_empty:seats"]
    );
    assert!(
        items_where(&current, "active", "degraded").len() > 1,
        "{current}"
    );
    assert_eq!(
        items_where(&current, "recovered", "broken"),
        ["pool_empty:backup"]
    );
    assert!(
        items_where(&current, "active", "degraded")
            .contains(&"account_overage:#anthropic".to_string()),
        "{current}"
    );
    assert_eq!(current["data"]["coverage"]["doctor"], "current");
    assert_eq!(current["data"]["verdict"]["severity"], "broken");
    assert_eq!(unavailable["data"]["coverage"]["doctor"], "unavailable");
    assert!(
        items_where(&unavailable, "active", "degraded")
            .contains(&"doctor_failure:config/schema".to_string()),
        "{unavailable}"
    );
}

/// The populated payload carries a `provider_failing` item whose `targets`
/// lists its routes' state keys sorted, at schema 1; an item naming one
/// route carries `targets` null (control: the key serializes on every item).
#[test]
fn a_provider_fold_serializes_its_kind_and_targets_at_schema_one() {
    let payload = populated_attention();
    let items = payload["data"]["items"].as_array().expect("items");

    let fold = items
        .iter()
        .find(|item| item["kind"] == "provider_failing")
        .unwrap_or_else(|| panic!("no provider fold: {payload}"));
    let route = items
        .iter()
        .find(|item| item["key"] == "route_circuit_open:glm")
        .unwrap_or_else(|| panic!("no route item: {payload}"));

    assert_eq!(payload["schema_version"], 1);
    assert_eq!(fold["key"], "provider_failing:compat/http_5xx");
    assert_eq!(fold["targets"], serde_json::json!(["glm-air", "glm-flash"]));
    assert_eq!(fold["target"], "models");
    assert_eq!(route["key"], "route_circuit_open:glm");
    assert!(route.as_object().expect("an item").contains_key("targets"));
    assert_eq!(route["targets"], Value::Null);
}
