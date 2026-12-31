//! Read-only `/status` family.
//!
//! Every route here returns a [`Panel`] envelope (or, for the `/status`
//! aggregate, a map of them). All but one are GETs; `/status/query` answers the
//! `QUERY` method instead, since it carries a request body. The surface is
//! deliberately read-only: [`StatusState`] carries only read handles, so a
//! status handler is structurally incapable of mutating the router, the usage
//! ledger, or the request-forwarding seam. Each panel is built through
//! `guard_panel`, which degrades a failing data source to a single unavailable
//! panel rather than a 500 or a process crash.
//!
//! [`status_router`] is merged into the serve process behind the
//! status-subtree-only middleware in [`crate::server::status_gate`] (a
//! `Host` allowlist + a bounded-concurrency load-shed) and, whenever the
//! bind requires it (tokens configured or a non-loopback bind), behind the
//! same listener auth layer as `/v1/*`; token-less loopback keeps the
//! zero-auth dev path. `/v1/*` inherits none of the status-only middleware.

mod accounts;
mod attention;
mod attention_memory;
pub(crate) mod builder_probe;
mod config;
mod daemon_meta;
mod doctor;
mod fidelity_log;
mod field_verdict_log;
mod health;
#[cfg(test)]
mod learned_seed;
mod models;
mod page;
#[cfg(test)]
mod panel_fixtures;
mod problems;
#[cfg(test)]
pub(crate) mod production_source;
mod query;
mod router_view;
#[cfg(test)]
pub(crate) mod test_hooks;
mod types;
#[cfg(test)]
mod ui_case_fixtures;
mod usage;
mod usage_health;
mod wire_check_rows;

use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use arc_swap::ArcSwap;
use axum::extract::State;
use axum::routing::{any, get};
use axum::{Json, Router as AxumRouter};
use parking_lot::Mutex;
use routectl_router::ActivationState;
use routectl_router::prices::PriceBook;
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError as TryAcquire};

use crate::config_folder::LegacyConfigDir;

pub use health::SCHEMA_VERSION as HEALTH_SCHEMA_VERSION;
pub use types::{Panel, now_utc_rfc3339, utc_rfc3339, vocabulary};

/// Re-exported for the assembled-daemon sidecar in `crate::server`, which drains
/// these off a daemon-scoped observer. `cfg(test)` like the observer itself.
#[cfg(test)]
pub(crate) use field_verdict_log::FidelityEvent;

pub use daemon_meta::DaemonMeta;

#[cfg(test)]
pub(crate) use attention::fixture::populated_attention;

pub use page::page_router;

use crate::server::AppState;
use crate::server::capability_rebuild::WarmReport;
use crate::server::status_gate::STATUS_MAX_INFLIGHT;
use daemon_meta::DaemonMetaHandle;
use router_view::{StatusRouterHandle, UnpinnedPricer};

/// Capacity for the blocking panel builders, sized to [`STATUS_MAX_INFLIGHT`].
///
/// The Tower concurrency gate cannot express this. Its permit lives inside the
/// RESPONSE FUTURE, so a client that aborts mid-request releases it while the
/// `spawn_blocking` builder that request already started keeps running --
/// capacity reads as free while detached blocking scans pile up. A permit taken
/// from here is MOVED into the blocking closure instead, so it is released by
/// the blocking work ending, never by the request future or the `JoinHandle`
/// being dropped.
///
/// Waiting on it cannot deadlock. Tower admits at most [`STATUS_MAX_INFLIGHT`]
/// requests, and an admitted request holds at most ONE builder permit at a time
/// (the `/status` aggregate awaits its six panels sequentially, in
/// `status_aggregate`), so there is no hold-and-wait edge to close a cycle
/// with. In the uncancelled steady state it is therefore never contended; it
/// blocks only in the case it exists for, a permit still held by a detached
/// builder from a cancelled request. That case DELAYS the next builder, it does
/// not shed it: shedding would need a panel-level reason code the wire does not
/// have.
///
/// One instance per [`StatusState`], i.e. one per serve process -- the same
/// scope as the single subtree-wide semaphore the Tower gate installs.
pub struct BuilderCapacity(Arc<Semaphore>);

impl Default for BuilderCapacity {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(STATUS_MAX_INFLIGHT)))
    }
}

impl BuilderCapacity {
    /// Take one builder permit without waiting.
    ///
    /// This is NOT a shed path -- [`guard_panel`] falls through to
    /// [`acquire`](Self::acquire) on [`TryAcquire::NoPermits`] and waits. It
    /// exists only to split the uncontended fast path (the whole steady state)
    /// from the contended one, so the contended path is observable at the
    /// instant it is taken rather than inferred from an absence.
    fn try_acquire(&self) -> Result<OwnedSemaphorePermit, TryAcquire> {
        Arc::clone(&self.0).try_acquire_owned()
    }

    /// Take one builder permit, waiting for capacity.
    ///
    /// `None` means the semaphore was closed. Nothing closes it, but the result
    /// is matched by value rather than unwrapped: the release profile is
    /// `panic = "abort"`, so a reachable panic on the serve path would take the
    /// whole daemon -- including the live proxy -- with it. The caller degrades
    /// a `None` to an unavailable panel carrying an existing reason code.
    async fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.0).acquire_owned().await.ok()
    }

    #[cfg(test)]
    fn available_permits(&self) -> usize {
        self.0.available_permits()
    }
}

/// Shared state for the `/status` family. Carries ONLY read handles: the
/// live `Router` (behind a read-only facade, `StatusRouterHandle`) and the
/// activation inventory (behind its `ArcSwap`), plus the resolved paths a
/// panel builder needs to open the usage ledger or re-read the config file.
/// It never carries a usage writer handle or the MITM seam nonce, and the raw
/// `Router` is unreachable from a panel submodule (the facade exposes only
/// read methods), so no status handler can mutate state, dial an upstream, or
/// touch raw config.
pub struct StatusState {
    /// Live routing surface behind a read-only facade; `router.view()` once
    /// per panel build. The raw `Arc<ArcSwap<Router>>` is private to
    /// `StatusRouterHandle`, so a panel can reach only its read methods.
    pub router: StatusRouterHandle,
    /// Live auto-activation inventory.
    pub activation: Arc<ArcSwap<ActivationState>>,
    /// Resolved usage-ledger path, read once at construction from the live
    /// config so a Router hot-swap never changes it out from under a build.
    pub usage_db_path: PathBuf,
    /// Resolved config-file path, when serving from a real on-disk config.
    pub config_path: Option<PathBuf>,
    /// The refreshed price table file, shared with [`AppState`]. Read once per
    /// priced request through [`Self::pricer`].
    pub prices: Arc<PriceBook>,
    /// Process-level daemon facts (bound address, binary version, last
    /// config-load instant, last rejected reload, seat driver health) behind
    /// a read-only facade, read by the config, doctor and health panels.
    pub daemon_meta: DaemonMetaHandle,
    /// Per-panel availability + shed-count tracking. Each panel build
    /// records its outcome here; an availability edge logs a single
    /// transition line (never per poll).
    pub observability: PanelObservability,
    /// Cancellation-survivable capacity for the blocking panel builders. A
    /// permit is moved INTO each `spawn_blocking` closure by `guard_panel`, so
    /// it is released by the blocking work ending -- not by a cancelled
    /// request's future dropping. See [`BuilderCapacity`].
    pub builder_capacity: BuilderCapacity,
    /// The one-permit gate `/status/query` reads the ledger under, apart from
    /// [`Self::builder_capacity`] so a long query read never holds a permit
    /// the GET panels need. See [`query::LedgerReadGate`].
    ledger_read: query::LedgerReadGate,
    /// Read-only view of the usage writer's shared health counters, for the
    /// writer-health and capability-write reads the doctor and health panels
    /// report.
    ///
    /// A COUNTERS facade, never the writer's producer handle: that handle can
    /// enqueue rows, so a status handler holding one would be structurally capable
    /// of writing -- and a lexical guard in this module's tests refuses its type
    /// name in every status source for exactly that reason. This carries the same
    /// shared `Arc` the writer holds and exposes only reads, which is what lets the
    /// health reads exist without weakening the contract above.
    pub usage_health: usage_health::UsageHealthView,
    /// Read-only view of the problem list; the store behind it, which can add
    /// to the list, is unreachable from a panel.
    pub problems: problems::ProblemsView,
    /// The needs-attention list's per-daemon memory (first-seen ages and
    /// recovered items), reconciled on every attention read.
    attention: Arc<attention::AttentionState>,
    /// The change gate on the shared fidelity INFO line, held for the daemon's
    /// lifetime so an unchanged snapshot is not re-emitted on every poll.
    fidelity_gate: Arc<field_verdict_log::FidelityGate>,
    /// What the boot capability warm did; fixed at construction.
    warm_report: WarmReport,
    /// The old config folders the doctor panel lists, read from the
    /// environment once at daemon start; none unless the daemon set them.
    legacy_config_dirs: Vec<LegacyConfigDir>,
    /// Test-only observation and failure-injection seams for THIS daemon's status
    /// surface. Absent from every release build -- see [`test_hooks`].
    #[cfg(test)]
    pub(crate) test_hooks: test_hooks::StatusTestHooks,
}

impl StatusState {
    /// Build from the running [`AppState`]. Clones the read handles and reads
    /// the usage-ledger path from the currently-installed config.
    pub fn from_app(
        app: &AppState,
        config_path: Option<PathBuf>,
        daemon_meta: Arc<DaemonMeta>,
    ) -> Self {
        let usage_db_path = app.router.load().config.usage.db_path.clone();
        let usage_health =
            usage_health::UsageHealthView::new(std::sync::Arc::clone(app.usage.counters()));
        Self {
            router: StatusRouterHandle::new(app.router.clone())
                .with_daemon_meta(Arc::clone(&daemon_meta)),
            activation: app.activation.clone(),
            usage_db_path,
            config_path,
            prices: Arc::clone(&app.prices),
            daemon_meta: DaemonMetaHandle::new(daemon_meta),
            observability: PanelObservability::default(),
            builder_capacity: BuilderCapacity::default(),
            ledger_read: query::LedgerReadGate::default(),
            usage_health,
            problems: problems::ProblemsView::new(Arc::clone(&app.problems)),
            attention: Arc::new(attention::AttentionState::new()),
            fidelity_gate: Arc::default(),
            warm_report: WarmReport::not_run(),
            legacy_config_dirs: Vec::new(),
            #[cfg(test)]
            test_hooks: test_hooks::StatusTestHooks::default(),
        }
    }

    /// A pricer over the live config, its price tables read when the
    /// caller pins it: one snapshot of each for the caller's whole request.
    pub fn pricer(&self) -> UnpinnedPricer {
        self.router.pricer(Arc::clone(&self.prices))
    }

    /// Record the boot capability warm's report. A post-construction setter
    /// for the same reason as `with_test_hooks`: callers that never ran a
    /// warm keep the `not_run` default without touching `from_app`.
    #[must_use]
    pub(crate) const fn with_warm_report(mut self, report: WarmReport) -> Self {
        self.warm_report = report;
        self
    }

    /// The boot capability warm's report.
    pub const fn warm_report(&self) -> &WarmReport {
        &self.warm_report
    }

    /// Record the old config folders the doctor panel lists. A setter for the
    /// same reason as [`Self::with_warm_report`].
    #[must_use]
    pub(crate) fn with_legacy_config_dirs(mut self, dirs: Vec<LegacyConfigDir>) -> Self {
        self.legacy_config_dirs = dirs;
        self
    }

    /// The old config folders the doctor panel lists.
    pub(crate) fn legacy_config_dirs(&self) -> &[LegacyConfigDir] {
        &self.legacy_config_dirs
    }

    /// Install this daemon's test-only status seams.
    ///
    /// A post-construction setter rather than a `from_app` parameter, so the
    /// production constructor's signature is identical in both builds -- every
    /// other caller of `from_app` (the panel unit tests, the route-inventory
    /// guards) stays untouched, and a release build has no way to reach this.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_test_hooks(mut self, hooks: test_hooks::StatusTestHooks) -> Self {
        self.test_hooks = hooks;
        self
    }
}

/// Per-panel availability + shed-count scaffold. Each [`PanelCounters`]
/// tracks its panel's last-seen availability and logs a single line on
/// every availability EDGE (available<->unavailable), never per poll -- a
/// steady 2-5s poll loop against a panel that stays unavailable emits at
/// most one line.
pub struct PanelObservability {
    pub usage: PanelCounters,
    pub health: PanelCounters,
    pub config: PanelCounters,
    pub doctor: PanelCounters,
    pub query: PanelCounters,
    pub accounts: PanelCounters,
    pub attention: PanelCounters,
    pub models: PanelCounters,
    pub problems: PanelCounters,
    /// The `/status/query` series mode. Tracked apart from `query` because a
    /// series read fails on its own terms (a wider GROUP BY over a larger temp
    /// b-tree), and one shared detector would let a healthy aggregate poll mask
    /// a consistently failing series poll.
    pub query_series: PanelCounters,
}

impl Default for PanelObservability {
    fn default() -> Self {
        Self {
            usage: PanelCounters::new("usage"),
            health: PanelCounters::new("health"),
            config: PanelCounters::new("config"),
            doctor: PanelCounters::new("doctor"),
            query: PanelCounters::new("status_query"),
            accounts: PanelCounters::new("accounts"),
            attention: PanelCounters::new("attention"),
            models: PanelCounters::new("models"),
            problems: PanelCounters::new("problems"),
            query_series: PanelCounters::new("status_query_series"),
        }
    }
}

/// `tracing` target for status panel availability transitions. One target
/// per module so an operator can filter the status surface's log lines.
const OBSERVABILITY_TARGET: &str = "routectl::status";

/// A panel's availability, tracked for edge detection. `Unknown` is the
/// pre-first-observation state, so the very first build is itself an edge
/// (a fresh install missing its usage DB logs one line, not a per-poll
/// repeat).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Availability {
    Unknown,
    Available,
    Unavailable,
}

impl Availability {
    const fn as_u8(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::Available => 1,
            Self::Unavailable => 2,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Available,
            2 => Self::Unavailable,
            _ => Self::Unknown,
        }
    }
}

/// Availability scaffold for a single panel: the last observed
/// availability edge, the last instant it produced data, and how many
/// times it has been served unavailable.
pub struct PanelCounters {
    /// Panel name, emitted as a structured field on a transition line.
    name: &'static str,
    /// Last observed availability (see [`Availability`]), swapped
    /// atomically so exactly ONE concurrent poll observes a given edge.
    availability: AtomicU8,
    last_available: Mutex<Option<String>>,
    shed_count: AtomicU64,
}

impl PanelCounters {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            availability: AtomicU8::new(Availability::Unknown.as_u8()),
            last_available: Mutex::new(None),
            shed_count: AtomicU64::new(0),
        }
    }

    /// Record a build outcome: stamp `last_available` on a live panel, or
    /// bump the shed counter on an unavailable one, then log ONCE if this
    /// build flipped the panel's availability. The atomic swap makes the
    /// edge fire for exactly one concurrent caller, so a poll loop never
    /// spams. The `parking_lot::Mutex` has no poisoning, so the stamp
    /// always lands.
    fn record<T>(&self, panel: &Panel<T>) {
        let now = if panel.unavailable.is_none() {
            if let Some(as_of) = panel.as_of.as_ref() {
                *self.last_available.lock() = Some(as_of.clone());
            }
            Availability::Available
        } else {
            self.shed_count.fetch_add(1, Ordering::Relaxed);
            Availability::Unavailable
        };
        let prev = Availability::from_u8(self.availability.swap(now.as_u8(), Ordering::Relaxed));
        // Known, accepted limitation: under concurrent polls of the SAME panel
        // the swap serializes the edges but the subsequent `log_transition`
        // calls can interleave, so a rapid flap may log its transition lines
        // out of chronological order. This is a diagnostic-log artifact only --
        // the served panel data is unaffected -- so it is left as-is rather
        // than paying for generation-CAS ordering machinery.
        if prev != now {
            self.log_transition(now, panel.unavailable.as_deref());
        }
    }

    /// Log a single availability edge. An edge into a degraded source (busy,
    /// unreadable, timed out, wrong schema, a failed build) is WARN; an edge
    /// into an expected absence (no usage DB yet, no config path bound) and
    /// every edge back to available are DEBUG, so a fresh install stays quiet.
    /// Only the fixed reason `code` is logged, never a path, secret, or raw
    /// error.
    fn log_transition(&self, now: Availability, code: Option<&str>) {
        let code = code.unwrap_or("unknown");
        match now {
            Availability::Unavailable if is_expected_absence(code) => tracing::debug!(
                target: OBSERVABILITY_TARGET,
                panel = self.name,
                code,
                "status panel became unavailable",
            ),
            Availability::Unavailable => tracing::warn!(
                target: OBSERVABILITY_TARGET,
                panel = self.name,
                code,
                "status panel became unavailable",
            ),
            Availability::Available => tracing::debug!(
                target: OBSERVABILITY_TARGET,
                panel = self.name,
                "status panel became available",
            ),
            Availability::Unknown => {}
        }
    }
}

/// Whether an unavailable `code` names data that does not exist yet rather
/// than a source that failed. Any other code, including one added later, is a
/// degradation an operator should see.
fn is_expected_absence(code: &str) -> bool {
    matches!(
        code,
        vocabulary::codes::NO_DATA | vocabulary::codes::NO_CONFIG_PATH
    )
}

/// Panic-isolation wrapper every panel builder runs through. A status panel
/// is best-effort: a broken data source degrades that one panel to
/// unavailable, never a 500 and never a process crash. This maps three
/// outcomes to an unavailable panel carrying `code`:
///   - the builder panics (caught via `catch_unwind`),
///   - the `spawn_blocking` join itself fails,
///   - the builder-capacity semaphore is closed (never happens; matched by
///     value rather than unwrapped so no reachable panic reaches the daemon).
///
/// The builder runs on a blocking worker because real panel sources do
/// synchronous I/O (open the usage ledger, re-read the config file).
///
/// One capacity permit is taken on the async side and MOVED into the blocking
/// closure, so it is held for the builder's whole run and released only when
/// the blocking work ends -- on normal return, on error return, and (in unwind
/// builds) on panic. Dropping the response future or the `JoinHandle` does NOT
/// release it, because the permit lives inside the already-queued blocking
/// task. That is the property that keeps a cancelled request from freeing
/// capacity while its detached builder runs on. See [`BuilderCapacity`].
pub(super) async fn guard_panel<T, F>(
    capacity: &BuilderCapacity,
    schema_version: u32,
    code: &'static str,
    builder: F,
) -> Panel<T>
where
    T: Send + 'static,
    F: FnOnce() -> Panel<T> + Send + 'static,
{
    // Captured on the async side: a blocking worker inherits no task-locals.
    // Compiles away entirely outside test builds.
    let probe = builder_probe::current();
    // Match by value: a closed semaphore degrades to an unavailable panel, it
    // never unwraps into a panic on the serve path (`panic = "abort"`).
    let permit = match capacity.try_acquire() {
        Ok(permit) => permit,
        Err(TryAcquire::NoPermits) => {
            // Contended: every builder permit is held (in practice only by a
            // detached builder from a cancelled request). Signal the gate so a
            // test can observe the delay deterministically, then WAIT -- this is
            // a delay, never a shed.
            builder_probe::capacity_exhausted(&probe);
            match capacity.acquire().await {
                Some(permit) => permit,
                None => return Panel::unavailable(schema_version, code),
            }
        }
        Err(TryAcquire::Closed) => return Panel::unavailable(schema_version, code),
    };
    run_blocking_panel(permit, schema_version, code, builder).await
}

/// The blocking half of [`guard_panel`], for a caller that took its permit
/// from a pool of its own: run `builder` on a blocking worker under
/// `catch_unwind`, holding `permit` until the blocking work ends. A panic or a
/// failed join degrades to an unavailable panel carrying `code`.
pub(super) async fn run_blocking_panel<T, F>(
    permit: OwnedSemaphorePermit,
    schema_version: u32,
    code: &'static str,
    builder: F,
) -> Panel<T>
where
    T: Send + 'static,
    F: FnOnce() -> Panel<T> + Send + 'static,
{
    let probe = builder_probe::current();
    builder_probe::submitted(&probe);
    let joined = tokio::task::spawn_blocking(move || {
        // The permit is owned here, so it drops when this closure exits by any
        // path -- return, error, or (in unwind builds) panic -- and never when
        // a cancelled request drops the future or the join handle.
        let _permit = permit;
        builder_probe::park(&probe);
        panic::catch_unwind(AssertUnwindSafe(builder))
    })
    .await;
    match joined {
        Ok(Ok(panel)) => panel,
        _ => Panel::unavailable(schema_version, code),
    }
}

/// The typed sub-router for the `/status` family. Every panel path is GET-only;
/// a non-GET request to one gets a 405 from axum's method router.
///
/// `/status/query` is the ONE carve-out: it answers the `QUERY` method, which
/// axum's `MethodFilter` cannot express, so it registers with `any()` and its
/// handler guards the method itself (405 for everything but `QUERY`). The
/// carve-out is route-scoped -- `QUERY` against any other status path is still
/// a 405.
pub fn status_router() -> AxumRouter<Arc<StatusState>> {
    AxumRouter::new()
        .route("/status", get(status_aggregate))
        .route("/status/usage", get(usage::handler))
        .route("/status/health", get(health::handler))
        .route("/status/config", get(config::handler))
        .route("/status/doctor", get(doctor::handler))
        .route("/status/accounts", get(accounts::handler))
        .route("/status/attention", get(attention::handler))
        .route("/status/models", get(models::handler))
        .route("/status/problems", get(problems::handler))
        .route("/status/query", any(query::handler))
}

/// The `/status` aggregate: composes six GET panels into one envelope.
///
/// The usage panel is not one of them: it is served at `/status/usage` only.
///
/// Each panel is an INDEPENDENT envelope carrying its own `schema_version`,
/// `as_of`, and availability -- there is deliberately no outer envelope
/// version. This is push-ready by construction: a future push event is the
/// same per-panel shape keyed by panel name, so the wire contract does not
/// change when one arrives.
#[derive(Debug, Serialize)]
struct StatusAggregate {
    panels: AggregatePanels,
}

#[derive(Debug, Serialize)]
struct AggregatePanels {
    health: Panel<health::HealthPanel>,
    config: Panel<config::ConfigPanel>,
    doctor: Panel<doctor::DoctorPanel>,
    accounts: Panel<accounts::AccountsPanel>,
    attention: Panel<attention::AttentionPanel>,
    models: Panel<models::ModelsPanel>,
}

async fn status_aggregate(State(state): State<Arc<StatusState>>) -> Json<StatusAggregate> {
    // Compose the six guarded builders SEQUENTIALLY: each spawns its own
    // `spawn_blocking` job, so awaiting them one at a time keeps a single
    // admitted request to at most ONE in-flight blocking builder. That is what
    // makes `STATUS_MAX_INFLIGHT` name a single unit -- admitted requests and
    // in-flight builders are then numerically identical. A concurrent join
    // would fan one admitted request into six blocking jobs, so the cap would
    // admit up to six times as many builders as requests. Each builder still
    // isolates its own source failure / panic through `guard_panel`, and these
    // are the SAME builders the per-panel endpoints call -- no divergent second
    // mapping.
    //
    // The health and doctor panels BOTH carry the fidelity surface, so exactly one
    // of them emits its INFO line for this request: two identical snapshots per poll
    // would make a reader counting lines read double the poll rate, and the two
    // lines would carry different timestamps while describing one moment.
    //
    // ONE request-scoped CLAIM rather than a pre-assigned emitter. Each builder
    // attempts it and the first to reach the logger wins, so a builder whose panel
    // degraded to unavailable never reaches it and its sibling still satisfies the
    // observability floor for this request. A pre-assigned emitter could not: if IT
    // failed, the request emitted nothing at all. Suppression is about the LOG ONLY
    // -- both panels' data is built in full either way.
    let emission = field_verdict_log::FidelityEmission::shared();
    let health = health::build_with_emission(&state, emission.clone()).await;
    let config = config::build(&state).await;
    #[cfg(test)]
    state.test_hooks.hold_before_gather.pass().await;
    let began = state.attention.doctor_gather_began();
    let (doctor, gather) = doctor::build_gathered(&state, emission, began).await;
    let accounts = accounts::build(&state).await;
    // The attention list reads the Fail findings of the report the doctor panel
    // just built: a second no-network gather would not fit the aggregate's
    // reserve. An unavailable doctor panel gives it no findings, which it
    // reports as doctor coverage `unavailable`.
    let doctor_read = doctor
        .data
        .as_ref()
        .map(doctor::DoctorPanel::fail_findings)
        .zip(gather);
    let attention = attention::build_with_doctor(&state, doctor_read).await;
    let models = models::build(&state).await;
    Json(StatusAggregate {
        panels: AggregatePanels {
            health,
            config,
            doctor,
            accounts,
            attention,
            models,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use routectl_router::{Config, Router};
    use serde_json::Value;
    use tower::ServiceExt;

    fn test_state() -> Arc<StatusState> {
        let router = Router::new(Arc::new(Config::default()));
        let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
        Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()))
    }

    /// The GET-only panel paths. `/status/query` is deliberately absent: it
    /// owns the QUERY-method carve-out and is covered by its own tests.
    const STATUS_PATHS: &[&str] = &[
        "/status",
        "/status/usage",
        "/status/health",
        "/status/config",
        "/status/doctor",
        "/status/accounts",
        "/status/attention",
        "/status/models",
        "/status/problems",
    ];

    #[tokio::test]
    async fn get_succeeds_and_non_get_returns_405() {
        for path in STATUS_PATHS {
            let app = status_router().with_state(test_state());
            let get_resp = app
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(*path)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(get_resp.status(), StatusCode::OK, "GET {path}");

            // "QUERY" is in the rejected set so the /status/query carve-out is
            // pinned as ROUTE-SCOPED: registering `any()` on one path must
            // never widen the method surface of its siblings.
            for method in ["POST", "PUT", "DELETE", "PATCH", "QUERY"] {
                let app = status_router().with_state(test_state());
                let resp = app
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(*path)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::METHOD_NOT_ALLOWED,
                    "{method} {path} must be 405 (GET-only route)"
                );
            }
        }
    }

    /// Guards the read-only contract: no status source may name the mutation
    /// / over-coupling surfaces. A future handler that reaches for a usage
    /// writer, an activation delta, a breaker force-open, the MITM seam
    /// nonce, provider-state construction, or the router config type (the
    /// import shape a raw config serialize would need) trips this. The
    /// dispatch tokens (`.complete(`, `.stream(`, `.dispatch`) and the raw
    /// `router.config` field access are the secondary tripwire behind the
    /// structural facade ([`router_view`]): the facade already makes a raw
    /// `&Router` unreachable from a panel, and these tokens catch a
    /// regression that tried to route around it. `router_view.rs` (the facade
    /// itself, the one file that could widen the public read surface) is
    /// scanned too, but with an ADJUSTED set: it legitimately names
    /// `Arc<Router>` as a private field and reads `router.config` INSIDE the
    /// derive, so those are not forbidden there; instead the facade is guarded
    /// against a NEW leak-capable method -- a raw-router / arc-router return, a
    /// `config` accessor, or a dispatch wrapper. Tokens are built by
    /// concatenation and only the pre-test slice of each file is scanned, so
    /// this test's own text never triggers a false positive.
    #[test]
    fn forbidden_tokens_absent_from_status_sources() {
        // Coupling / mutation / dispatch tokens forbidden in EVERY status
        // source, panels and facade alike.
        let common: Vec<String> = vec![
            format!("{}{}", "Usage", "Writer"),
            format!("{}{}", "Usage", "Handle"),
            format!("{}{}", "Activation", "Delta"),
            format!("{}{}", "force_open", "_breaker"),
            format!("{}{}", "mitm_seam", "_nonce"),
            format!("{}{}", "Provider", "State"),
            format!("{}{}", "routectl_router::", "Config"),
            format!("{}{}", ".complete", "("),
            format!("{}{}", ".stream", "("),
            format!("{}{}", ".dis", "patch"),
            // What adds to the problem list, and what it is added from.
            format!("{}{}", "note_", "ended"),
            format!("{}{}", "Sight", "ing"),
            format!("{}{}", "Problem", "Report"),
        ];

        // Panels additionally must never touch the raw `router.config` field;
        // the facade reads it legitimately inside `effective_view`, so this is
        // panel-only.
        let mut panel_forbidden = common.clone();
        panel_forbidden.push(format!("{}{}", "router", ".config"));

        // Only the read-only view may name the store it reads.
        let view_forbidden = panel_forbidden.clone();
        panel_forbidden.push(format!("{}{}", "Problem", "Store"));

        // The facade is additionally guarded against widening its read surface
        // with a raw-router / arc-router return or a config accessor -- adding
        // any of these ships a leak-capable method and fails here.
        let mut facade_forbidden = common.clone();
        facade_forbidden.push(format!("{}{}", "-> &", "Router"));
        facade_forbidden.push(format!("{}{}{}", "-> Arc<", "Router", ">"));
        facade_forbidden.push(format!("{}{}", "fn ", "config"));
        // The shared registry handle is the reload coordinator's write seam;
        // the facade reads the learned layer through the snapshot delegates.
        facade_forbidden.push(format!("{}{}", "learned_", "registry"));

        let scans: &[(&str, &str, &[String])] = &[
            ("mod.rs", include_str!("mod.rs"), &panel_forbidden),
            (
                "builder_probe.rs",
                include_str!("builder_probe.rs"),
                &panel_forbidden,
            ),
            ("page.rs", include_str!("page.rs"), &panel_forbidden),
            ("types.rs", include_str!("types.rs"), &panel_forbidden),
            ("usage.rs", include_str!("usage.rs"), &panel_forbidden),
            ("query.rs", include_str!("query.rs"), &panel_forbidden),
            ("health.rs", include_str!("health.rs"), &panel_forbidden),
            ("accounts.rs", include_str!("accounts.rs"), &panel_forbidden),
            (
                "attention.rs",
                include_str!("attention.rs"),
                &panel_forbidden,
            ),
            ("models.rs", include_str!("models.rs"), &panel_forbidden),
            ("problems.rs", include_str!("problems.rs"), &view_forbidden),
            (
                "attention_memory.rs",
                include_str!("attention_memory.rs"),
                &panel_forbidden,
            ),
            ("config.rs", include_str!("config.rs"), &panel_forbidden),
            ("doctor.rs", include_str!("doctor.rs"), &panel_forbidden),
            (
                "fidelity_log.rs",
                include_str!("fidelity_log.rs"),
                &panel_forbidden,
            ),
            (
                "field_verdict_log.rs",
                include_str!("field_verdict_log.rs"),
                &panel_forbidden,
            ),
            (
                "usage_health.rs",
                include_str!("usage_health.rs"),
                &panel_forbidden,
            ),
            (
                "daemon_meta.rs",
                include_str!("daemon_meta.rs"),
                &panel_forbidden,
            ),
            (
                "router_view.rs",
                include_str!("router_view.rs"),
                &facade_forbidden,
            ),
        ];
        for (name, src, forbidden) in scans {
            let production = production_source::production_source(src);
            for token in *forbidden {
                assert!(
                    !production.contains(token.as_str()),
                    "forbidden token `{token}` present in status source {name}"
                );
            }
        }
    }

    /// The price book is read (a stat, and a reparse when the file changed)
    /// only inside each builder's blocking closure: the async side of a
    /// config, doctor or query build hands the book or an unpinned pricer
    /// into the call that moves it to a blocking worker (`guard_panel`, or
    /// `run_blocking_panel` for the query's own gate) and never reads it. Each
    /// file's text before that call must name no book read; the reads after it
    /// are the positive control.
    #[test]
    fn the_price_book_is_read_only_inside_the_blocking_builder() {
        let reads = book_read_tokens();
        let builders = [
            ("config.rs", include_str!("config.rs"), "guard_panel"),
            ("query.rs", include_str!("query.rs"), "run_blocking_panel"),
            ("doctor.rs", include_str!("doctor.rs"), "guard_panel"),
        ];
        for (name, src, entry) in builders {
            let production = production_source::production_source(src);
            let split = production
                .find(&format!("{entry}("))
                .unwrap_or_else(|| panic!("{name} builds under {entry}"));
            let (before, after) = production.split_at(split);
            for read in &reads {
                assert!(
                    !before.contains(read.as_str()),
                    "{name} reads the price book (`{read}`) before the blocking builder"
                );
            }
            if name != "doctor.rs" {
                assert!(
                    reads.iter().any(|read| after.contains(read.as_str())),
                    "control: {name} reads the book inside its builder"
                );
            }
        }
    }

    /// The price-book read forms the guards scan for: a method call on the
    /// book (`.current()`), on an unpinned pricer (`.pin()`), and the
    /// path-qualified calls that take the book as an argument.
    fn book_read_tokens() -> [String; 4] {
        [
            format!("{}{}", ".current", "()"),
            format!("{}{}", ".pin", "()"),
            format!("{}{}", "PriceSnapshot::", "pin"),
            format!("{}{}", "PriceBook::", "current"),
        ]
    }

    /// The span of `UnpinnedPricer::pin`'s body in `production`: from the
    /// opening brace after its signature to the matching close.
    fn unpinned_pin_body(production: &str) -> std::ops::Range<usize> {
        let imp = production
            .find(&format!("{}{}", "impl Unpinned", "Pricer {"))
            .expect("router_view defines the unpinned pricer");
        let sig = imp
            + production[imp..]
                .find(&format!("{}{}", "pub fn pin", "(self)"))
                .expect("the unpinned pricer has a pin method");
        let open = sig + production[sig..].find('{').expect("pin has a body");
        let mut depth = 0usize;
        for (offset, ch) in production[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return open..open + offset + 1;
                    }
                }
                _ => {}
            }
        }
        panic!("pin body is unterminated");
    }

    /// Each book read in `production` that falls outside `body`.
    fn book_reads_outside(production: &str, body: &std::ops::Range<usize>) -> Vec<String> {
        let reads = book_read_tokens();
        reads
            .iter()
            .flat_map(|read| {
                production
                    .match_indices(read.as_str())
                    .filter(|(idx, _)| !body.contains(idx))
                    .map(|(idx, _)| format!("{read} at byte {idx}"))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// The query pricer reads the book only inside `UnpinnedPricer::pin`, the
    /// one call the query builder makes on its blocking worker. Control: the
    /// pin body itself reads the book.
    #[test]
    fn the_query_pricer_reads_the_book_only_inside_unpinned_pin() {
        let production = production_source::production_source(include_str!("router_view.rs"));
        let body = unpinned_pin_body(production);

        assert_eq!(book_reads_outside(production, &body), Vec::<String>::new());
        assert!(
            production[body.clone()].contains(&format!("{}{}", "PriceSnapshot::", "pin")),
            "control: the pin body reads the book"
        );
    }

    /// Each read form the query-pricer guard scans for is found when planted
    /// outside `UnpinnedPricer::pin`, once per plant.
    #[test]
    fn a_book_read_planted_outside_unpinned_pin_is_found_in_every_form() {
        let production = production_source::production_source(include_str!("router_view.rs"));
        let rows = [
            (
                "method_current",
                format!("let _ = b.{}{};", "current", "()"),
            ),
            ("method_pin", format!("let _ = p.{}{};", "pin", "()")),
            (
                "snapshot_pin_path",
                format!("let _ = {}{}(b);", "PriceSnapshot::", "pin"),
            ),
            (
                "book_current_path",
                format!("let _ = {}{}(&b);", "PriceBook::", "current"),
            ),
        ];
        for (name, read) in rows {
            let planted = format!(
                "{production}\nfn stray(b: Arc<PriceBook>, p: UnpinnedPricer) {{ {read} }}\n"
            );
            assert_eq!(
                book_reads_outside(&planted, &unpinned_pin_body(&planted)).len(),
                1,
                "{name}: a planted read outside the pin body is found"
            );
        }
    }

    /// The builder permit is released on the NON-success exits too, so a panel
    /// that fails repeatedly cannot leak capacity a poll at a time until the
    /// status surface wedges.
    ///
    /// Success is covered by every other test in this module (they would all
    /// hang at the fourth build otherwise). This pins the two that a naive
    /// implementation gets wrong:
    ///   - an ERROR return, i.e. a builder that returns an unavailable panel;
    ///   - a PANIC, which unwinds THROUGH the permit rather than returning past
    ///     it.
    ///
    /// Scope note on the panic case: it holds under `debug_assertions` only, and
    /// proves that an unwind drops the permit. It does NOT -- and cannot --
    /// prove release-build panic recovery: the release profile is
    /// `panic = "abort"`, so a panicking builder there takes the process, and
    /// permit accounting is moot because restart reconstructs all state.
    #[tokio::test]
    async fn builder_permit_is_released_on_error_and_on_unwinding_panic() {
        let capacity = BuilderCapacity::default();
        let all = capacity.available_permits();
        assert_eq!(all, STATUS_MAX_INFLIGHT);

        let errored: Panel<u32> = guard_panel(&capacity, 1, vocabulary::codes::DB_BUSY, || {
            Panel::unavailable(1, vocabulary::codes::DB_UNAVAILABLE)
        })
        .await;
        assert_eq!(errored.unavailable.as_deref(), Some("db_unavailable"));
        assert_eq!(
            capacity.available_permits(),
            all,
            "an unavailable panel must return its builder permit"
        );

        #[cfg(debug_assertions)]
        {
            let panicked: Panel<u32> =
                guard_panel(&capacity, 1, vocabulary::codes::DB_UNAVAILABLE, || {
                    panic!("data source blew up")
                })
                .await;
            assert_eq!(panicked.unavailable.as_deref(), Some("db_unavailable"));
            assert_eq!(
                capacity.available_permits(),
                all,
                "an unwinding builder must drop its permit on the way out"
            );
        }

        // Capacity is genuinely reusable afterwards, not merely counted back:
        // STATUS_MAX_INFLIGHT more builders run without blocking.
        for _ in 0..STATUS_MAX_INFLIGHT {
            let ok: Panel<u32> = guard_panel(&capacity, 1, vocabulary::codes::NO_DATA, || {
                Panel::available(1, now_utc_rfc3339(), 1)
            })
            .await;
            assert_eq!(ok.data, Some(1));
        }
        assert_eq!(capacity.available_permits(), all);
    }

    /// The status-target events `record` emits for `panel`.
    fn transition_events(
        counters: &PanelCounters,
        panel: &Panel<u32>,
    ) -> Vec<routectl_testkit::CapturedEvent> {
        routectl_testkit::capture_events(|| counters.record(panel))
            .into_iter()
            .filter(|event| event.target == OBSERVABILITY_TARGET)
            .collect()
    }

    /// An availability edge logs once at a level set by its code: a degraded
    /// source is WARN, an expected absence and a recovery are DEBUG. A second
    /// identical poll is not an edge and logs nothing.
    #[test]
    fn a_panel_edge_logs_once_at_the_level_its_code_names() {
        use tracing::Level;
        use vocabulary::codes;
        struct Row {
            name: &'static str,
            prior: Option<Panel<u32>>,
            panel: Panel<u32>,
            level: Level,
        }
        let first = |name, code: &str, level| Row {
            name,
            prior: None,
            panel: Panel::unavailable(1, code),
            level,
        };
        let available = || Panel::available(1, now_utc_rfc3339(), 7_u32);
        let rows = [
            first("db_busy", codes::DB_BUSY, Level::WARN),
            first("db_unavailable", codes::DB_UNAVAILABLE, Level::WARN),
            first("query_timeout", codes::QUERY_TIMEOUT, Level::WARN),
            first("config_unavailable", codes::CONFIG_UNAVAILABLE, Level::WARN),
            first("doctor_unavailable", codes::DOCTOR_UNAVAILABLE, Level::WARN),
            first("schema_mismatch", codes::SCHEMA_MISMATCH, Level::WARN),
            first("no_data", codes::NO_DATA, Level::DEBUG),
            first("no_config_path", codes::NO_CONFIG_PATH, Level::DEBUG),
            Row {
                name: "first_available",
                prior: None,
                panel: available(),
                level: Level::DEBUG,
            },
            Row {
                name: "recovered_from_db_busy",
                prior: Some(Panel::unavailable(1, codes::DB_BUSY)),
                panel: available(),
                level: Level::DEBUG,
            },
        ];
        for Row {
            name,
            prior,
            panel,
            level,
        } in rows
        {
            let counters = PanelCounters::new("usage");
            if let Some(prior) = prior {
                counters.record(&prior);
            }

            let edge = transition_events(&counters, &panel);
            let repeat = transition_events(&counters, &panel);

            assert_eq!(edge.len(), 1, "{name}: one line on the edge");
            assert_eq!(edge[0].level, level, "{name}: level");
            assert_eq!(edge[0].field("panel"), Some("usage"), "{name}: panel");
            assert_eq!(
                edge[0].field("code"),
                panel.unavailable.as_deref(),
                "{name}: code"
            );
            assert!(repeat.is_empty(), "{name}: a repeat poll logs nothing");
        }
    }

    #[test]
    fn available_panel_clears_unavailable_and_sets_as_of() {
        let panel = Panel::available(3, "2026-07-15T00:00:00Z".to_string(), 42u32);
        assert_eq!(panel.schema_version, 3);
        assert_eq!(panel.as_of.as_deref(), Some("2026-07-15T00:00:00Z"));
        assert_eq!(panel.data, Some(42));
        assert!(panel.unavailable.is_none());
    }

    #[test]
    fn unavailable_panel_clears_data_and_as_of() {
        let panel = Panel::<u32>::unavailable(3, vocabulary::codes::NO_DATA);
        assert!(panel.data.is_none());
        assert!(panel.as_of.is_none());
        assert_eq!(panel.unavailable.as_deref(), Some("no_data"));
    }

    #[test]
    fn panels_serialize_to_snake_case_wire_shape() {
        let available = serde_json::to_value(Panel::available(
            1,
            "2026-07-15T00:00:00Z".to_string(),
            7u32,
        ))
        .unwrap();
        assert_eq!(available["schema_version"], 1);
        assert_eq!(available["as_of"], "2026-07-15T00:00:00Z");
        assert_eq!(available["data"], 7);
        assert_eq!(available["unavailable"], Value::Null);

        let unavailable = serde_json::to_value(Panel::<u32>::unavailable(
            1,
            vocabulary::codes::DB_UNAVAILABLE,
        ))
        .unwrap();
        assert_eq!(unavailable["schema_version"], 1);
        assert_eq!(unavailable["as_of"], Value::Null);
        assert_eq!(unavailable["data"], Value::Null);
        assert_eq!(unavailable["unavailable"], "db_unavailable");
    }

    #[tokio::test]
    async fn guard_isolates_panic() {
        let capacity = BuilderCapacity::default();
        let panicked: Panel<u32> =
            guard_panel(&capacity, 1, vocabulary::codes::DB_UNAVAILABLE, || {
                panic!("data source blew up");
            })
            .await;
        assert_eq!(panicked.unavailable.as_deref(), Some("db_unavailable"));
        assert!(panicked.data.is_none());

        let ok: Panel<u32> = guard_panel(&capacity, 1, vocabulary::codes::NO_DATA, || {
            Panel::available(1, now_utc_rfc3339(), 5)
        })
        .await;
        assert_eq!(ok.data, Some(5));
        assert!(ok.unavailable.is_none());
    }

    /// PANIC ISOLATION: the aggregate composes four guarded builders
    /// with sequential awaits. A panic in ONE builder degrades only that panel
    /// to unavailable; the builders after it still run and build normally, the
    /// one before it keeps its value, and no panic escapes. Exercises the exact
    /// sequential shape via a panicking test double, with the panicking builder
    /// in the MIDDLE so both the before- and after-it cases are covered.
    #[tokio::test]
    async fn sequential_composition_isolates_a_panicking_panel() {
        async fn ok_panel(capacity: &BuilderCapacity, value: u32) -> Panel<u32> {
            guard_panel(capacity, 1, vocabulary::codes::DB_UNAVAILABLE, move || {
                Panel::available(1, now_utc_rfc3339(), value)
            })
            .await
        }
        async fn panicking_panel(capacity: &BuilderCapacity) -> Panel<u32> {
            guard_panel(capacity, 1, vocabulary::codes::DB_UNAVAILABLE, || {
                panic!("panel source blew up")
            })
            .await
        }

        let capacity = BuilderCapacity::default();
        let a = ok_panel(&capacity, 2).await;
        let panicked = panicking_panel(&capacity).await;
        let b = ok_panel(&capacity, 3).await;
        let c = ok_panel(&capacity, 4).await;

        assert_eq!(panicked.unavailable.as_deref(), Some("db_unavailable"));
        assert!(panicked.data.is_none());
        assert!(panicked.as_of.is_none());
        assert_eq!(a.data, Some(2));
        assert_eq!(b.data, Some(3));
        assert_eq!(c.data, Some(4));
        assert!(a.unavailable.is_none());
    }

    /// `GET /status` over a daemon with a bound config path, as its JSON body.
    async fn aggregate_body(status: StatusState) -> Value {
        use axum::body::to_bytes;

        let app = status_router().with_state(Arc::new(status));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A status state with a minimal on-disk config, so the doctor panel
    /// reaches its builder, plus the temp dir keeping that path alive.
    fn state_with_config_path() -> (StatusState, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().unwrap();
        let config_path = dir.path().join("config.toml");
        std::fs::write(
            &config_path,
            format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION),
        )
        .unwrap();
        let router = Router::new(Arc::new(Config::default()));
        let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
        let status = StatusState::from_app(&app, Some(config_path), DaemonMeta::for_test());
        (status, dir)
    }

    /// The aggregate carries exactly these panels. The usage panel is not
    /// among them: it is served at `/status/usage` alone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_aggregate_carries_exactly_six_panels_and_no_usage() {
        let (status, _dir) = state_with_config_path();

        let json = aggregate_body(status).await;

        let keys: std::collections::BTreeSet<&str> = json["panels"]
            .as_object()
            .expect("the aggregate carries a panel map")
            .keys()
            .map(String::as_str)
            .collect();
        let expected: std::collections::BTreeSet<&str> = [
            "health",
            "config",
            "doctor",
            "accounts",
            "attention",
            "models",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected);
    }

    /// PARTIAL FAILURE, plus the no-outer-version contract. The health
    /// builder fails while the other panels succeed: `GET /status` is HTTP
    /// 200, the health panel is unavailable, the others are available, each
    /// panel carries its OWN `schema_version`, and there is no outer envelope
    /// version field.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn aggregate_partial_failure_isolates_an_unavailable_panel() {
        let (status, _dir) = state_with_config_path();
        let (hooks, _events) = test_hooks::StatusTestHooks::observing_with_failing_health();
        let status = status.with_test_hooks(hooks);

        let json = aggregate_body(status).await;

        // No OUTER envelope version -- only the per-panel map.
        assert!(
            json.get("schema_version").is_none(),
            "aggregate must not carry an outer schema_version"
        );
        let panels = &json["panels"];

        // Health sheds to a code-only unavailable panel.
        assert_eq!(panels["health"]["unavailable"], "db_unavailable");
        assert!(panels["health"]["data"].is_null());
        assert!(panels["health"]["as_of"].is_null());
        assert_eq!(panels["health"]["schema_version"], 10);

        // The siblings are available and untouched.
        for name in ["config", "doctor", "accounts", "attention", "models"] {
            assert!(
                panels[name]["unavailable"].is_null(),
                "{name} panel should be available"
            );
            assert!(
                !panels[name]["data"].is_null(),
                "{name} panel should carry data"
            );
        }
        // Each panel carries its OWN schema_version.
        assert_eq!(panels["config"]["schema_version"], 7);
        assert_eq!(panels["doctor"]["schema_version"], 35);
        assert_eq!(panels["accounts"]["schema_version"], 2);
        assert_eq!(panels["attention"]["schema_version"], 1);
        assert_eq!(panels["models"]["schema_version"], 2);
    }
}
