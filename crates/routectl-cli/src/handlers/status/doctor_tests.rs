/// The NO-CONFIG doctor branch still emits the fidelity line.
///
/// A daemon serving without an on-disk config path has no doctor report to
/// build, but it has a live router -- and the observability floor is about the
/// router. Staying silent here would mean a config-less daemon satisfied the
/// floor only through `/status/health`, a narrower contract than this surface
/// documents.
///
/// The budget rows are legitimately empty (the caps come from config and there
/// is none), which is why the line is emitted with unavailable budget data
/// rather than withheld: every OTHER field on it comes from state this branch
/// has in full.
///
/// Mutation check: drop the `log_field_verdict_snapshot` call from the `None`
/// arm -> red here.
#[test]
fn the_no_config_branch_still_emits_the_fidelity_snapshot() {
    let router = Arc::new(ArcSwap::from_pointee(Router::new(Arc::new(
        Config::default(),
    ))));
    let app = AppState::for_test(router);
    // No config path: the branch under test.
    let state = Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()));

    // `capture_events` takes a synchronous closure, so the build is driven on a
    // current-thread runtime inside it. A bare futures executor is not a
    // substitute: the builder arms tokio machinery.
    let mut panel = None;
    let events = routectl_testkit::capture_events(|| {
        panel = Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a current-thread runtime")
                .block_on(build(&state)),
        );
    });
    let panel = panel.expect("the build ran");

    assert!(
        panel.unavailable.is_some(),
        "premise: this IS the no-config branch, so the panel is unavailable",
    );
    assert!(
        events
            .iter()
            .any(|e| e.message
                == crate::handlers::status::field_verdict_log::FIDELITY_SNAPSHOT_MESSAGE),
        "and the fidelity line is still emitted: the floor is about the router, \
             which this branch has in full",
    );
}

use super::*;
use crate::commands::doctor::GatherSources;
use crate::handlers::status::DaemonMeta;
use crate::handlers::status::learned_seed::{self, served_fixture_config};
use crate::server::AppState;
use crate::server::reload_failure::ReloadFailure;
use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use routectl_router::MatrixAvailability;
use routectl_router::runtime_state::{CircuitPhase, ProviderGateStatus};
use routectl_router::{Config, Router};
use serde_json::Value;
use tower::ServiceExt;

fn state_with_config(config_path: Option<PathBuf>) -> Arc<StatusState> {
    let router = Router::new(Arc::new(Config::default()));
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    Arc::new(StatusState::from_app(
        &app,
        config_path,
        DaemonMeta::for_test(),
    ))
}

fn sample_target(last_outcome: Option<LastOutcome>) -> RouteTargetStatus {
    RouteTargetStatus {
        state_key: "opus#seat-a".into(),
        nickname: "opus".into(),
        provider_name: "anthropic".into(),
        upstream: "claude-opus-wire".into(),
        seat_label: Some("seat-a".into()),
        learned_lane: None,
        account: Some("anthropic#seat-a".into()),
        login_label: Some("seat-a".into()),
        gate: ProviderGateStatus {
            reason: None,
            rpm_available: Some(12.0),
            circuit: CircuitPhase::Closed,
            half_open_probe_in_flight: false,
            circuit_open_elapsed: None,
            first_opened_elapsed: None,
            last_outcome,
            last_outcome_elapsed: None,
            credential_park: None,
            credential_unusable: None,
        },
    }
}

#[test]
fn reachability_token_maps_the_three_states() {
    assert_eq!(reachability_token(Some(LastOutcome::Ok)), "reachable");
    assert_eq!(reachability_token(None), "unknown");
    assert_eq!(reachability_token(Some(LastOutcome::Http5xx)), "degraded");
    assert_eq!(
        reachability_token(Some(LastOutcome::RateLimited)),
        "degraded"
    );
    assert_eq!(
        reachability_token(Some(LastOutcome::CircuitOpen)),
        "degraded"
    );
}

#[test]
fn map_reachability_derives_from_last_outcome_not_a_dial() {
    let mapped = map_reachability(sample_target(Some(LastOutcome::Http5xx)));
    assert_eq!(mapped.state_key, "opus#seat-a");
    assert_eq!(mapped.reachability, "degraded");
}

/// Wire-shape golden: reachability serializes under its stable key with the
/// unknown state for a never-seen (no settled outcome) target.
#[test]
fn reachability_serializes_unknown_for_never_seen_target() {
    let value = serde_json::to_value(map_reachability(sample_target(None))).unwrap();
    assert_eq!(value["state_key"], Value::from("opus#seat-a"));
    assert_eq!(value["reachability"], Value::from("unknown"));
}

/// The production source must never CALL the probe dial: the panel is a
/// strictly no-network surface. Scans for the call-shaped forms so a
/// doc-comment mention of the names does not trip the guard.
#[test]
fn production_source_never_calls_the_probe_dial() {
    let production = include_str!("doctor.rs");
    assert!(
        !production.contains(concat!("gather_probe", "_results(")),
        "doctor panel must not call the probe gather"
    );
    assert!(
        !production.contains(concat!("section", "_probe(")),
        "doctor panel must not render the probe section"
    );
}

/// `build_panel_data` wires the shared field-verdict snapshot log into
/// the doctor build path -- the log's own behavior is pinned by
/// `field_verdict_log`'s tests; this pins only that the doctor build
/// actually calls it. Exercised directly rather than through
/// `build_from_path`: that entry point always runs its build inside
/// `guard_panel`'s `spawn_blocking`, a thread `capture_events` cannot see.
#[tokio::test]
async fn build_panel_data_emits_the_field_verdict_snapshot_log() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();
    let state = state_with_config(Some(config_path.clone()));
    let view = state.router.view();
    let ctx = gather_context_no_network(&config_path, GatherSources::Disk, &[]).await;
    let report = build_report_no_network(&ctx);

    let events = routectl_testkit::capture_events(|| {
        build_panel_data(
            report,
            &view,
            false,
            state.usage_health.capability_writes(),
            LedgerInputs {
                health: state.usage_health.ledger_health(),
                observation: None,
            },
            FidelityEmission::always(),
            &FidelityGate::default(),
        );
    });

    assert!(
        events
            .iter()
            .any(|e| e.message == "envelope field verdict snapshot"),
        "doctor panel build must emit the field verdict snapshot log"
    );
}

#[test]
fn no_config_path_yields_unavailable_panel() {
    let panel = Panel::<DoctorPanel>::unavailable(DOCTOR_SCHEMA_VERSION, codes::NO_CONFIG_PATH);
    assert_eq!(panel.schema_version, 34);
    assert_eq!(panel.unavailable.as_deref(), Some("no_config_path"));
    assert!(panel.data.is_none());
}

/// Whether `src` defines `DOCTOR_SCHEMA_VERSION` as the doctor report's own
/// constant rather than as a number of its own.
fn defines_panel_version_from_the_report_constant(src: &str) -> bool {
    let production = crate::handlers::status::production_source::production_source(src);
    let needle = concat!("pub const DOCTOR_SCHEMA_VERSION", ": u32 = ");
    let Some(at) = production.find(needle) else {
        return false;
    };
    let rhs = production[at + needle.len()..]
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    rhs == "SCHEMA_VERSION"
}

/// The panel version has ONE source: the doctor report's `SCHEMA_VERSION`.
/// A second literal here could drift from the report it embeds, and the
/// unavailable paths carry this constant while the success path carries the
/// report's, so drift would make one panel speak two versions.
///
/// Mutation check: define the constant as `25` -> red here.
#[test]
fn panel_schema_version_is_defined_from_the_report_constant() {
    assert!(
        defines_panel_version_from_the_report_constant(include_str!("doctor.rs")),
        "DOCTOR_SCHEMA_VERSION must be defined as commands::doctor::SCHEMA_VERSION"
    );
    // Positive control: the scanner rejects a literal definition.
    let literal = concat!("pub const DOCTOR_SCHEMA_VERSION", ": u32 = 25;\n");
    assert!(!defines_panel_version_from_the_report_constant(literal));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handler_returns_report_with_no_probe_section() {
    // A config with an unknown field carrying a secret-shaped value: the
    // typed load fails, and the gather redacts the loader error before it
    // reaches any finding. The report still builds (schema 3, no probe).
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {}\nbogus_field = \"literal:sk-live-LEAKED\"\n",
            routectl_router::CURRENT_CONFIG_VERSION
        ),
    )
    .unwrap();

    let state = state_with_config(Some(config_path));
    let app = super::super::status_router().with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(json["schema_version"], 34);
    assert!(json["unavailable"].is_null());
    let as_of = json["as_of"].as_str().expect("as_of present");
    assert!(
        time::OffsetDateTime::parse(as_of, &time::format_description::well_known::Rfc3339).is_ok()
    );

    assert_eq!(json["data"]["report"]["schema_version"], 34);
    let findings = json["data"]["report"]["findings"].as_array().unwrap();
    assert!(
        !findings.is_empty(),
        "no-network sections still produce findings"
    );
    for finding in findings {
        assert_ne!(
            finding["section"], "probe",
            "no probe section may appear on a no-network panel"
        );
    }
    // A default router resolves no targets, so reachability is empty --
    // derived, never a dial.
    assert!(json["data"]["reachability"].is_array());

    // REDACTION: the raw loader error is already redacted inside
    // the gather, so no path / scheme value / secret reaches the payload.
    let text = serde_json::to_string(&json).unwrap();
    for forbidden in ["LEAKED", "literal:", "env://", "file://", "config.toml"] {
        assert!(
            !text.contains(forbidden),
            "doctor payload leaked `{forbidden}`: {text}"
        );
    }
}

/// The `/status/doctor` panel embeds the no-network doctor report, so the
/// leftover catalog files line reaches the JSON surface exactly as on the CLI:
/// a Pass finding naming the file, never a freshness section.
///
/// Mutation check: drop the leftover finding from `section_config` -> red
/// here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn doctor_panel_names_leftover_catalog_files_and_no_freshness_rows() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_dir = dir.path().join("routectl");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("catalog_state.json"), b"{}").unwrap();
    let config_path = cfg_dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();

    let state = state_with_config(Some(config_path));
    let app = super::super::status_router().with_state(state);
    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    let findings = json["data"]["report"]["findings"]
        .as_array()
        .expect("findings array");
    let leftover = findings
        .iter()
        .find(|f| f["name"] == "leftover catalog files")
        .unwrap_or_else(|| panic!("the leftover line must reach the panel: {json}"));
    assert_eq!(leftover["section"], "config");
    assert_eq!(leftover["status"], "Pass");
    assert!(
        leftover["detail"]
            .as_str()
            .is_some_and(|d| d.contains("catalog_state.json")),
        "{leftover}"
    );
    assert!(
        findings.iter().all(|f| f["section"] != "freshness"),
        "the freshness section is gone: {json}"
    );
}

/// The `/status/doctor` payload carries the three capability-write counters,
/// read from the daemon's own writer counters on every build. A refused write
/// on the shared handle moves exactly the counter its refusal class names, in
/// the rendered panel.
///
/// Mutation check: read `capability_events_dropped_full` from any other
/// counter in `UsageHealthView::capability_writes` -> red here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forced_capability_drop_increments_the_rendered_counter() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();
    // A one-slot channel nobody drains: the first write fills it and the
    // second is refused as FULL.
    let (tx, _rx) = tokio::sync::mpsc::channel::<routectl_usage::WriterMessage>(1);
    let counters = Arc::new(routectl_usage::UsageCounters::default());
    let usage = routectl_usage::handle_over_channel_with(tx, Arc::clone(&counters));
    let router = Arc::new(ArcSwap::from_pointee(Router::new(Arc::new(
        Config::default(),
    ))));
    let app = AppState::for_test_with_usage(router, usage.clone());
    let state = Arc::new(StatusState::from_app(
        &app,
        Some(config_path),
        DaemonMeta::for_test(),
    ));

    let writes = |json: &Value| json["data"]["capability_writes"].clone();
    let before = writes(&doctor_json(&state).await);
    assert_eq!(
        before,
        serde_json::json!({
            "capability_events_dropped_full": 0,
            "write_errors": 0,
            "capability_writer_unavailable": 0,
        }),
        "control: nothing refused yet"
    );

    let event = routectl_usage::CapabilityEvent::tombstone(1_000, 1, 0);
    usage.try_send_capability_event_in_generation(event.clone(), 1);
    usage.try_send_capability_event_in_generation(event, 1);
    assert_eq!(counters.capability_events_dropped_full(), 1, "premise");

    let after = writes(&doctor_json(&state).await);
    assert_eq!(after["capability_events_dropped_full"], 1);
    assert_eq!(after["write_errors"], 0);
    assert_eq!(after["capability_writer_unavailable"], 0);
}

/// Build a doctor-panel state over `usage` with a minimal on-disk config, and
/// the usage ledger at `db_path`.
fn doctor_state_over(
    usage: routectl_usage::UsageHandle,
    dir: &std::path::Path,
    db_path: PathBuf,
) -> Arc<StatusState> {
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();
    let router = Arc::new(ArcSwap::from_pointee(Router::new(Arc::new(
        Config::default(),
    ))));
    let app = AppState::for_test_with_usage(router, usage);
    let mut status = StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test());
    status.usage_db_path = db_path;
    Arc::new(status)
}

/// The doctor panel reports the two request-row drop causes apart, read from
/// the live counters on every build: a full channel moves only
/// `dropped_full`, a closed channel only `dropped_closed`.
///
/// Mutation check: read `dropped_full` into `dropped_closed` in
/// `UsageHealthView::ledger_health` -> red on the closed case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ledger_health_reports_full_and_closed_drops_apart() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("absent-usage.db");
    let health = |json: &Value| json["data"]["ledger_health"].clone();

    // A one-slot channel nobody drains: the second row is refused as FULL.
    let (tx, _rx) = tokio::sync::mpsc::channel::<routectl_usage::WriterMessage>(1);
    let full = routectl_usage::handle_over_channel_with(
        tx,
        Arc::new(routectl_usage::UsageCounters::default()),
    );
    let state = doctor_state_over(full.clone(), dir.path(), absent.clone());
    assert_eq!(
        health(&doctor_json(&state).await),
        serde_json::json!({ "dropped_full": 0, "dropped_closed": 0, "write_errors": 0 }),
        "control: nothing refused yet"
    );
    full.try_send(routectl_usage::UsageRecord::default());
    full.try_send(routectl_usage::UsageRecord::default());
    assert_eq!(
        health(&doctor_json(&state).await),
        serde_json::json!({ "dropped_full": 1, "dropped_closed": 0, "write_errors": 0 }),
    );

    let closed = routectl_usage::handle_with_closed_channel();
    let state = doctor_state_over(closed.clone(), dir.path(), absent);
    closed.try_send(routectl_usage::UsageRecord::default());
    assert_eq!(
        health(&doctor_json(&state).await),
        serde_json::json!({ "dropped_full": 0, "dropped_closed": 1, "write_errors": 0 }),
    );
}

/// The doctor panel carries today's observation block from the ledger (the
/// walk counts included, a pre-v20 row adding nothing), and a gap row recorded
/// today marks it incomplete. An unreadable ledger leaves the
/// block `null` while the rest of the panel stands.
///
/// Mutation check: build the panel with `observation: None` -> red on the
/// seeded ledger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_panel_carries_todays_observation_and_marks_a_gap_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("usage.db");
    let now = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
    {
        let db = routectl_usage::open(&db_path).expect("open ledger");
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, stream, outcome, latency_ms, tool_count, \
                 msg_count, attempt_count, fallback_count, wire_losses, field_repairs, \
                 request_caused_failures, excluded_endpoint, excluded_model, \
                 excluded_target, excluded_probe_run) \
                 VALUES (?1, ?1, 'r', 'openai', 'm', 'a', 0, 'ok', 5, 0, 0, 1, 0, 2, 3, \
                 5, 7, 11, 13, 17)",
                [now],
            )
            .expect("seed row");
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, stream, outcome, latency_ms, tool_count, \
                 msg_count, attempt_count, fallback_count) \
                 VALUES (?1, ?1, 'pre-walk', 'openai', 'm', 'a', 0, 'ok', 5, 0, 0, 1, 0)",
                [now],
            )
            .expect("seed pre-walk row");
        db.conn()
            .execute(
                "INSERT INTO ledger_gaps (ts_ms, cause, dropped) VALUES (?1, 'queue_full', 4)",
                [now],
            )
            .expect("seed gap row");
    }
    let usage = routectl_usage::handle_over_channel_with(
        tokio::sync::mpsc::channel::<routectl_usage::WriterMessage>(1).0,
        Arc::new(routectl_usage::UsageCounters::default()),
    );

    let json = doctor_json(&doctor_state_over(usage.clone(), dir.path(), db_path)).await;
    let observation = &json["data"]["observation"];
    assert_eq!(observation["wire_losses"], 2);
    assert_eq!(observation["field_repairs"], 3);
    assert_eq!(observation["request_caused_failures"], 5);
    assert_eq!(observation["excluded_endpoint"], 7);
    assert_eq!(observation["excluded_model"], 11);
    assert_eq!(observation["excluded_target"], 13);
    assert_eq!(observation["excluded_probe_run"], 17);
    assert_eq!(observation["gap_rows"], 1);
    assert_eq!(observation["gap_dropped"], 4);
    assert_eq!(observation["complete"], false);

    let missing = dir.path().join("absent-usage.db");
    let json = doctor_json(&doctor_state_over(usage, dir.path(), missing)).await;
    assert!(json["unavailable"].is_null(), "the panel itself stands");
    assert!(json["data"]["observation"].is_null());
}

/// A usage handle nothing reads from.
fn idle_usage() -> routectl_usage::UsageHandle {
    routectl_usage::handle_over_channel_with(
        tokio::sync::mpsc::channel::<routectl_usage::WriterMessage>(1).0,
        Arc::new(routectl_usage::UsageCounters::default()),
    )
}

/// The served report's panels are the capability matrix and the cache-marker
/// counts and nothing else, over a ledger that still holds advisory trim
/// values as over an empty, absent or unopenable one.
///
/// Mutation check: put a `would_trim` key back on `DoctorPanels` -> red.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_panels_are_the_same_two_whatever_the_ledger_holds() {
    for (ledger, cache_state) in [
        ("old trim values", "evaluated"),
        ("empty", "evaluated"),
        ("absent", "unavailable"),
        ("unopenable", "unavailable"),
    ] {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("usage.db");
        match ledger {
            "old trim values" => {
                let db = routectl_usage::open(&db_path).expect("open ledger");
                let rows = db
                    .conn()
                    .execute(
                        "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                         requested_model, alias, stream, outcome, latency_ms, tool_count, \
                         msg_count, attempt_count, fallback_count, would_trim_tokens, \
                         would_trim_break_even_k, would_trim_k_floor) \
                         VALUES (1, 1, 'r', 'openai', 'm', 'a', 0, 'ok', 0, 0, 0, 1, 0, \
                         40000, 2.0, 3.0)",
                        [],
                    )
                    .expect("seed trim row");
                assert_eq!(rows, 1);
            }
            "empty" => drop(routectl_usage::open(&db_path).expect("open ledger")),
            "unopenable" => std::fs::create_dir(&db_path).unwrap(),
            _ => assert!(!db_path.exists()),
        }

        // Act
        let json = doctor_json(&doctor_state_over(idle_usage(), dir.path(), db_path)).await;

        // Assert
        let panels = json["data"]["report"]["panels"]
            .as_object()
            .unwrap_or_else(|| panic!("{ledger}: no panels: {json}"));
        assert_eq!(
            panels.keys().map(String::as_str).collect::<Vec<_>>(),
            ["cache_markers", "capability_matrix"],
            "{ledger}"
        );
        assert_eq!(panels["cache_markers"]["state"], cache_state, "{ledger}");
        assert!(!json.to_string().contains("trim"), "{ledger}: {json}");
    }
}

/// A `/status/doctor` request over a ledger that cannot be opened logs the
/// omission by its code, and no log line or payload names the ledger's path.
///
/// Mutation check: log the open error's Display in `read_observation` -> red.
#[test]
fn an_unopenable_ledger_is_logged_by_code_and_never_by_path() {
    // Arrange: a directory at the path fails with the variant whose Display
    // embeds the path.
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("usage-as-a-dir");
    std::fs::create_dir(&db_path).unwrap();
    let path = db_path.to_string_lossy().into_owned();
    let state = doctor_state_over(idle_usage(), dir.path(), db_path);

    // Act
    let (json, events) = routectl_testkit::block_on_with_capture(doctor_json(&state));

    // Assert
    let omission = events
        .iter()
        .find(|e| e.message.contains("usage db unavailable"))
        .expect("the omission is logged");
    assert_eq!(omission.field("reason"), Some(codes::DB_UNAVAILABLE));
    for event in &events {
        assert!(
            !event.message.contains(&path)
                && event.fields.iter().all(|(_, value)| !value.contains(&path)),
            "a log line names the ledger: {} {:?}",
            event.message,
            event.fields
        );
    }
    assert!(!json.to_string().contains(&path), "{json}");
}

/// The `/status/doctor` payload carries the lossy field-repair count per
/// learned lane, read from the live router on every build.
///
/// Mutation check: build `lossy_repairs_by_lane` as an empty list -> red.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_doctor_panel_carries_the_lossy_repairs_by_lane() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();
    let state = state_with_config(Some(config_path.clone()));
    let before = doctor_json(&state).await;
    assert_eq!(
        before["data"]["lossy_repairs_by_lane"],
        serde_json::json!([]),
        "control: no lossy repair yet"
    );

    let router = Router::new(Arc::new(Config::default()));
    let seeded = routectl_router::seed_distinct_fidelity_counters_for_tests(&router);
    let lane = router.lossy_repairs_by_lane()[0].lane.clone();
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(StatusState::from_app(
        &app,
        Some(config_path),
        DaemonMeta::for_test(),
    ));

    let after = doctor_json(&state).await;
    assert_eq!(
        after["data"]["lossy_repairs_by_lane"],
        serde_json::json!([{ "lane": lane, "lossy": seeded.repair_lossy }]),
    );
}

/// The `/status/doctor` payload carries the budget-exhaustion count per
/// learned lane and the repairs-per-request buckets, read from the live
/// router on every build.
///
/// Mutation checks: build `budget_exhaustions_by_lane` from the lossy rows ->
/// red on the lane row; build `repairs_per_request` as an empty list -> red on
/// the buckets.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_doctor_panel_carries_the_budget_exhaustions_and_repair_buckets() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();
    let state = state_with_config(Some(config_path.clone()));
    let before = doctor_json(&state).await;
    assert_eq!(
        before["data"]["budget_exhaustions_by_lane"],
        serde_json::json!([]),
        "control: no exhaustion yet"
    );
    assert_eq!(
        before["data"]["repairs_per_request"],
        serde_json::json!([0, 0, 0, 0, 0, 0]),
        "control: every bucket is present at zero"
    );

    let router = Router::new(Arc::new(Config::default()));
    let seeded = routectl_router::seed_distinct_fidelity_counters_for_tests(&router);
    let lane = router.budget_exhaustions_by_lane()[0].lane.clone();
    let seeded_buckets = router.repairs_per_request();
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(StatusState::from_app(
        &app,
        Some(config_path),
        DaemonMeta::for_test(),
    ));

    let after = doctor_json(&state).await;
    assert_eq!(
        after["data"]["budget_exhaustions_by_lane"],
        serde_json::json!([{ "lane": lane, "exhausted": seeded.budget_exhausted }]),
    );
    assert_eq!(
        after["data"]["repairs_per_request"],
        serde_json::json!(seeded_buckets),
    );
}

async fn doctor_json(state: &Arc<StatusState>) -> Value {
    let resp = super::super::status_router()
        .with_state(Arc::clone(state))
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn matrix_availability(ctx: &crate::commands::doctor::DoctorContext) -> MatrixAvailability {
    build_report_no_network(ctx)
        .panels
        .capability_matrix
        .expect("the no-network report carries the matrix panel")
        .availability
}

/// The served gather reads the learned layer from the daemon's resident
/// registry, never from the ledger the config names: with that ledger absent,
/// a resident entry still renders `Available`, while the same config through
/// the disk gather finds no ledger and renders `Unavailable("no_data")`.
///
/// Mutation check: route the `Served` arm of the gather through the disk
/// layers -> red here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_served_gather_reads_the_resident_registry_not_the_ledger() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    let absent_ledger = dir.path().join("absent").join("usage.db");
    std::fs::write(&config_path, served_fixture_config(&absent_ledger)).unwrap();
    let config = crate::server::parse_config_only(&config_path).expect("fixture config parses");
    let router = Router::new(Arc::new(config));
    routectl_router::plant_acting_field_verdict_for_tests(
        &router,
        "anthropic#claude-sonnet-4-5",
        "thinking.enabled.display",
        1,
    );
    let view =
        super::super::router_view::StatusRouterHandle::new(Arc::new(ArcSwap::from_pointee(router)))
            .view();
    let warm = crate::server::capability_rebuild::WarmReport::not_run();

    let served = gather_context_no_network(
        &config_path,
        GatherSources::Served(Box::new(view.served_doctor_inputs(
            warm,
            std::sync::Arc::new(routectl_router::prices::PriceBook::new(
                std::path::PathBuf::from("absent-prices.json"),
            )),
            absent_ledger.clone(),
        ))),
        &[],
    )
    .await;
    let disk = gather_context_no_network(&config_path, GatherSources::Disk, &[]).await;

    assert!(
        !absent_ledger.exists(),
        "premise: the configured ledger is absent"
    );
    assert_eq!(matrix_availability(&served), MatrixAvailability::Available);
    assert_eq!(
        matrix_availability(&disk),
        MatrixAvailability::Unavailable { code: "no_data" }
    );
}

/// The served panel names its learned layer `resident` and carries the boot
/// warm, never a replay tally.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_served_panel_is_resident_and_carries_the_boot_warm() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        served_fixture_config(&dir.path().join("usage.db")),
    )
    .unwrap();
    let state = state_with_config(Some(config_path));
    let app = super::super::status_router().with_state(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    let matrix = &json["data"]["report"]["panels"]["capability_matrix"];
    assert_eq!(matrix["source"], Value::from("resident"), "{json}");
    assert_eq!(matrix["warm"]["outcome"], Value::from("not_run"), "{json}");
    assert!(matrix["replay"].is_null(), "{json}");
}

/// A learned value seeded into the ledger reaches the served `/status/doctor`
/// matrix cell after a boot warm: the cell carries the persisted token, not
/// just the key.
///
/// Mutation check: drop the ceiling row from `seed_learned_ceiling` -> red
/// here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn served_doctor_handler_reports_the_seeded_learned_value() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    let db_path = dir.path().join("usage.db");
    std::fs::write(&config_path, served_fixture_config(&db_path)).unwrap();
    learned_seed::seed_learned_ceiling(&db_path);
    let (router, warm) = learned_seed::warmed_router(&config_path, &db_path);
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(
        StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test())
            .with_warm_report(warm),
    );

    // Act
    let json = doctor_json(&state).await;

    // Assert
    let matrix = &json["data"]["report"]["panels"]["capability_matrix"];
    let ceiling = learned_seed::ceiling_key();
    let column = matrix["columns"]
        .as_array()
        .and_then(|columns| columns.iter().position(|c| *c == ceiling.as_str()));
    let cell = matrix["lanes"]
        .as_array()
        .and_then(|lanes| lanes.iter().find(|l| l["lane"] == learned_seed::LANE))
        .zip(column)
        .map_or(Value::Null, |(lane, at)| lane["cells"][at].clone());
    assert_eq!(
        cell["value"],
        Value::from(learned_seed::CEILING_TOKEN),
        "{matrix}"
    );
}

/// An unreadable boot warm reaches the wire with its failure class beside the
/// coarse outcome token, and an empty resident registry after it is
/// unavailable under that outcome token.
///
/// Mutation check: emit `class: None` for `Unreadable` in the served warm
/// mapping -> red here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_unreadable_boot_warm_carries_its_class_on_the_wire() {
    use crate::server::capability_rebuild::{WarmOutcome, WarmReport};

    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        served_fixture_config(&dir.path().join("usage.db")),
    )
    .unwrap();
    let router = Router::new(Arc::new(Config::default()));
    let app_state = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(
        StatusState::from_app(&app_state, Some(config_path), DaemonMeta::for_test())
            .with_warm_report(WarmReport {
                outcome: WarmOutcome::Unreadable("open_failed"),
                summary: None,
                loaded_rows: 0,
            }),
    );
    let app = super::super::status_router().with_state(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    let matrix = &json["data"]["report"]["panels"]["capability_matrix"];
    assert_eq!(
        matrix["warm"]["outcome"],
        Value::from("unreadable"),
        "{json}"
    );
    assert_eq!(
        matrix["warm"]["class"],
        Value::from("open_failed"),
        "{json}"
    );
    assert_eq!(
        matrix["availability"],
        serde_json::json!({"state": "unavailable", "code": "unreadable"}),
        "{json}"
    );
}

/// The `/status/doctor` findings for a served daemon whose meta is `meta`.
async fn served_findings(meta: Arc<DaemonMeta>) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        served_fixture_config(&dir.path().join("usage.db")),
    )
    .unwrap();
    let router = Router::new(Arc::new(Config::default()));
    let app_state = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(StatusState::from_app(&app_state, Some(config_path), meta));
    let app = super::super::status_router().with_state(state);

    let resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    json["data"]["report"]["findings"]
        .as_array()
        .expect("the served report carries findings")
        .clone()
}

fn capability_learning_findings(findings: &[Value]) -> Vec<&Value> {
    findings
        .iter()
        .filter(|f| f["section"] == "capability" && f["name"] == "learning")
        .collect()
}

const LEARNING_OFF_DETAIL: &str = "Learning is off. Stored entries are not used or updated. \
     Eligible requests can still be repaired after rejection, within the per-request limit.";

/// The served `/status/doctor` learning findings for a daemon whose accepted
/// config sets `[capability] enabled = {enabled}`, with one learned ceiling
/// resident (warmed from the ledger as serve bootstrap warms it) when
/// `seeded`, and an empty registry otherwise.
async fn served_learning_findings(enabled: bool, seeded: bool) -> Vec<Value> {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    let db_path = dir.path().join("usage.db");
    std::fs::write(
        &config_path,
        format!(
            "{}[capability]\nenabled = {enabled}\n",
            served_fixture_config(&db_path)
        ),
    )
    .unwrap();
    let (router, warm) = if seeded {
        learned_seed::seed_learned_ceiling(&db_path);
        let (router, warm) = learned_seed::warmed_router(&config_path, &db_path);
        (router, Some(warm))
    } else {
        let config = crate::server::parse_config_only(&config_path).expect("fixture parses");
        (Router::new(Arc::new(config)), None)
    };
    assert_eq!(router.config.capability.enabled, enabled, "premise: switch");
    assert_eq!(
        !router.learned_capability_snapshot().is_empty(),
        seeded,
        "premise: resident learned entries iff seeded"
    );
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let mut state = StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test());
    if let Some(warm) = warm {
        state = state.with_warm_report(warm);
    }

    let json = doctor_json(&Arc::new(state)).await;

    let findings = json["data"]["report"]["findings"]
        .as_array()
        .unwrap_or_else(|| panic!("findings array: {json}"));
    capability_learning_findings(findings)
        .into_iter()
        .cloned()
        .collect()
}

/// The served `/status/doctor` panel, which the dashboard doctor tab renders,
/// carries the exact learning-off Warn when the daemon's accepted config
/// switches learning off, whether or not learned entries are resident, and
/// none when learning is on.
///
/// Mutation checks: drop the disabled arm of `section_capability` -> red
/// here; restore any other detail text in `capability_learning_off` -> red.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn served_doctor_panel_carries_the_capability_disabled_warn() {
    let rows: [(&str, bool, bool, usize); 4] = [
        ("disabled, no entries", false, false, 1),
        ("disabled, resident entries", false, true, 1),
        ("enabled, no entries", true, false, 0),
        ("enabled, resident entries", true, true, 0),
    ];
    for (name, enabled, seeded, expected) in rows {
        let learning = served_learning_findings(enabled, seeded).await;

        assert_eq!(learning.len(), expected, "{name}: {learning:?}");
        for finding in &learning {
            assert_eq!(finding["status"], "Warn", "{name}");
            assert_eq!(
                finding["detail"],
                Value::from(LEARNING_OFF_DETAIL),
                "{name}"
            );
        }
    }
}

fn reload_findings(findings: &[Value]) -> Vec<&Value> {
    findings
        .iter()
        .filter(|f| f["section"] == "config" && f["name"] == "reload")
        .collect()
}

/// Each class of rejected reload the daemon recorded renders as exactly one Warn
/// finding naming that class, and the finding carries no path or loader text. The
/// positive control -- the same daemon with no recorded failure -- renders
/// none.
///
/// Mutation check: drop the `with_reload_failure` call in `build_from_path` ->
/// red here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_recorded_reload_failure_renders_one_warn_finding_on_the_served_report() {
    for (class, token) in [
        (ReloadFailure::ConfigLoadFailed, "config_load_failed"),
        (ReloadFailure::LoaderPanicked, "loader_panicked"),
        (ReloadFailure::RouterBuildFailed, "router_build_failed"),
    ] {
        let failed = DaemonMeta::for_test();
        failed.record_reload_failure(class);

        let with_failure = served_findings(failed).await;

        let reload = reload_findings(&with_failure);
        assert_eq!(reload.len(), 1, "{token}: {with_failure:?}");
        assert_eq!(reload[0]["status"], "Warn", "{token}");
        let rendered = reload[0].to_string();
        assert!(rendered.contains(token), "{token}: {rendered}");
        for leak in ["/", "catalog_overlay.json", "config.toml", "error:"] {
            assert!(
                !rendered.contains(leak),
                "{token}: the reload finding must carry no path or loader text ({leak}): {rendered}"
            );
        }
    }

    let without_failure = served_findings(DaemonMeta::for_test()).await;
    assert!(
        reload_findings(&without_failure).is_empty(),
        "{without_failure:?}"
    );
}

/// The served panel lists the old folders the daemon recorded at start, not
/// the ones the request-time environment names. Mutation check: pass `&[]`
/// in place of the state's folders in `build_from_path` -> red here.
#[tokio::test]
async fn handler_lists_the_old_folders_the_state_carries() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
    )
    .unwrap();
    let appdata = dir.path().join("ad");
    let legacy_dirs = crate::config_folder::legacy_config_dirs(Some(appdata.as_os_str()), None);
    std::fs::create_dir_all(appdata.join("routectl")).unwrap();
    std::fs::write(appdata.join("routectl").join("usage.db"), b"x").unwrap();
    let router = Router::new(Arc::new(Config::default()));
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(
        StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test())
            .with_legacy_config_dirs(legacy_dirs),
    );

    let resp = super::super::status_router()
        .with_state(state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/status/doctor")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();

    let findings = json["data"]["report"]["findings"].as_array().unwrap();
    let legacy: Vec<&Value> = findings
        .iter()
        .filter(|f| f["name"] == "legacy folder")
        .collect();
    assert_eq!(legacy.len(), 1, "{findings:?}");
    let detail = legacy[0]["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("%APPDATA%\\routectl still holds usage.db"),
        "{detail}"
    );
    assert!(
        !detail.contains(&*dir.path().to_string_lossy()),
        "no absolute path in the served finding: {detail}"
    );
}

/// The served `/status/doctor` report carries the `cache` section read from
/// the ledger the daemon's accepted config names, at schema 34: one Warn for
/// a lane whose caller markers drew no cache activity.
///
/// Mutation check: drop the `cache` row from `NO_NETWORK_SECTIONS` -> red here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn the_served_doctor_json_carries_the_cache_section() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let _xdg = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_path = dir.path().join("config.toml");
    let db_path = dir.path().join("usage.db");
    std::fs::write(&config_path, served_fixture_config(&db_path)).unwrap();
    {
        let db = routectl_usage::open(&db_path).expect("open ledger");
        let base = crate::local_time::unix_ms(time::OffsetDateTime::now_utc()) - 3_600_000;
        for i in 0..4_i64 {
            db.conn()
                .execute(
                    "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                     requested_model, alias, model, provider, provider_kind, session_id, \
                     stream, outcome, latency_ms, tool_count, msg_count, attempt_count, \
                     fallback_count, input_tokens, cache_read, cache_write_tokens, \
                     cache_front_decision, prefix_epoch_event, operation, probe) \
                     VALUES (?1, ?1, ?2, 'anthropic', 'sonnet', 'a', 'claude-sonnet-4-5', \
                     'anthropic', 'anthropic-api', 'sess-1', 0, 'ok', 0, 0, 0, 1, 0, 5000, \
                     0, 0, ?3, 0, 'inference', 0)",
                    rusqlite::params![
                        base + i * 1_000,
                        format!("turn-{i}"),
                        routectl_core::cache_decision::CALLER_SUPPLIED,
                    ],
                )
                .expect("insert turn");
        }
    }
    let config = crate::server::parse_config_only(&config_path).expect("fixture config parses");
    let router = Router::new(Arc::new(config));
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let state = Arc::new(StatusState::from_app(
        &app,
        Some(config_path),
        DaemonMeta::for_test(),
    ));

    // Act
    let json = doctor_json(&state).await;

    // Assert
    assert_eq!(json["schema_version"], 34);
    assert_eq!(json["data"]["report"]["schema_version"], 34);
    let findings = json["data"]["report"]["findings"].as_array().unwrap();
    let cache: Vec<&Value> = findings
        .iter()
        .filter(|f| f["section"] == "cache")
        .collect();
    let warns: Vec<&&Value> = cache.iter().filter(|f| f["status"] == "Warn").collect();
    assert_eq!(warns.len(), 1, "{cache:#?}");
    assert_eq!(warns[0]["name"], "lane anthropic claude-sonnet-4-5");
    assert!(
        warns[0]["detail"]
            .as_str()
            .unwrap()
            .starts_with("markers sent, no cache activity: 3 turns"),
        "{}",
        warns[0]["detail"]
    );
    assert!(
        cache
            .iter()
            .any(|f| f["name"] == "cache markers" && f["status"] == "Pass"),
        "{cache:#?}"
    );
}

/// One `/status/doctor` request loads the host zone once, so a zone that
/// cannot be read logs exactly one warning per request. The capture spans the
/// blocking worker the panel builds on.
///
/// Mutation check: load the zone a second time inside the gather -> red here.
#[cfg(unix)]
#[test]
fn an_unreadable_zone_warns_once_per_doctor_request() {
    let test = "an_unreadable_zone_warns_once_per_doctor_request";
    crate::test_tz::in_zone("/nonexistent/zone/file", module_path!(), test, || {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        std::fs::write(
            &config_path,
            format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
        )
        .unwrap();
        let state = state_with_config(Some(config_path));

        let (json, events) = routectl_testkit::block_on_with_capture(doctor_json(&state));

        assert!(json["unavailable"].is_null(), "{json}");
        let zone_warns: Vec<_> = events
            .iter()
            .filter(|event| {
                event.level == tracing::Level::WARN && event.target == "routectl_cli::local_time"
            })
            .collect();
        assert_eq!(zone_warns.len(), 1, "{zone_warns:?}");
        assert_eq!(zone_warns[0].field("reason"), Some("tz_unreadable"));
    });
}
