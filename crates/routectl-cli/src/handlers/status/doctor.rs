//! `/status/doctor` panel: the no-network doctor report plus a reachability
//! summary derived from the live circuit breaker, the live capability-write
//! and request-row loss counters, and today's ledger observation totals.
//!
//! A `/status` request NEVER dials an upstream. The panel runs only the
//! no-network doctor sections (inventory / version / config / auth / secrets /
//! capability) through [`gather_context_no_network`] +
//! [`build_report_no_network`] -- the `probe` section and its
//! `gather_probe_results` dial are never reached. Reachability is DERIVED from
//! the last settled dispatch outcome read once through the read-only facade,
//! not from a fresh probe.
//!
//! The gather runs over the daemon's SERVED state
//! ([`GatherSources::Served`]): the config the running router accepted and
//! its resident learned registry, read through the read-only facade. A poll
//! parses no config file and replays no capability ledger. It does read the
//! usage ledger read-only, three times, each on its own fast-fail connection:
//! the all-time would-trim summary and the cache-ignore window inside the
//! shared gather (the latter under the gather's served cache read budget), and
//! today's observation block here ([`read_observation`]). That I/O and the rest
//! (the raw config bytes for the validation findings, the credential-store
//! probe, the leftover catalog file check) runs inside the `spawn_blocking`
//! builder [`guard_panel`] wraps it in, driven to completion with a runtime
//! handle.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::local_time::LocalZone;
use axum::Json;
use axum::extract::State;
use serde::Serialize;

use routectl_core::failure_class::LastOutcome;
use routectl_router::router::RouteTargetStatus;
use routectl_router::{DoctorReport, Finding, LaneBudgetExhaustions, LaneLossyRepairs, Status};
use routectl_usage::open_readonly_fastfail;

use super::attention_memory::{DoctorGather, GatherBegan};
use super::field_verdict_log::{FidelityEmission, FidelityGate, log_field_verdict_snapshot};
use super::router_view::StatusRouterView;
#[cfg(test)]
use super::test_hooks::GatherHolds;
use super::usage::{open_error_code, query_error_code};
use super::usage_health::{
    CapabilityWriteCounters, LedgerHealth, WindowObservation, window_observation,
};
use super::vocabulary::codes;
use super::{Panel, StatusState, guard_panel, now_utc_rfc3339};
use crate::commands::doctor::{
    GatherSources, SCHEMA_VERSION, ServedInputs, build_report_no_network, gather_context_no_network,
};
use crate::commands::usage::{WindowBounds, WindowFlag, window_bounds};
use crate::config_folder::LegacyConfigDir;

/// Wire-shape version of the doctor panel payload. IS the no-network
/// [`DoctorReport`]'s own `schema_version`: the panel embeds that report
/// verbatim, so it must not invent a parallel number. The panel's own
/// `capability_writes` block joined at 13 alongside the report's matrix
/// change, its `lossy_repairs_by_lane` list at 18, and its
/// `budget_exhaustions_by_lane` list and `repairs_per_request` buckets at 19.
/// At 20 the embedded report's `config` section gained its old-folder finding.
/// At 21 the embedded report's `knobs` section lost its config state. At 22
/// every capability matrix cell gained the learned verdict's `value`. At 23 the
/// panel gained `ledger_health` and today's `observation` block. At 24 the
/// embedded report gained its `tuning` section. At 25 the embedded report's
/// `auth` section gained one finding per unusable seat. At 26 the embedded
/// report's `knobs` rows name `model-config` or `default`. At 27 the
/// capability matrix carries no `prior` layer or `assumed` verdict. At 28 the
/// embedded report's `pricing` rows name a source per price plus the price
/// table dates, and its `knobs` rows name `model-config`, `learned` or
/// `default`. At 29 the embedded report drops its `freshness` section and its
/// `catalog overlay` findings and gains the `leftover catalog files` finding.
/// At 30 the panel's `observation` block gains the five walk counts.
/// At 31 the embedded report gains its `cache` section. At 32 the embedded
/// report's `pricing` rows drop the `registry` source and notes.
pub const DOCTOR_SCHEMA_VERSION: u32 = SCHEMA_VERSION;

/// The no-network doctor report plus the circuit-derived reachability summary,
/// the live capability-write and request-row loss counters, and today's
/// observation block.
#[derive(Debug, Clone, Serialize)]
pub(super) struct DoctorPanel {
    /// The full no-network report (findings + panels), embedded verbatim.
    report: DoctorReport,
    /// One reachability verdict per dispatch target, folded from its live
    /// circuit phase. Never a fresh dial.
    reachability: Vec<TargetReachability>,
    /// The daemon's capability-persistence failure counters, read once per
    /// build from the writer's own shared counters.
    capability_writes: CapabilityWriteCounters,
    /// The process-lifetime lossy field-repair count per learned lane: at
    /// most 256 named lanes plus the `other` overflow bucket.
    lossy_repairs_by_lane: Vec<LaneLossyRepairs>,
    /// The process-lifetime count of rejections whose proposed repair the
    /// request's repair allowance could not pay, per learned lane: at most 256
    /// named lanes plus the `other` overflow bucket.
    budget_exhaustions_by_lane: Vec<LaneBudgetExhaustions>,
    /// Finished requests by the number of repairs each spent: index `n`
    /// counts the requests that drew exactly `n`, from zero to the whole
    /// per-request allowance.
    repairs_per_request: Vec<u64>,
    /// The live request-row loss counters, reported apart by cause.
    ledger_health: LedgerHealth,
    /// Today's ledger observation totals and completeness verdict. `null`
    /// when the usage ledger cannot be read; the rest of the panel stands.
    observation: Option<WindowObservation>,
}

impl DoctorPanel {
    /// The failing findings of the embedded report.
    pub(super) fn fail_findings(&self) -> Vec<Finding> {
        fail_findings(&self.report)
    }
}

/// The panel's ledger-derived inputs: the live loss counters and the
/// observation block judged against them.
#[derive(Debug, Clone, Copy)]
struct LedgerInputs {
    health: LedgerHealth,
    observation: Option<WindowObservation>,
}

/// Today's observation block, or `None` when the ledger cannot be opened or
/// read. Opens with the fast-fail read-only open so a poll sheds instead of
/// waiting on the writer's lock. Today's window rides the `ts_start` index, so
/// the read stays cheap on a large ledger without a deadline of its own.
fn read_observation(
    db_path: &Path,
    bounds: WindowBounds,
    health: LedgerHealth,
) -> Option<WindowObservation> {
    let db = match open_readonly_fastfail(db_path) {
        Ok(db) => db,
        Err(err) => {
            // The open error's Display embeds the DB path; log only its code.
            tracing::debug!(
                reason = open_error_code(&err),
                "doctor panel: usage db unavailable, omitting observation"
            );
            return None;
        }
    };
    match window_observation(&db, bounds.from_ms, bounds.to_ms, health) {
        Ok(observation) => Some(observation),
        Err(err) => {
            tracing::debug!(
                reason = query_error_code(&err),
                "doctor panel: observation read failed, omitting"
            );
            None
        }
    }
}

/// One dispatch target's reachability, derived from its last settled outcome.
#[derive(Debug, Clone, Serialize)]
struct TargetReachability {
    state_key: String,
    /// `reachable` (last outcome ok), `unknown` (nothing settled yet), or
    /// `degraded` (any failure family / gate refusal).
    reachability: &'static str,
}

/// Fold the last settled outcome into a reachability verdict. A successful
/// last outcome is `reachable`; no settled outcome yet (fresh state /
/// post-restart) is `unknown`; any failure family or gate refusal is
/// `degraded`. Owned here so a new outcome variant is a compile error rather
/// than a silent wire change.
const fn reachability_token(outcome: Option<LastOutcome>) -> &'static str {
    match outcome {
        Some(LastOutcome::Ok) => "reachable",
        None => "unknown",
        Some(_) => "degraded",
    }
}

fn map_reachability(target: RouteTargetStatus) -> TargetReachability {
    TargetReachability {
        state_key: target.state_key,
        reachability: reachability_token(target.gate.last_outcome),
    }
}

/// Fold the gathered no-network report and the pinned router snapshot into
/// the panel data, emitting the shared field-verdict snapshot log along the
/// way. Split out from [`build_from_path`] so the wiring is directly
/// testable without going through the `spawn_blocking` builder.
fn build_panel_data(
    report: DoctorReport,
    view: &StatusRouterView,
    writer_degraded: bool,
    capability_writes: CapabilityWriteCounters,
    ledger: LedgerInputs,
    emission: FidelityEmission,
    gate: &FidelityGate,
) -> DoctorPanel {
    log_field_verdict_snapshot(view, writer_degraded, emission, gate);
    let reachability = view
        .route_targets(Instant::now())
        .into_iter()
        .map(map_reachability)
        .collect();
    DoctorPanel {
        report,
        reachability,
        capability_writes,
        lossy_repairs_by_lane: view.lossy_repairs_by_lane(),
        budget_exhaustions_by_lane: view.budget_exhaustions_by_lane(),
        repairs_per_request: view.repairs_per_request(),
        ledger_health: ledger.health,
        observation: ledger.observation,
    }
}

/// The no-network gather's inputs, pinned on the async side from one live
/// router snapshot so the gather can run on a blocking worker.
struct PinnedGather {
    config_path: PathBuf,
    served: ServedInputs,
    legacy_dirs: Vec<LegacyConfigDir>,
    handle: tokio::runtime::Handle,
    #[cfg(test)]
    gathers: Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    fail: bool,
}

impl PinnedGather {
    fn pin(state: &StatusState, view: &StatusRouterView, config_path: PathBuf) -> Self {
        let reload_failure = state
            .daemon_meta
            .reload_failure(crate::local_time::unix_ms(time::OffsetDateTime::now_utc()));
        let served = view
            .served_doctor_inputs(
                *state.warm_report(),
                Arc::clone(&state.prices),
                state.usage_db_path.clone(),
            )
            .with_reload_failure(reload_failure);
        Self {
            config_path,
            served,
            legacy_dirs: state.legacy_config_dirs().to_vec(),
            handle: tokio::runtime::Handle::current(),
            #[cfg(test)]
            gathers: Arc::clone(&state.test_hooks.doctor_gathers),
            #[cfg(test)]
            fail: state
                .test_hooks
                .fail_next_doctor_gather
                .swap(false, std::sync::atomic::Ordering::SeqCst),
        }
    }

    /// Run the gather and build the report. Blocking: call it on a blocking
    /// worker.
    fn report(self, zone: &LocalZone) -> DoctorReport {
        #[cfg(test)]
        self.gathers
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        assert!(!self.fail, "doctor gather failed by a test hook");
        let ctx = self.handle.block_on(gather_context_no_network(
            &self.config_path,
            GatherSources::Served(Box::new(self.served)),
            &self.legacy_dirs,
            zone,
        ));
        build_report_no_network(&ctx)
    }
}

/// The failing findings of `report`.
pub(super) fn fail_findings(report: &DoctorReport) -> Vec<Finding> {
    report
        .findings
        .iter()
        .filter(|finding| finding.status == Status::Fail)
        .cloned()
        .collect()
}

/// The failing findings of a no-network doctor report built for this read,
/// with the gather that `began` and ended once the report was built, or
/// `None` when no report can be built (no on-disk config path, or the gather
/// failed). Builds no panel: it records no doctor availability and emits no
/// fidelity line.
pub(super) async fn report_fail_findings(
    state: &StatusState,
    began: GatherBegan,
) -> Option<(Vec<Finding>, DoctorGather)> {
    let config_path = state.config_path.clone()?;
    let gather = PinnedGather::pin(state, &state.router.view(), config_path);
    let as_of = now_utc_rfc3339();
    let attention = Arc::clone(&state.attention);
    #[cfg(test)]
    let holds = GatherHolds::of(&state.test_hooks);
    guard_panel(
        &state.builder_capacity,
        DOCTOR_SCHEMA_VERSION,
        codes::DOCTOR_UNAVAILABLE,
        move || {
            let report = gather.report(&LocalZone::load());
            #[cfg(test)]
            holds.in_gather();
            let ended = attention.doctor_gather_ended(began);
            #[cfg(test)]
            holds.after_gather();
            Panel::available(
                DOCTOR_SCHEMA_VERSION,
                as_of,
                (fail_findings(&report), ended),
            )
        },
    )
    .await
    .data
}

/// Build the panel for a daemon with an on-disk config path. The gather's
/// served inputs and reachability are read from the SAME live router snapshot,
/// pinned before the blocking work; the gather runs inside the
/// `spawn_blocking` builder (via a runtime handle) so its remaining disk I/O
/// never blocks an async worker.
///
/// When `began` is given, the gather it marked is marked ended once the report
/// is built, and returned with the panel.
async fn build_from_path(
    state: &StatusState,
    config_path: PathBuf,
    emission: FidelityEmission,
    began: Option<GatherBegan>,
) -> Gathered {
    let view = state.router.view();
    let gather = PinnedGather::pin(state, &view, config_path);
    // Counter reads, not I/O, so these stay out here beside the router snapshot.
    let writer_degraded = state.usage_health.writer_degraded();
    let capability_writes = state.usage_health.capability_writes();
    let ledger_health = state.usage_health.ledger_health();
    let usage_db_path = state.usage_db_path.clone();
    let now = time::OffsetDateTime::now_utc();
    let gate = Arc::clone(&state.fidelity_gate);
    // The snapshot is pinned now, so request time IS the read time.
    let as_of = now_utc_rfc3339();
    // The daemon's own fidelity observer, when a test installed one -- attached at
    // the builder rather than by the caller, for the reason `health` states.
    #[cfg(test)]
    let emission = emission.with_daemon_observer(state);
    let attention = Arc::clone(&state.attention);
    #[cfg(test)]
    let holds = GatherHolds::of(&state.test_hooks);
    let panel = guard_panel(
        &state.builder_capacity,
        DOCTOR_SCHEMA_VERSION,
        codes::DOCTOR_UNAVAILABLE,
        move || {
            let zone = LocalZone::load();
            let today = window_bounds(&zone, WindowFlag::Today, now);
            let report = gather.report(&zone);
            #[cfg(test)]
            holds.in_gather();
            let ended = began.map(|began| attention.doctor_gather_ended(began));
            #[cfg(test)]
            holds.after_gather();
            let schema_version = report.schema_version;
            let ledger = LedgerInputs {
                health: ledger_health,
                observation: read_observation(&usage_db_path, today, ledger_health),
            };
            let data = build_panel_data(
                report,
                &view,
                writer_degraded,
                capability_writes,
                ledger,
                emission,
                &gate,
            );
            Panel::available(schema_version, as_of, (data, ended))
        },
    )
    .await;
    split_gather(panel)
}

/// A doctor panel and, when its build marked a gather, that gather.
type Gathered = (Panel<DoctorPanel>, Option<DoctorGather>);

/// The panel without the gather its builder carried out alongside the data.
fn split_gather(panel: Panel<(DoctorPanel, Option<DoctorGather>)>) -> Gathered {
    let Panel {
        schema_version,
        as_of,
        data,
        unavailable,
    } = panel;
    let (data, ended) = data.map_or((None, None), |(data, ended)| (Some(data), ended));
    let panel = Panel {
        schema_version,
        as_of,
        data,
        unavailable,
    };
    (panel, ended)
}

pub(super) async fn build(state: &StatusState) -> Panel<DoctorPanel> {
    build_with_emission(state, FidelityEmission::always()).await
}

/// [`build_with_emission`] for a caller that marked its doctor gather as
/// begun: the gather is marked ended once the report is built, and returned
/// when the panel is available.
pub(super) async fn build_gathered(
    state: &StatusState,
    emission: FidelityEmission,
    began: GatherBegan,
) -> Gathered {
    build_marked(state, emission, Some(began)).await
}

/// The panel build, with the caller stating whether THIS build emits the shared
/// fidelity line. See `health::build_with_emission` for why the choice is the
/// caller's.
pub(super) async fn build_with_emission(
    state: &StatusState,
    emission: FidelityEmission,
) -> Panel<DoctorPanel> {
    build_marked(state, emission, None).await.0
}

async fn build_marked(
    state: &StatusState,
    emission: FidelityEmission,
    began: Option<GatherBegan>,
) -> Gathered {
    let (panel, ended) = match state.config_path.clone() {
        Some(config_path) => build_from_path(state, config_path, emission, began).await,
        None => {
            // A daemon serving without an on-disk config path has no doctor REPORT
            // to build, but it still has a live router -- and the observability
            // floor is about the router, not the report. So the fidelity line is
            // emitted here too: every field on the line (the counters, the verdict
            // rows, the probe state, the writer health) comes from state this branch
            // has in full.
            //
            // The alternative -- staying silent -- would mean a config-less daemon
            // satisfied the floor only through `/status/health`, which is a narrower
            // contract than the one this surface documents.
            log_field_verdict_snapshot(
                &state.router.view(),
                state.usage_health.writer_degraded(),
                #[cfg(test)]
                emission.with_daemon_observer(state),
                #[cfg(not(test))]
                emission,
                &state.fidelity_gate,
            );
            (
                Panel::unavailable(DOCTOR_SCHEMA_VERSION, codes::NO_CONFIG_PATH),
                None,
            )
        }
    };
    state.observability.doctor.record(&panel);
    (panel, ended)
}

pub(super) async fn handler(State(state): State<Arc<StatusState>>) -> Json<Panel<DoctorPanel>> {
    Json(build(&state).await)
}

#[cfg(test)]
pub(super) mod fixture;
#[cfg(test)]
#[path = "doctor_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "doctor_park_tests.rs"]
mod park_tests;

#[cfg(test)]
#[path = "doctor_unusable_tests.rs"]
mod unusable_tests;

#[cfg(test)]
#[path = "attention_cli_weld_tests.rs"]
mod attention_cli_weld_tests;
