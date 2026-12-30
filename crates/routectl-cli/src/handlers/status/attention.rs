//! `/status/attention` panel: the needs-attention list, with its verdict,
//! counts and how complete its doctor input was.
//!
//! One read gathers plain snapshots from one pinned router snapshot (pools,
//! dispatch targets, request limits, models that did not load, credential
//! marks, account readings), the daemon facts
//! (both seat drivers' health, the logins whose token refresh fails, the
//! usage poll state), the request-row loss counters and the Fail findings of
//! a no-network doctor report. The pure builder turns them into items, and
//! the per-daemon [`AttentionMemory`] adds first-seen ages and recovered
//! items. Every condition, severity and wording comes from the builder; this
//! module only copies state across. Nothing here writes to the router, the
//! ledger or a counter.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::State;
use routectl_router::router::RouteTargetStatus;
use routectl_router::runtime_state::CircuitPhase;
use routectl_router::{
    AccountIdentities, AccountIdentity, AccountReading, AccountReadings, AccountWindow, Billing,
    Finding, ObservationStamp, PoolEligibility, RequestLimitStatus,
};
use serde::Serialize;

use super::attention_memory::{
    AttentionMemory, DoctorCoverage, DoctorGather, DoctorRead, GatherBegan, SampleTicket,
};
use super::router_view::{AccountCredential, StatusRouterView};
use super::usage_health::LedgerHealth;
use super::vocabulary::codes;
use super::{Panel, StatusState, guard_panel, utc_rfc3339};
use crate::commands::doctor::SeatFix;
use crate::commands::doctor::attention::{
    AccountSnapshot, AttentionInputs, AttentionItem, Counts, CredentialState, DriverSnapshot,
    LoadFailureSnapshot, PollFailure, PoolSnapshot, RecordLoss, RefreshFailure, Remedy,
    RouteSnapshot, Verdict, WindowSnapshot, cause_key_for_route, failure_behind,
};
use crate::server::seat_driver::SeatDriverHealthSnapshot;
use crate::server::usage_poll::{PollStateSnapshot, UsagePollState};

/// Wire-shape version of the attention panel payload. A removed field, or a
/// field or token whose meaning changes, bumps it; an added field or kind
/// does not. Readers outside the daemon follow the reader rule in
/// `commands/doctor/daemon_attention.rs` and docs/CONFIGURATION.md
/// ("Needs-attention list on `/status/attention`").
pub const SCHEMA_VERSION: u32 = 1;

/// How long after daemon start a seat driver that has never swept still
/// counts as starting rather than stopped. Its task marks itself running as
/// its first step, so this only absorbs task start-up on a loaded boot.
const DRIVER_START_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize)]
pub(super) struct AttentionPanel {
    verdict: Verdict,
    counts: Counts,
    coverage: Coverage,
    /// Active items first, worst first, then recovered ones.
    items: Vec<AttentionItem>,
}

/// Which inputs this read had.
#[derive(Debug, Clone, Copy, Serialize)]
struct Coverage {
    /// `current` when the doctor report was built for this read,
    /// `unavailable` when none could be; earlier doctor items are then held.
    doctor: &'static str,
}

/// The per-daemon state behind the panel: the recovery memory and the
/// instant the status surface started, which the driver start-up grace is
/// measured from.
#[derive(Debug)]
pub(super) struct AttentionState {
    memory: AttentionMemory,
    started: Instant,
}

impl AttentionState {
    /// The state of a daemon starting now.
    pub(super) fn new() -> Self {
        Self::started_at(Instant::now())
    }

    /// The state of a daemon that started at `started`.
    pub(super) fn started_at(started: Instant) -> Self {
        Self {
            memory: AttentionMemory::new(),
            started,
        }
    }

    /// Marks this daemon's next doctor gather as begun, before its first I/O.
    pub(super) fn doctor_gather_began(&self) -> GatherBegan {
        self.memory.doctor_gather_began()
    }

    /// Marks the doctor gather that `began` as ended, once it returned.
    pub(super) fn doctor_gather_ended(&self, began: GatherBegan) -> DoctorGather {
        self.memory.doctor_gather_ended(began)
    }

    /// The panel for the read that sampled `sources` under `ticket`, its
    /// doctor findings (when it has any) gathered over `gather`.
    #[cfg(test)]
    fn build_sampled(
        &self,
        ticket: SampleTicket,
        gather: DoctorGather,
        sources: AttentionSources,
    ) -> AttentionPanel {
        let doctor = match sources.doctor_findings {
            Some(_) => DoctorRead::Current(gather),
            None => DoctorRead::Unavailable,
        };
        self.build_read(ticket, doctor, sources)
    }

    /// The panel for the read that sampled `sources` under `ticket`, with
    /// what its doctor gather gave it.
    fn build_read(
        &self,
        ticket: SampleTicket,
        doctor: DoctorRead,
        sources: AttentionSources,
    ) -> AttentionPanel {
        let attention = self
            .memory
            .build_sampled(ticket, inputs_from(sources), doctor);
        AttentionPanel {
            verdict: attention.verdict,
            counts: attention.counts,
            coverage: Coverage {
                doctor: coverage_token(doctor.coverage()),
            },
            items: attention.items,
        }
    }

    /// [`Self::build_sampled`] for sources gathered and sampled now, as the
    /// next read.
    #[cfg(test)]
    fn build(&self, sources: AttentionSources) -> AttentionPanel {
        let gather = self.memory.gathered_now();
        let (ticket, ()) = self.memory.sample_with(|| ());
        self.build_sampled(ticket, gather, sources)
    }
}

const fn coverage_token(coverage: DoctorCoverage) -> &'static str {
    match coverage {
        DoctorCoverage::Current => "current",
        DoctorCoverage::Unavailable => "unavailable",
    }
}

/// Everything one read is built from, copied out of the daemon at one
/// pinned instant.
pub(super) struct AttentionSources {
    pub(super) now_ms: i64,
    pub(super) pools: Vec<PoolEligibility>,
    pub(super) targets: Vec<RouteTargetStatus>,
    /// Every configured model the served router was built without.
    pub(super) load_failures: Vec<LoadFailureSnapshot>,
    /// What the request limit of every model that has one did lately.
    pub(super) request_limits: Vec<RequestLimitStatus>,
    /// Every configured account with its display identity.
    pub(super) identities: AccountIdentities,
    /// The credential state of each account a built target names.
    pub(super) credentials: BTreeMap<String, AccountCredential>,
    /// What readmits each configured account's credential.
    pub(super) fixes: BTreeMap<String, SeatFix>,
    pub(super) readings: AccountReadings,
    /// `None` on a daemon running no usage poll.
    pub(super) poll: Option<PollStateSnapshot>,
    pub(super) refresh_failures: BTreeMap<String, RefreshFailure>,
    pub(super) drivers: DriverReads,
    pub(super) managed_accounts: usize,
    pub(super) record_loss: LedgerHealth,
    /// The doctor report's Fail findings; `None` when no report was built.
    pub(super) doctor_findings: Option<Vec<Finding>>,
}

/// Both seat drivers' health and how long the status surface has been up.
#[derive(Debug, Clone, Copy)]
pub(super) struct DriverReads {
    pub(super) refresh: SeatDriverHealthSnapshot,
    pub(super) poll: SeatDriverHealthSnapshot,
    pub(super) uptime: Duration,
}

/// The builder's inputs for `sources`. One account snapshot per configured
/// account, however many routes or pools name it.
fn inputs_from(sources: AttentionSources) -> AttentionInputs {
    let AttentionSources {
        now_ms,
        pools,
        targets,
        load_failures,
        request_limits,
        identities,
        credentials,
        fixes,
        readings,
        poll,
        refresh_failures,
        drivers,
        managed_accounts,
        record_loss,
        doctor_findings,
    } = sources;
    let mut by_account: BTreeMap<String, AccountReading> = readings
        .accounts
        .into_iter()
        .map(|reading| (reading.account.clone(), reading))
        .collect();
    let accounts = identities
        .iter()
        .map(|(account, identity)| {
            let (windows, billing, billing_fresh) = reading_parts(by_account.remove(account));
            let credential = credential_state(credentials.get(account));
            let failure = refresh_failures.get(account);
            let explaining = failure_behind(&credential, failure);
            let remedy = fixes.get(account).map(|fix| Remedy::of(fix, explaining));
            let (fix, remediation) = remedy.map_or((None, None), |r| (r.fix, r.remediation));
            AccountSnapshot {
                account: account.to_string(),
                display: display_of(identity),
                credential,
                fix,
                remediation,
                refresh_failure: failure.copied(),
                poll_failure: poll_failure(poll.as_ref(), account),
                windows,
                billing,
                billing_fresh,
            }
        })
        .collect();
    AttentionInputs {
        now_ms,
        pools: pools.into_iter().map(pool_snapshot).collect(),
        routes: targets
            .into_iter()
            .map(|target| route_snapshot(target, now_ms))
            .collect(),
        load_failures,
        request_limits,
        accounts,
        drivers: driver_snapshot(drivers),
        managed_accounts,
        record_loss: RecordLoss {
            dropped_full: record_loss.dropped_full,
            dropped_closed: record_loss.dropped_closed,
            write_errors: record_loss.write_errors,
            last_rise_ms: None,
        },
        doctor_findings: doctor_findings.unwrap_or_default(),
    }
}

fn pool_snapshot(pool: PoolEligibility) -> PoolSnapshot {
    PoolSnapshot {
        pool: pool.pool,
        configured: pool.configured,
        eligible: pool.eligible,
    }
}

/// A target's circuit as the list reads it. A circuit is open from the trip
/// until a request succeeds through it: a lapsed window (`HalfOpenReady`) and
/// a half-open probe in flight have served nothing yet, so both stay open and
/// read as retrying. The open time is the first opening, which a failed probe
/// does not move.
fn route_snapshot(target: RouteTargetStatus, now_ms: i64) -> RouteSnapshot {
    let gate = &target.gate;
    let circuit_open = gate.circuit != CircuitPhase::Closed;
    let retrying = gate.circuit == CircuitPhase::HalfOpenReady || gate.half_open_probe_in_flight;
    RouteSnapshot {
        open_since_ms: gate
            .first_opened_elapsed
            .filter(|_| circuit_open)
            .map(|elapsed| now_ms.saturating_sub(duration_ms(elapsed))),
        state_key: target.state_key,
        provider_entry: target.provider_name,
        account: target.account,
        last_outcome: target.gate.last_outcome,
        circuit_open,
        retrying: circuit_open && retrying,
    }
}

/// The key of the item the list names each of `targets` under, by runtime
/// state key, given the credential state of each account a target names: the
/// key [`cause_key_for_route`] reads off the same route and account
/// snapshots a list read takes. A route nothing names is absent.
pub(super) fn route_cause_keys(
    now_ms: i64,
    targets: &[RouteTargetStatus],
    credentials: &BTreeMap<String, AccountCredential>,
) -> BTreeMap<String, String> {
    let inputs = AttentionInputs {
        now_ms,
        routes: targets
            .iter()
            .cloned()
            .map(|target| route_snapshot(target, now_ms))
            .collect(),
        accounts: credentials
            .iter()
            .map(|(account, credential)| credential_only_snapshot(account, credential))
            .collect(),
        ..AttentionInputs::default()
    };
    inputs
        .routes
        .iter()
        .filter_map(|route| {
            cause_key_for_route(&inputs, &route.state_key).map(|key| (route.state_key.clone(), key))
        })
        .collect()
}

/// An account snapshot carrying only its credential state, the one account
/// fact a route's cause depends on.
fn credential_only_snapshot(account: &str, credential: &AccountCredential) -> AccountSnapshot {
    AccountSnapshot {
        account: account.to_string(),
        display: String::new(),
        credential: credential_state(Some(credential)),
        fix: None,
        remediation: None,
        refresh_failure: None,
        poll_failure: None,
        windows: Vec::new(),
        billing: Billing::Unknown,
        billing_fresh: false,
    }
}

/// An account's credential as the builder reads it. An account no built
/// target names carries no mark the router could hold, so nothing is known
/// against it: it raises no credential item, and its poll and window
/// conditions are still listed. So is a failing refresh, unless the item of
/// a model that did not load names it.
fn credential_state(credential: Option<&AccountCredential>) -> CredentialState {
    credential.map_or(CredentialState::Usable, |credential| credential.condition)
}

/// `provider_entry (login_label)`, or the bare entry with no label.
fn display_of(identity: &AccountIdentity) -> String {
    match &identity.login_label {
        Some(label) => format!("{} ({label})", identity.provider_entry),
        None => identity.provider_entry.clone(),
    }
}

/// The account's current run of failed usage polls. Only a recorded run
/// counts: an account the poll skips, does not read or has switched off has
/// no run, so it has no poll failure.
fn poll_failure(poll: Option<&PollStateSnapshot>, account: &str) -> Option<PollFailure> {
    let seat = poll?.seats.iter().find(|seat| seat.account == account)?;
    Some(PollFailure {
        since_ms: seat.failure_since_ms?,
        last_result: seat.last_result.map(str::to_string),
    })
}

/// The reading-derived half of an account snapshot: its windows, billing
/// state and whether that billing is fresh. An account with no reading has no
/// windows and unknown, never fresh, billing.
fn reading_parts(reading: Option<AccountReading>) -> (Vec<WindowSnapshot>, Billing, bool) {
    reading.map_or((Vec::new(), Billing::Unknown, false), |reading| {
        (
            reading.windows.iter().map(window_snapshot).collect(),
            reading.billing,
            reading.billing_fresh,
        )
    })
}

fn window_snapshot(window: &AccountWindow) -> WindowSnapshot {
    WindowSnapshot {
        length_secs: window.window.length_secs,
        scope: window.window.scope.clone(),
        used: window.window.used,
        stale: window.stale,
        reset_ms: window.window.reset.map(epoch_ms),
    }
}

const fn driver_snapshot(drivers: DriverReads) -> DriverSnapshot {
    DriverSnapshot {
        refresh_running: counts_as_running(drivers.refresh, drivers.uptime),
        poll_running: counts_as_running(drivers.poll, drivers.uptime),
    }
}

/// Whether a seat driver counts as running. Its health reads not running
/// both before its task starts and after it stops, so one that has never
/// swept counts as starting until the start-up grace has passed; one that
/// swept and then stopped is stopped at once.
const fn counts_as_running(health: SeatDriverHealthSnapshot, uptime: Duration) -> bool {
    health.running
        || (health.last_sweep_ms.is_none() && uptime.as_millis() < DRIVER_START_GRACE.as_millis())
}

/// `at` in epoch milliseconds, negative before the epoch, saturating.
fn epoch_ms(at: SystemTime) -> i64 {
    match at.duration_since(UNIX_EPOCH) {
        Ok(after) => duration_ms(after),
        Err(before) => duration_ms(before.duration()).saturating_neg(),
    }
}

fn duration_ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The daemon facts a read copies.
struct DaemonReads {
    poll_state: Option<UsagePollState>,
    refresh_driver: SeatDriverHealthSnapshot,
    poll_driver: SeatDriverHealthSnapshot,
    record_loss: LedgerHealth,
}

impl DaemonReads {
    fn of(state: &StatusState) -> Self {
        Self {
            poll_state: state.daemon_meta.usage_poll_state().cloned(),
            refresh_driver: state.daemon_meta.seat_driver(),
            poll_driver: state.daemon_meta.usage_poll_driver(),
            record_loss: state.usage_health.ledger_health(),
        }
    }
}

/// One read's sources and the ticket that orders it against every other read
/// of the daemon's list. The router snapshot and the daemon facts are both
/// taken inside the ticketed sample, so a read's ticket orders all of them.
fn read_sources(
    state: &StatusState,
    doctor_findings: Option<Vec<Finding>>,
) -> (SampleTicket, AttentionSources) {
    let attention = &state.attention;
    attention.memory.sample_with(|| {
        let view = state.router.view();
        let daemon = DaemonReads::of(state);
        sample_sources(&view, daemon, attention.started, doctor_findings)
    })
}

/// Read every router source from one snapshot at one pinned instant: the
/// monotonic half of the account readings' stamp anchors every elapsed age.
fn sample_sources(
    view: &StatusRouterView,
    daemon: DaemonReads,
    started: Instant,
    doctor_findings: Option<Vec<Finding>>,
) -> AttentionSources {
    let stamp = ObservationStamp::now();
    let now = stamp.monotonic();
    let now_ms = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
    let identities = view.account_identities();
    let fixes = identities
        .iter()
        .map(|(account, identity)| (account.to_string(), view.seat_fix(&identity.provider_entry)))
        .collect();
    AttentionSources {
        now_ms,
        pools: view.pool_eligibility(now),
        targets: view.route_targets(now),
        load_failures: view.load_failures(),
        request_limits: view.request_limits(now),
        credentials: view.account_credentials((now, now_ms)),
        identities,
        fixes,
        readings: view.account_readings(&stamp),
        poll: daemon
            .poll_state
            .as_ref()
            .map(|state| view.usage_poll_snapshot(state)),
        refresh_failures: view.refresh_failures().clone(),
        drivers: DriverReads {
            refresh: daemon.refresh_driver,
            poll: daemon.poll_driver,
            uptime: now.saturating_duration_since(started),
        },
        managed_accounts: view.managed_accounts().len(),
        record_loss: daemon.record_loss,
        doctor_findings,
    }
}

/// The panel for the standalone route: gathers its own no-network doctor
/// report first, then builds the list from it.
pub(super) async fn build(state: &Arc<StatusState>) -> Panel<AttentionPanel> {
    #[cfg(test)]
    state.test_hooks.hold_before_gather.pass().await;
    let began = state.attention.doctor_gather_began();
    let doctor_read = super::doctor::report_fail_findings(state, began).await;
    build_with_doctor(state, doctor_read).await
}

/// The panel over doctor Fail findings the caller already holds, with the
/// gather that built them (`None` when it could build no report), so a
/// caller that built the doctor panel in the same request does not gather a
/// second report.
pub(super) async fn build_with_doctor(
    state: &Arc<StatusState>,
    doctor_read: Option<(Vec<Finding>, DoctorGather)>,
) -> Panel<AttentionPanel> {
    let (doctor_findings, doctor) = match doctor_read {
        Some((findings, gather)) => (Some(findings), DoctorRead::Current(gather)),
        None => (None, DoctorRead::Unavailable),
    };
    #[cfg(test)]
    state.test_hooks.hold_before_sample.pass().await;
    let sampled = Arc::clone(state);
    let panel = guard_panel(
        &state.builder_capacity,
        SCHEMA_VERSION,
        codes::DB_UNAVAILABLE,
        move || {
            let (ticket, sources) = read_sources(&sampled, doctor_findings);
            #[cfg(test)]
            futures::executor::block_on(sampled.test_hooks.hold_before_reconcile.pass());
            let as_of = utc_rfc3339(sources.now_ms);
            let data = sampled.attention.build_read(ticket, doctor, sources);
            Panel::available(SCHEMA_VERSION, as_of, data)
        },
    )
    .await;
    state.observability.attention.record(&panel);
    panel
}

pub(super) async fn handler(State(state): State<Arc<StatusState>>) -> Json<Panel<AttentionPanel>> {
    Json(build(&state).await)
}

#[cfg(test)]
pub(super) mod fixture;
#[cfg(test)]
#[path = "attention_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "attention_wire_tests.rs"]
mod wire_tests;

#[cfg(test)]
#[path = "attention_order_wire_tests.rs"]
mod order_wire_tests;

#[cfg(test)]
#[path = "attention_retrying_tests.rs"]
mod retrying_tests;

#[cfg(test)]
#[path = "attention_outcome_tests.rs"]
mod outcome_tests;
