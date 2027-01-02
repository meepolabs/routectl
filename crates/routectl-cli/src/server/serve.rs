//! Listener bind, axum router build, serve loop, and bounded drain.
//!
//! The serve path spawns the background usage poll whenever a credential
//! store opens, which sends each due managed login's token to its vendor. In
//! a test build (unit or integration) that client resolves no host name
//! (`usage_poll::client::network_fence`), so no daemon a test boots can poll a
//! vendor, whatever logins and models its fixture holds.

use std::path::PathBuf;
use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::Router as AxumRouter;
use axum::serve::ListenerExt as _;
use routectl_auth::{MemoryStore, OAuthStore, SecretRef, SecretRefProblem, SecretStore};
use routectl_core::{Error, Result, sanitize_for_log};
use routectl_router::{ActivationState, Config, Router};
use routectl_usage::{
    CHANNEL_CAPACITY, OpenError, QueueAtDeadline, ShutdownOutcome, UsageDb, UsageHandle,
    UsageWriter,
};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::handlers;
use crate::nodelay::send_at_once;

use super::auth::{self, TokenSet};
use super::config_load::compute_max_body_bytes;
use super::reload::{ActivationTrigger, apply_activation, spawn_reload_pipeline};
use super::reload_shutdown::await_reload_tasks;
use super::router_build::{build_router_from_config, log_advisory_warnings};
use super::{
    AppState, CompositeStore, calibration_rebuild, capability_rebuild, check_bind_safety,
    request_id, status_gate,
};

/// Bind a TCP listener, then serve. Exposes the bound address for tests.
///
/// `config_path`, when `Some`, is the resolved on-disk path of the
/// config file. The file-watch coordinator uses it to pick up edits
/// without a restart. `None` disables the config half of the watcher
/// (tests that build a `Config` in-memory have no path to watch).
pub async fn serve(
    config: Arc<Config>,
    host: &str,
    port: u16,
    unsafe_public: bool,
    config_path: Option<PathBuf>,
) -> Result<()> {
    check_bind_safety(host, unsafe_public)?;

    let addr = format!("{host}:{port}");
    let listener = TcpListener::bind(&addr)
        .await
        .map_err(|e| Error::Internal(format!("bind {addr}: {e}")))?;

    serve_on_listener(config, listener, config_path).await
}

/// Format the one-line startup cache-policy banner from the two policy
/// switches. Pure so it can be unit-tested without booting a server.
pub(super) fn cache_policy_banner(auto_emit_top_level: bool, reduction: bool) -> String {
    format!(
        "cache policy: auto-emit top-level breakpoint {}, context reduction {}",
        if auto_emit_top_level {
            "enabled"
        } else {
            "disabled"
        },
        if reduction { "enabled" } else { "disabled" },
    )
}

/// Serve on an already-bound listener. `config_path` follows the same
/// semantics as `serve`: `Some(path)` installs the file-watch + SIGHUP
/// coordinator; `None` skips the config-half of the watcher (the
/// credentials half still wires when the OAuth arm is available).
pub async fn serve_on_listener(
    config: Arc<Config>,
    listener: TcpListener,
    config_path: Option<PathBuf>,
) -> Result<()> {
    serve_on_listener_with_secrets(config, listener, config_path, None).await
}

/// `serve_on_listener` with the secret resolver INJECTABLE.
///
/// `secrets: None` is the production path and behaves exactly as before: a
/// `CompositeStore` opened from the default location, whose OAuth arm also
/// drives the credentials half of the file watcher.
///
/// `Some(store)` exists for tests that boot a real server to prove something
/// about CONFIG rather than about credential resolution. Without this seam
/// such a test silently resolves against the real store under
/// `$XDG_CONFIG_HOME`, which makes it pass or fail on which seats the machine
/// running it happens to have logged in -- two migration boot smokes did
/// exactly that, passing on a developer box and failing in CI with
/// `credential_unreadable` on every pool member.
///
/// An injected store gets NO credentials watcher: the watcher exists to
/// notice rotation in the routectl-managed store, and a caller supplying its
/// own resolver is not using that file. Stated here because the difference is
/// invisible at the call site.
pub async fn serve_on_listener_with_secrets(
    config: Arc<Config>,
    listener: TcpListener,
    config_path: Option<PathBuf>,
    secrets: Option<Arc<dyn SecretStore>>,
) -> Result<()> {
    serve_on_listener_with_injected_router(
        config,
        listener,
        config_path,
        secrets,
        Default::default(),
    )
    .await
}

/// The test-only seams one spawned daemon carries, as ONE value.
///
/// Bundled rather than threaded as three parameters, and that shape is what the
/// previous arity drift argues for: the plumbing from the spawn call to
/// `StatusState` crosses four functions, each with a `cfg(test)` and a
/// `cfg(not(test))` arm, and an earlier version of one arm took one parameter fewer
/// -- every test build passed, and only `cargo build --release` caught it. A struct
/// makes a new seam a field rather than eight signature edits.
///
/// `cfg(test)` ONLY, like each seam it carries: a release build cannot construct it,
/// so no deployment can inject a Router, tap its own status events, or force a panel
/// to degrade.
#[cfg(test)]
#[derive(Default)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "the module is private, but this is a \
    test-only seam named from a sibling module tree, so the crate visibility is \
    load-bearing rather than cosmetic -- `pub` would widen it past the crate"
)]
pub(crate) struct DaemonTestSeams {
    /// Replaces the ROUTER BUILD only; everything downstream runs as in production.
    pub(crate) injected_router: Option<routectl_router::Router>,
    /// Receives the live router swap the running daemon serves from.
    pub(crate) router_observer:
        Option<tokio::sync::oneshot::Sender<Arc<ArcSwap<routectl_router::Router>>>>,
    /// Receives the live usage handle the running daemon's own writer is behind.
    ///
    /// A separate seam from the router observer rather than a tuple on it, because
    /// the two answer different questions and a test usually wants one: the router
    /// swap is what the handlers route through, and this is what they PERSIST
    /// through. A test driving the production acknowledgment path needs the daemon's
    /// OWN handle -- one built beside it would write to a different writer, and the
    /// acknowledgment would then be about a ledger the daemon does not read.
    pub(crate) usage_observer: Option<tokio::sync::oneshot::Sender<routectl_usage::UsageHandle>>,
    /// Receives the live confirmation tracker the running daemon's handlers hand
    /// advancements to.
    ///
    /// The DAEMON's own, for the same reason the usage observer exists: an advancement
    /// on a tracker the daemon does not own would not be awaited by its shutdown, so a
    /// test over it would exercise a different lifecycle than production's.
    pub(crate) confirmation_observer:
        Option<tokio::sync::oneshot::Sender<Arc<super::confirmation_advance::ConfirmationTracker>>>,
    /// Observation and failure-injection hooks for this daemon's status surface.
    pub(crate) status_hooks: crate::handlers::status::test_hooks::StatusTestHooks,
    /// Starts the graceful shutdown in place of SIGTERM/SIGINT.
    ///
    /// When present the daemon waits on THIS and installs no OS signal handler at
    /// all. A signal is a process-wide fact: sent from inside the test binary it
    /// reaches every daemon every concurrent test has booted, and one sent before
    /// the daemon's own handler is registered is absorbed by whichever earlier
    /// handler tokio already installed, so the daemon under test never sees it.
    /// A oneshot is per-daemon and level-triggered: a send before the daemon
    /// reaches its serve loop is held, not lost. A dropped sender also counts as
    /// the trigger, so a test that loses its sender cannot leave a daemon running.
    ///
    /// The real signal path is covered against the real binary in a child process
    /// (`tests/serve_shutdown.rs`).
    pub(crate) shutdown: Option<tokio::sync::oneshot::Receiver<()>>,
    /// The routectl-managed credential store the daemon runs on, in place of the
    /// one at the default location, when no resolver is injected.
    ///
    /// Its OAuth arm drives the credentials watcher and both background drivers,
    /// so a test can boot the full managed-store lifecycle without pointing the
    /// process-wide config home anywhere: setting that variable from a running
    /// test is visible to every other thread, and a lapse would open the real
    /// store.
    pub(crate) managed_store: Option<CompositeStore>,
    /// Runs after the router is built and before the credentials file is
    /// watched, so that a test can write the file in between.
    pub(crate) before_watch: Option<Box<dyn FnOnce() + Send>>,
    /// The problem list the daemon fills, in place of one of its own.
    pub(crate) problems: Option<Arc<super::problems::ProblemStore>>,
    /// Ends the graceful shutdown with the tests' own drain, for a test that
    /// reads the ledger after the stop. The production drain gives up after its
    /// deadline and only logs that, so such a test would find rows missing
    /// without the reason; the tests' drain fails the daemon task with it.
    pub(crate) must_drain_usage: bool,
}

/// `serve_on_listener_with_secrets` with the built ROUTER injectable.
///
/// # Why this seam exists, and why it is test-only
///
/// Two of routectl's own safety rules make some behaviors unreachable through a
/// spawned daemon, and the reason is deliberate in both cases: pre-flight refuses a
/// target whose base URL names a LOCAL HOP (a rejection from one is not attributable
/// to an upstream, so a verdict must neither be learned from it nor acted on for it),
/// and probe activation refuses the same targets. Every in-process HTTP mock binds
/// loopback. So a daemon pointed at a mock is a lane where those features are
/// CORRECTLY inert -- and a test asserting over it would pass with the whole pipeline
/// deleted.
///
/// The way out is not to weaken either rule. It is to let a test hand the daemon a
/// Router whose CONFIG carries a remote-looking base URL -- which is what the gates
/// read -- while its resolved provider handle answers in-process. The daemon's own
/// wiring, its listener, its layer stack, its status surface, and the request
/// boundary are then all real; only the transport under the provider is not, and that
/// is the one part these behaviors do not turn on.
///
/// `pub(crate)` under `cfg(test)` ONLY -- not behind a feature, and not `pub`. A
/// caller able to inject a Router could inject one whose config and whose provider
/// disagree, which is precisely the state the attributability rules exist to keep out
/// of a deployment. Behind a feature it would still be reachable by any consumer that
/// enabled it; under `cfg(test)` it exists in no build anyone else can link. That is
/// why the test driving it lives in this crate rather than in `tests/`.
///
/// A default `DaemonTestSeams` is the ordinary path and builds from `config` exactly
/// as before.
#[cfg(test)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "the module is private, but the test \
    sidecar is a sibling module that needs to name this, so the visibility is \
    load-bearing rather than cosmetic"
)]
pub(crate) async fn serve_on_listener_with_injected_router(
    config: Arc<Config>,
    listener: TcpListener,
    config_path: Option<PathBuf>,
    secrets: Option<Arc<dyn SecretStore>>,
    seams: DaemonTestSeams,
) -> Result<()> {
    serve_inner(config, listener, config_path, secrets, seams).await
}

/// The production path. The test-only parameter is present but typed `Option<()>`,
/// so a release build cannot construct it -- while the ONE caller below stays
/// identical in both builds.
///
/// The arity matching the gated arm is what a RELEASE compile checks: an earlier
/// version of this arm took one parameter fewer, every test build passed, and only
/// `cargo build --release` caught the drift.
#[cfg(not(test))]
async fn serve_on_listener_with_injected_router(
    config: Arc<Config>,
    listener: TcpListener,
    config_path: Option<PathBuf>,
    secrets: Option<Arc<dyn SecretStore>>,
    _seams: Option<()>,
) -> Result<()> {
    serve_inner(config, listener, config_path, secrets, None).await
}

/// The whole serve body. One implementation, so the injected and ordinary paths
/// cannot drift.
async fn serve_inner(
    config: Arc<Config>,
    listener: TcpListener,
    config_path: Option<PathBuf>,
    secrets: Option<Arc<dyn SecretStore>>,
    #[cfg(test)] seams: DaemonTestSeams,
    #[cfg(not(test))] _seams: Option<()>,
) -> Result<()> {
    crate::derived_path::require_serve_paths(&config).map_err(|e| Error::Config(e.to_string()))?;
    // Resolved once per process: reloads carry this router's params forward
    // through `carry_over_metrics_from` and never read the variable again.
    let wire_check =
        routectl_router::wire_check_env::resolve_wire_check_params(routectl_core::process_env)
            .map_err(|e| Error::Config(e.to_string()))?;

    #[cfg(test)]
    let DaemonTestSeams {
        injected_router,
        router_observer,
        usage_observer,
        confirmation_observer,
        status_hooks,
        shutdown,
        managed_store,
        before_watch,
        problems,
        must_drain_usage,
    } = seams;

    // Composite resolver: oauth:// refs flow through OAuthStore (the
    // routectl-managed credentials.json), everything else through
    // MemoryStore. Built ONCE up here so the same `Arc<dyn
    // SecretStore>` survives every Router rebuild on hot-reload --
    // hot-swapping the Router would otherwise re-construct the
    // OAuthStore (losing its in-memory cache + per-provider
    // single-flight refresh mutexes) on every config change.
    let (secrets, oauth_store) = match secrets {
        Some(injected) => (injected, None),
        None => {
            #[cfg(test)]
            let composite = match managed_store {
                Some(store) => store,
                None => CompositeStore::open_default().await?,
            };
            #[cfg(not(test))]
            let composite = CompositeStore::open_default().await?;
            let oauth_store = composite.oauth_store();
            if let Some(store) = &oauth_store {
                store.keep_running();
            }
            let secrets: Arc<dyn SecretStore> = Arc::new(composite);
            (secrets, oauth_store)
        }
    };

    // Both security refuses below run BEFORE the router build, which can renew
    // a stored login, and before the ledger-reading warms and the usage writer,
    // so a boot that is going to be refused spends no refresh token, never
    // opens the ledger, never migrates it, and never enqueues a boot tombstone
    // into it. Neither refusal reads anything those produce: one turns on the
    // bound address, the other on the bound address plus the resolved listener
    // tokens.
    let bound = listener
        .local_addr()
        .map_err(|e| Error::Internal(format!("local_addr: {e}")))?;

    let token_set = resolve_listener_tokens(&config).await?;

    // HARD REFUSE, independent of --unsafe-public and independent of
    // listener auth tokens: a non-loopback bind with [mitm] enabled
    // would make the MITM front-proxy an open relay forwarding
    // arbitrary reachable callers' full-scope upstream credentials
    // (e.g. a pooled Anthropic OAuth token) to the real upstream
    // origin. That is a strictly higher stake than the "expose the
    // ingress API without auth" case the check below guards, so this
    // has no override -- unlike --unsafe-public, there is no flag that
    // makes running an MITM open relay a supported configuration.
    if config.mitm.is_some() && !bound.ip().is_loopback() {
        return Err(Error::Config(format!(
            "refusing to start with [mitm] enabled while bound to non-loopback address \
             `{bound}`; the MITM front-proxy would relay arbitrary reachable callers' \
             upstream credentials -- this refusal cannot be overridden with --unsafe-public"
        )));
    }

    // Cross-check: a public bind (post-`--unsafe-public`) without
    // any configured listener tokens is a configuration mistake --
    // the operator's intent to "expose this address" only makes
    // sense alongside auth. Fail fast here rather than running an
    // open server. Loopback binds are exempt because the local-dev
    // workflow relies on token-less loopback access. Use IpAddr
    // semantics on the actually-bound address (covers 127.x.x.x,
    // ::1, ::ffff:127.0.0.1 etc.) instead of re-parsing the host
    // string.
    if !bound.ip().is_loopback() && token_set.is_empty() {
        return Err(Error::Config(format!(
            "refusing to serve on public bind `{bound}` without [server.auth].tokens; \
             configure listener auth before exposing routectl on a non-loopback address"
        )));
    }

    // An injected Router replaces the BUILD only. Everything downstream -- the
    // warms, the writer, the layer stack, the listener, the reload wiring -- runs
    // exactly as it does in production, which is what makes a test over it a test of
    // the assembled daemon rather than of a harness.
    #[cfg(test)]
    let router = match injected_router {
        Some(injected) => injected,
        None => build_first_router(&config, &secrets, oauth_store.as_deref()).await?,
    };
    #[cfg(not(test))]
    let router = {
        let _ = _seams;
        build_first_router(&config, &secrets, oauth_store.as_deref()).await?
    };
    let router = router.with_wire_check_sample_one_in(wire_check.sample_one_in);
    log_advisory_warnings(&config);
    router.log_unusable_seats();

    // The one writable open of this start, which also upgrades the schema. It can
    // wait a minute for another process and then copy and rebuild for longer, so
    // it runs once and its outcome, a failure included, is final until the next
    // start. Nothing below opens the ledger for writing again.
    let opened_ledger = {
        let db_path = config.usage.db_path.clone();
        tokio::task::spawn_blocking(move || routectl_usage::open(db_path))
            .await
            .map_err(|e| Error::Internal(format!("usage db open task failed: {e}")))?
    };

    // One-shot warm of the per-lane token-estimate correction from the usage
    // ledger, on the owned `router` BEFORE it is wrapped in the ArcSwap and
    // bootstrap-only -- NOT on hot-reload, where `carry_over_calibration_from`
    // preserves the live store (re-warming there would clobber fresher live
    // samples with older evidence).
    calibration_rebuild::warm_calibration_from_ledger(&opened_ledger, &router);

    // Start the usage writer BEFORE the capability warm and before building
    // AppState. The writer owns the opened DB for the daemon's lifetime, or
    // reports why it did not open; the returned `UsageHandle` is what the boot
    // capability warm enqueues its fail-closed tombstone through, then it
    // goes onto AppState (outside the ArcSwap, so a Router hot-swap never
    // disturbs it) while the owning `UsageWriter` stays in this scope as the
    // shutdown handle.
    let (usage_handle, usage_writer) = start_usage_writer(&config, opened_ledger);

    // One-shot warm of the learned-capability registry from the usage ledger,
    // on the owned `router` BEFORE it is wrapped in the ArcSwap and
    // bootstrap-only -- NOT on hot-reload, where `carry_over_learned_from`
    // carries the live registry and an address change drops the moved entries.
    // Never fails boot. By the newest tombstone:
    //  - a tombstone of this boot's revision replays the rows after it, except
    //    those learned at another address of their provider entry;
    //  - a missing / unreadable ledger or no tombstone fails closed: nothing
    //    replays, and boot attempts one acknowledged write of a fresh
    //    tombstone stamped this boot's revision through the writer started
    //    just above; a failed write is logged and boot continues;
    //  - a tombstone of an older revision is restated: the rows after it are
    //    read once, and the eligible verdicts and seed clears are committed
    //    past a fresh tombstone in one acknowledged batch before they are
    //    installed;
    //  - a failed restatement (unreadable slice or refused batch) installs
    //    nothing and keeps the old tombstone newest, so the next boot retries.
    //
    // The whole warm -- the synchronous ledger classify, the row read, and the
    // boundary write with its acknowledged wait -- is blocking, so
    // it runs OFF the runtime and is awaited before anything serves. Left on a
    // worker it would stall every task sharing that thread for the duration of
    // a SQLite read plus a transaction, and the boundary wait would block a
    // worker outright.
    let (router, warm_report) = {
        let db_path = config.usage.db_path.clone();
        let usage_for_warm = usage_handle.clone();
        match tokio::task::spawn_blocking(move || {
            let report = capability_rebuild::warm_capability_registry_from_ledger(
                &db_path,
                &router,
                &usage_for_warm,
            );
            (router, report)
        })
        .await
        {
            Ok(warmed) => warmed,
            Err(join_err) => {
                // The warm never fails boot; a panicked warm task means the
                // router value is gone, so this cannot continue.
                return Err(Error::Internal(format!(
                    "capability startup warm task failed: {join_err}"
                )));
            }
        }
    };

    // The bound address is fixed for the process; the config-load stamp lands
    // now (the config in `config` IS the one about to go live) and is
    // re-stamped by the reload coordinator on every later successful load.
    let daemon_meta = Arc::new(crate::handlers::status::DaemonMeta::new(bound.to_string()));
    daemon_meta.stamp_config_loaded();

    let alias_list: Vec<&str> = config.aliases.keys().map(String::as_str).collect();
    tracing::info!(
        addr = %bound,
        aliases = ?alias_list,
        "routectl listening on http://{bound}"
    );

    let auto_emit = config.cache.auto_emit_top_level_breakpoint;
    let reduction = config.reduction.enabled;
    tracing::info!(
        auto_emit_top_level = auto_emit,
        reduction = reduction,
        "{}",
        cache_policy_banner(auto_emit, reduction)
    );

    // Resolve the three runtime log knobs (redact_prompts,
    // trace_body_bytes, trace_headers) from the environment once at
    // server boot so the matching `info` confirmation lines land before
    // any TRACE request fires. Without this, each reader's OnceLock
    // initializes at the first call from a body/header trace helper,
    // which means an operator who set the env var after launch would
    // silently get the wrong policy.
    routectl_core::log_redaction_status();
    routectl_core::log_trace_body_cap_status();
    routectl_core::log_header_trace_status();
    wire_check.log_status();

    let max_body_bytes = compute_max_body_bytes(&config);
    // The capability-persistence health read, installed on the OWNED Router: after
    // the writer exists (its counters are what answer the question) and before
    // publication (the installation is a consuming builder, which is what keeps it
    // at boot rather than behind a shared Arc).
    //
    // Installed HERE and nowhere else. Neither reload path installs its own:
    // `Router::carry_over_learned_from` attaches this one to every replacement,
    // because both generations submit capability events to the one writer and its
    // health is one fact. Every Router built outside this boot -- a library
    // embedder's, a test's -- carries none, which suspends learned pre-flight and
    // is fail safe by construction.
    let router = super::capability_health::install_capability_health(router, &usage_handle);
    // The reading history recorder. Installed on the owned Router too, and once:
    // it lives in the meter store every reload shares.
    let router = super::reading_history::install_reading_recorder(router, &usage_handle);
    // The probe-clear acknowledgement, installed on the same terms as the health
    // read above and carried across every rebuild the same way. It is handed a WEAK
    // reference to the swap it is about to be published into, so each clear is
    // stamped with the revision pair of the router serving at the time rather than
    // the boot router's. Without it a re-check probe never clears a disproved
    // negative: the router reads an absent installation as not durable.
    let router_swap = Arc::new_cyclic(|live| {
        let router =
            super::probe_clear_ack::install_probe_clear_ack(router, &usage_handle, live.clone());
        ArcSwap::from_pointee(router)
    });
    // Publish the LIVE swap to this call's observer, if it was given one.
    //
    // This is what lets an assembled-daemon test drive the router the running daemon
    // is actually serving from -- a probe pass on any other Router would prove
    // nothing about this one. It hands out the same `Arc<ArcSwap<Router>>` the
    // handlers hold, so a reload the daemon performs is visible to the observer too.
    //
    // PER-CALL rather than a process-global slot, and that is not a style choice: a
    // test binary runs its cases concurrently in one process, so a global one-shot is
    // claimed by whichever daemon boots first and every other test then waits on a
    // sender that was already consumed. Measured -- the global shape failed all six
    // cases with a receive error.
    // The confirmation tracker, built HERE rather than beside the purge tracker
    // further down, because the test observer below is handed it: a tracker created
    // after its publication point could not be published at all. Its own type rather
    // than a second use of the purge tracker -- the two have different shutdown
    // contracts (an abandoned purge settlement is ambiguous routing state and triggers
    // terminal shutdown; an abandoned confirmation advance is a dormant verdict the
    // next boot's replay restores), and sharing one would force the looser obligation
    // onto the stricter one.
    let confirmation_advances = Arc::new(super::confirmation_advance::ConfirmationTracker::new());

    #[cfg(test)]
    if let Some(observer) = router_observer {
        // A dropped receiver is fine: the test finished before publication.
        let _ = observer.send(Arc::clone(&router_swap));
    }
    // The daemon's own usage handle, published for the same reason and on the same
    // terms. A test that built its own would be writing to a different writer.
    #[cfg(test)]
    if let Some(observer) = usage_observer {
        let _ = observer.send(usage_handle.clone());
    }
    // The daemon's own confirmation tracker, published on the same terms.
    #[cfg(test)]
    if let Some(observer) = confirmation_observer {
        let _ = observer.send(Arc::clone(&confirmation_advances));
    }

    // Compute the initial activation inventory and SEED its ArcSwap before
    // the reload coordinator spawns, so the first reload-triggered recompute
    // diffs against a populated baseline (not empty) and the startup
    // inventory is observable the moment the listener accepts traffic. The
    // startup diff runs against `ActivationState::default()` (empty), so the
    // initially-activated set surfaces as `trigger=startup` activation
    // events. Infallible: a broken/absent store yields Unresolved entries,
    // never a startup abort.
    let activation_swap = Arc::new(ArcSwap::from_pointee(ActivationState::default()));
    apply_activation(
        &oauth_store,
        &config,
        &activation_swap,
        ActivationTrigger::Startup,
    )
    .await;

    // Generated ONCE per process, regardless of whether `[mitm]` is
    // configured: shared with the ingress admission/capture gates via
    // `AppState` below and, only when the MITM proxy actually starts, with
    // its `MitmCtx` (the sole legitimate stamper of the seam header this
    // nonce guards). See `crate::ingress::MitmSeamNonce`.
    let mitm_seam_nonce = Arc::new(crate::ingress::MitmSeamNonce::generate());

    // Purge settlements are daemon-owned: the tracker is built here, shared with
    // the control route through `AppState`, and closed-and-awaited in the
    // shutdown sequence below BEFORE the writer drains. `ambiguous_settlements`
    // fires when a settlement cannot be accounted for after its batch was
    // admitted, which is terminal -- the daemon then cannot say whether its
    // registry agrees with its ledger for that key.
    let (purge_settlements, mut ambiguous_settlements) =
        crate::server::purge_settlement::SettlementTracker::new();
    let purge_settlements = Arc::new(purge_settlements);

    let conversation_key_salt =
        crate::ingress::conversation_key::load_conversation_key_salt().map(Arc::new);

    let state = Arc::new(AppState {
        router: router_swap.clone(),
        usage: usage_handle.clone(),
        activation: activation_swap.clone(),
        mitm_seam_nonce: mitm_seam_nonce.clone(),
        cc_pin_drift: crate::server::cc_pin_drift::CcPinDriftGuard::new(),
        unread_cache_writes: Arc::default(),
        #[cfg(test)]
        problems: problems.unwrap_or_default(),
        #[cfg(not(test))]
        problems: Arc::default(),
        purge_settlements: Arc::clone(&purge_settlements),
        confirmation_advances: Arc::clone(&confirmation_advances),
        context_anchors: Arc::default(),
        conversation_key_salt,
        prices: Arc::new(crate::commands::pricing::default_price_book()),
    });

    // Wire the file-watch + SIGHUP reload coordinator. Shutdown is
    // shared across the watcher, the SIGHUP listener, and the
    // coordinator task; they all observe the same `watch::Sender`
    // closing when `axum::serve` returns.
    let (shutdown_tx, shutdown_rx) = watch::channel(());

    // The MITM front-proxy listener (when `[mitm]` is configured) joins
    // the SAME shutdown channel as the reload pipeline below, and its
    // `JoinHandle` is folded into `reload_handles` so
    // `await_reload_tasks` waits on it too during graceful shutdown. A
    // startup failure here (cert/CA generation, or the proxy's own port
    // already in use) is logged loudly and does NOT fail `serve_on_listener`
    // -- routectl's own HTTP listener still starts and serves normally,
    // just without the MITM front (a degraded, not down, RC). The
    // earlier non-loopback hard-refuse above is the one MITM startup
    // condition that DOES fail the whole server, because it is a
    // security invariant rather than a resource-availability one.
    let mitm_proxy_handle = match config.mitm.as_ref() {
        Some(mitm) => {
            match start_mitm_proxy(mitm, bound.port(), shutdown_rx.clone(), mitm_seam_nonce).await {
                Ok(handle) => Some(handle),
                Err(error) => {
                    tracing::error!(
                        error = %error,
                        "MITM proxy failed to start; routectl continues to serve without it",
                    );
                    None
                }
            }
        }
        None => None,
    };

    let saved_at_the_end = oauth_store.clone();
    #[cfg(test)]
    if let Some(before_watch) = before_watch {
        before_watch();
    }
    let mut reload_handles = spawn_reload_pipeline(
        config.clone(),
        config_path.clone(),
        oauth_store,
        secrets.clone(),
        router_swap.clone(),
        activation_swap,
        usage_handle,
        shutdown_rx,
        daemon_meta.clone(),
    );
    if let Some(handle) = mitm_proxy_handle {
        reload_handles.push(handle);
    }

    let app = build_axum_router(
        state,
        token_set,
        max_body_bytes,
        config_path.clone(),
        bound,
        daemon_meta,
        warm_report,
        #[cfg(test)]
        status_hooks,
    );

    // An UNACCOUNTED settlement is terminal: after its batch was admitted, the
    // daemon cannot say whether the clear committed, so it cannot say whether its
    // registry agrees with its ledger for that key. Continuing to serve would
    // route on state it cannot account for, so the shutdown channel is flipped
    // and the server stops accepting -- a restart reads the ledger and is
    // authoritative again. Spawned rather than selected inline so the serve loop
    // keeps its existing shape.
    {
        let shutdown_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            if ambiguous_settlements.recv().await.is_some() {
                tracing::error!(
                    "a capability purge settlement could not be accounted for; stopping the \
                     daemon rather than serving on routing state it cannot verify",
                );
                let _ = shutdown_tx.send(());
            }
        });
    }

    #[cfg(test)]
    let shutdown = injected_shutdown_or_signal(shutdown);
    #[cfg(not(test))]
    let shutdown = shutdown_signal();
    let logins = saved_at_the_end.as_deref();
    let serve_result = serve_with_bounded_drain(listener, app, logins, shutdown).await;

    // Graceful-shutdown ordering matters for a clean usage drain. The
    // writer thread exits only when its mpsc channel closes, i.e. when
    // EVERY `UsageHandle` clone (each holding a sender) is dropped and
    // the writer's own sender is closed. Two clones outlive the server
    // loop: the one inside `AppState` (gone with `app`, which the serve
    // future consumed, once every connection task holding a clone of it has
    // ended) and the one the reload coordinator task carries. So:
    //   1. server stopped accepting (above),
    //   2. signal the reload-side tasks to stop,
    //   3. AWAIT them -- a barrier, not a wait: `await_reload_tasks` cancels
    //      and awaits the cancellation of any task that overruns its deadline,
    //      so past this line no reload-side task holds a `UsageHandle` clone,
    //   4. THEN drain.
    //
    // ON THE CLEAN PATH step 3 releases the LAST producer clone, so the drain
    // closes the channel and the writer exits promptly. It is not the only
    // path: when the bounded drain above abandoned in-flight requests at its
    // deadline, the connection tasks still running hold `AppState` clones this
    // sequence cannot reach, and the same is true of any other bounded
    // degradation that leaves work detached. Those shutdowns fall back to the
    // writer's own abandon deadline -- at-most-once durability, as documented
    // on `UsageWriter::shutdown` -- which is the reason that deadline exists
    // and the reason this ordering is a latency property rather than a
    // correctness one.
    let _ = shutdown_tx.send(());
    await_reload_tasks(reload_handles).await;
    drop(router_swap);

    // After the background check, whose save would otherwise compete with it.
    if let Some(store) = saved_at_the_end {
        store.save_before_exit().await;
    }

    // Purge settlements are awaited HERE: after the server stopped accepting (so
    // no new ones start) and BEFORE the writer drains (because each in-flight
    // settlement is waiting on a commit that needs the writer alive). Draining
    // first would strand one holding a lease, leaving the registry and the ledger
    // disagreeing for that key until the next boot.
    purge_settlements
        .close_and_wait(PURGE_SETTLEMENT_DEADLINE)
        .await;

    // Confirmation advancements are awaited in the SAME window and for the same
    // structural reason -- each is waiting on a commit that needs the writer alive --
    // but with a looser obligation: abandoning one loses only an in-memory count the
    // next boot's ledger replay restores, so its deadline is short and a timeout is
    // logged rather than treated as ambiguous state. After the purge settlements
    // because those hold leases and a stalled one must not eat this budget too.
    confirmation_advances
        .close_and_wait(super::confirmation_advance::CONFIRMATION_DEADLINE)
        .await;

    // Drain queued usage rows after the server stops accepting and every
    // producer-side handle is gone. The blocking 5s drain MUST run off a
    // runtime worker, so it is dispatched via spawn_blocking; a JoinError
    // is logged, never panicked on. The writer's own bounded deadline
    // keeps a wedged DB from hanging here.
    #[cfg(test)]
    if must_drain_usage {
        super::test_support::drain_usage_writer_strict(usage_writer).await;
        return serve_result;
    }
    drain_usage_writer(usage_writer).await;

    serve_result
}

/// The router the daemon starts with. A build that fails ends the start, and
/// can have renewed a login by then.
async fn build_first_router(
    config: &Arc<Config>,
    secrets: &Arc<dyn SecretStore>,
    store: Option<&OAuthStore>,
) -> Result<Router> {
    let built = build_router_from_config(config.clone(), secrets.clone()).await;
    if let (Err(_), Some(store)) = (&built, store) {
        store.save_before_exit().await;
    }
    built
}

/// Build and spawn the MITM front-proxy listener from the operator's
/// `[mitm]` config block (bind port and cert dir) and the pinned
/// host/origin pair in `proxy::pin`. `reinject_port` is the routectl HTTP
/// listener's OWN bound port (resolved from `bound.port()` in the
/// caller, never a config value) -- the proxy's re-inject leg targets
/// it. Returns the spawned task's `JoinHandle` on success; every
/// failure mode is a [`crate::proxy::listener::ProxyStartError`] the
/// caller logs and treats as non-fatal (see the call site's comment for
/// why a degraded MITM proxy never crashes the main server).
async fn start_mitm_proxy(
    mitm: &routectl_router::MitmConfig,
    reinject_port: u16,
    shutdown: watch::Receiver<()>,
    seam_nonce: Arc<crate::ingress::MitmSeamNonce>,
) -> std::result::Result<tokio::task::JoinHandle<()>, crate::proxy::listener::ProxyStartError> {
    let proxy_config = mitm_listener_config(mitm, reinject_port, seam_nonce);
    let (listener, acceptor, ctx) = crate::proxy::listener::build_and_bind(proxy_config).await?;
    let listen_addr = listener
        .local_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_default();
    tracing::info!(
        addr = %listen_addr,
        mitm_host = %ctx.mitm_host(),
        "MITM front-proxy listening",
    );
    Ok(crate::proxy::listener::spawn(
        listener, acceptor, ctx, shutdown,
    ))
}

/// The listener inputs for the operator's `[mitm]` block: bind port and
/// cert dir from the block, host and origin from the pinned pair.
fn mitm_listener_config(
    mitm: &routectl_router::MitmConfig,
    reinject_port: u16,
    seam_nonce: Arc<crate::ingress::MitmSeamNonce>,
) -> crate::proxy::listener::ProxyListenerConfig {
    crate::proxy::pin::listener_config(
        mitm.listen_port,
        mitm.cert_dir.clone(),
        reinject_port,
        seam_nonce,
    )
}

/// Start the usage writer over the outcome of this start's ledger open.
/// Never hard-fails: after a failed open the writer is a no-op drain loop.
fn start_usage_writer(
    config: &Config,
    opened: std::result::Result<UsageDb, OpenError>,
) -> (UsageHandle, UsageWriter) {
    UsageWriter::start_opened(opened, CHANNEL_CAPACITY, config.usage.retention_days)
}

/// A writer over a ledger opened here, for tests that boot no daemon.
#[cfg(test)]
pub(super) fn build_usage_writer(config: &Config) -> (UsageHandle, UsageWriter) {
    start_usage_writer(config, routectl_usage::open(&config.usage.db_path))
}

/// How long shutdown waits for in-flight purge settlements.
///
/// A CHOSEN ceiling, not derived from a writer bound: the acknowledged batch has
/// no timeout by design (answering while its transaction can still commit would
/// let a caller act on a boundary state that does not match the ledger), so there
/// is no upstream deadline to size this against. Ten seconds is generous for one
/// SQLite transaction on a healthy database and short enough that a wedged one
/// does not hold shutdown open indefinitely. Exceeding it is reported as the same
/// ambiguity a panic is -- the lease is unsettled either way.
const PURGE_SETTLEMENT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Flush queued usage rows on graceful shutdown. `UsageWriter::shutdown`
/// blocks up to ~5s draining and joining the writer thread, so it must
/// not run on a runtime worker -- dispatch it via `spawn_blocking`. The
/// closing line names how the drain ended; a `JoinError` (the blocking task
/// panicked or was cancelled) is logged, never propagated as a panic.
pub(super) async fn drain_usage_writer(usage_writer: UsageWriter) {
    tracing::info!("draining usage writer before shutdown");
    match tokio::task::spawn_blocking(move || usage_writer.shutdown()).await {
        Ok(outcome) => log_usage_drain_outcome(outcome),
        Err(e) => tracing::error!(error = %e, "usage writer drain task failed"),
    }
}

fn log_usage_drain_outcome(outcome: ShutdownOutcome) {
    match outcome {
        ShutdownOutcome::Drained => tracing::info!("usage writer drained"),
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Empty,
        } => tracing::info!("usage writer stopped at its drain deadline; no queued rows were lost"),
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Abandoned(abandoned),
        } => tracing::warn!(
            abandoned,
            "usage writer stopped at its drain deadline; queued rows were abandoned"
        ),
        ShutdownOutcome::TimedOut {
            queue: QueueAtDeadline::Unknown,
        } => {
            tracing::warn!("usage writer stopped at its drain deadline; queued rows may be lost");
        }
        ShutdownOutcome::Panicked => {
            tracing::error!("usage writer panicked while draining; queued rows were lost");
        }
    }
}

/// Upper bound on how long the graceful drain waits for in-flight
/// requests (notably multi-minute streaming responses) to finish after
/// a SIGTERM/SIGINT before the server returns regardless. axum's
/// `with_graceful_shutdown` has no built-in drain timeout, so a hung
/// upstream stream would otherwise block `serve` from ever returning;
/// this cap guarantees a deploy/restart cannot wedge on one stuck
/// connection.
pub(super) const DRAIN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// Serve `app` on `listener` with a graceful shutdown that drains
/// in-flight requests on SIGTERM/SIGINT, but bounds that drain by
/// `DRAIN_DEADLINE` so a hung upstream cannot block shutdown forever.
///
/// Mechanism: a `watch` channel carries the "signal fired" edge. The
/// shutdown future axum awaits resolves when the channel flips; a
/// separate deadline-watcher future awaits the same flip, then sleeps
/// `DRAIN_DEADLINE`. We `select!` the graceful `serve` future against
/// the deadline watcher, so whichever finishes first wins -- a clean
/// drain (serve returns) or the deadline elapsing (drain abandoned).
/// A renewal of a stored login that is under way when the last request ends is
/// waited for within the same deadline. At the deadline the open requests are
/// given up, and from then on none of them starts one.
/// `watch` (level-triggered) is used over `Notify` (edge-triggered) so
/// the deadline watcher cannot miss the edge by subscribing late.
///
/// `shutdown` is the trigger: `shutdown_signal()` in every non-test build, whose
/// handlers the caller has already registered.
async fn serve_with_bounded_drain(
    listener: TcpListener,
    app: AxumRouter,
    logins: Option<&OAuthStore>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let (signal_tx, mut signal_rx) = watch::channel(false);

    // Owns the shutdown wait. Flips the watch channel on the first
    // SIGTERM/SIGINT, then exits; the watch value stays `true` for any
    // late subscriber (the deadline watcher).
    let mut shutdown_rx = signal_tx.subscribe();
    let stopping = logins.cloned();
    let signal_task = tokio::spawn(async move {
        #[cfg(feature = "test-utils")]
        test_shutdown_wait_delay().await;
        shutdown.await;
        tracing::info!("shutdown signal received (SIGTERM/SIGINT); draining in-flight requests");
        if let Some(logins) = stopping {
            logins.begin_stop();
        }
        let _ = signal_tx.send(true);
    });

    // `into_make_service_with_connect_info` rather than the bare app: the
    // mutating control route refuses a non-loopback PEER, and the peer address
    // is only reachable through this extension. Every other route ignores it;
    // it costs one extension insert per connection.
    let graceful = axum::serve(
        listener.tap_io(|stream| send_at_once(stream)),
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        // Resolve once the channel flips to `true`. `changed()` also
        // returns Err if every sender dropped, which only happens at
        // process teardown -- treat that as "shut down" too.
        let _ = shutdown_rx.changed().await;
    });

    // A renewal that its request has left would lose the new token with the
    // process, so it is waited for after the last request, and not longer.
    let drained = async {
        let result = graceful.await;
        if let (Ok(()), Some(logins)) = (&result, logins) {
            logins.renewals_ended().await;
        }
        result
    };
    let serve_result = tokio::select! {
        result = drained => {
            tracing::info!("graceful drain completed; server stopped");
            result.map_err(|e| Error::Internal(format!("serve: {e}")))
        }
        () = drain_deadline_watcher(&mut signal_rx) => {
            let under_way = logins.map(OAuthStore::give_up_requests).unwrap_or_default();
            tracing::warn!(
                drain_deadline_secs = DRAIN_DEADLINE.as_secs(),
                "graceful drain deadline elapsed; abandoning in-flight requests and stopping",
            );
            if !under_way.is_empty() {
                tracing::warn!(
                    logins = %sanitize_for_log(&under_way.join(", ")),
                    "stopping while a stored login is still being renewed; if its new token is \
                     not saved, the login may need a new sign-in",
                );
            }
            Ok(())
        }
    };

    signal_task.abort();
    serve_result
}

/// Resolve only after the shutdown signal has fired AND
/// `DRAIN_DEADLINE` has subsequently elapsed. Until the signal fires
/// this future never resolves, so the `select!` against the graceful
/// serve future cannot trip the deadline branch during normal operation.
pub(super) async fn drain_deadline_watcher(signal_rx: &mut watch::Receiver<bool>) {
    // Wait for the flip to `true`. If it already flipped, return
    // immediately; otherwise await the next change.
    while !*signal_rx.borrow_and_update() {
        if signal_rx.changed().await.is_err() {
            // All senders dropped without a signal (process teardown);
            // do not arm the deadline.
            std::future::pending::<()>().await;
        }
    }
    tokio::time::sleep(DRAIN_DEADLINE).await;
}

/// The test build's shutdown trigger: the injected one when a test supplied it,
/// otherwise the real signal wait exactly as production runs it.
///
/// An injected trigger REPLACES the signal wait rather than racing it, so a daemon
/// booted with one registers no process-wide signal handler. See
/// `DaemonTestSeams::shutdown`.
#[cfg(test)]
fn injected_shutdown_or_signal(
    injected: Option<tokio::sync::oneshot::Receiver<()>>,
) -> impl Future<Output = ()> + Send + 'static {
    use futures::FutureExt as _;
    use futures::future::Either;

    match injected {
        // `Err` is a dropped sender, which is a trigger too.
        Some(trigger) => Either::Left(trigger.map(|_| ())),
        None => Either::Right(shutdown_signal()),
    }
}

/// Register the SIGTERM and SIGINT handlers NOW and return a future that
/// resolves on the first delivery of either. SIGHUP is deliberately NOT
/// handled here -- it remains the config-reload trigger
/// (`fan_out_reload_triggers`). On non-Unix targets only Ctrl-C is
/// available.
///
/// Registration is eager so the caller can do it before the listener
/// accepts: a signal delivered after this returns is held until the future
/// is polled, while one delivered before any handler exists takes the
/// default action and kills the process without draining usage.
fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    #[cfg(unix)]
    {
        use tokio::signal::unix::SignalKind;

        let sigterm = install_unix_signal(SignalKind::terminate(), "SIGTERM");
        let sigint = install_unix_signal(SignalKind::interrupt(), "SIGINT");
        async move {
            tokio::select! {
                () = recv_or_pending(sigterm) => {}
                () = recv_or_pending(sigint) => {}
            }
        }
    }

    #[cfg(not(unix))]
    {
        let ctrl_c = match tokio::signal::windows::ctrl_c() {
            Ok(stream) => Some(stream),
            Err(e) => {
                tracing::warn!(error = %e, "failed to install Ctrl-C handler");
                None
            }
        };
        async move {
            match ctrl_c {
                Some(mut stream) => {
                    stream.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        }
    }
}

/// A handler that fails to install is logged and its arm never resolves,
/// rather than the failure being treated as an immediate shutdown.
#[cfg(unix)]
fn install_unix_signal(
    kind: tokio::signal::unix::SignalKind,
    name: &'static str,
) -> Option<tokio::signal::unix::Signal> {
    match tokio::signal::unix::signal(kind) {
        Ok(stream) => Some(stream),
        Err(e) => {
            tracing::warn!(error = %e, "failed to install {name} handler");
            None
        }
    }
}

#[cfg(unix)]
async fn recv_or_pending(stream: Option<tokio::signal::unix::Signal>) {
    match stream {
        Some(mut stream) => {
            stream.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

/// Hold back the first poll of the shutdown wait by
/// `ROUTECTL_TEST_SHUTDOWN_WAIT_DELAY_MS`, so an integration test can signal
/// a serving daemon whose wait task has not run yet.
#[cfg(feature = "test-utils")]
async fn test_shutdown_wait_delay() {
    let delay_ms = std::env::var("ROUTECTL_TEST_SHUTDOWN_WAIT_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    if let Some(ms) = delay_ms {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
}

pub(super) async fn resolve_listener_tokens(config: &Config) -> Result<Arc<TokenSet>> {
    let configured = config
        .server
        .auth
        .as_ref()
        .map_or(&[][..], |auth| auth.tokens.as_slice());
    if configured.is_empty() {
        tracing::info!(
            "listener auth off; /v1 serves only requests naming localhost, 127.0.0.1 or [::1]"
        );
        return Ok(Arc::new(TokenSet::default()));
    }

    let resolved = resolve_listener_token_values(configured)
        .await
        .map_err(|e| Error::Config(e.to_string()))?;
    tracing::info!(
        token_count = resolved.len(),
        "listener auth enabled (x-api-key or Authorization: Bearer required)"
    );
    Ok(Arc::new(TokenSet::new(resolved)))
}

/// Why a `[server.auth].tokens` entry cannot serve as a listener token.
#[derive(Debug)]
pub enum ListenerTokenFailure {
    /// The entry is not a secret reference startup accepts.
    Parse(Error),
    /// The reference parsed but its source did not yield a value.
    Resolve(Error),
    /// The source yielded an empty or all-whitespace value.
    Empty,
}

/// The first unusable `[server.auth].tokens` entry, by 1-based position.
#[derive(Debug)]
pub struct ListenerTokenError {
    pub entry: usize,
    pub failure: ListenerTokenFailure,
}

/// The startup wording; the `Resolve` cause names the variable or path, so
/// any surface printing this to a shared stream renders its own line.
impl std::fmt::Display for ListenerTokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let entry = self.entry;
        match &self.failure {
            ListenerTokenFailure::Parse(e) | ListenerTokenFailure::Resolve(e) => {
                write!(f, "[server.auth].tokens entry #{entry}: {e}")
            }
            ListenerTokenFailure::Empty => write!(
                f,
                "[server.auth].tokens entry #{entry}: resolved to an empty token; an empty listener token would disable authentication"
            ),
        }
    }
}

/// Resolve every configured listener token in order, stopping at the first
/// unusable entry. Logs nothing of its own and starts nothing; the store it
/// reads through handles `env://` and `file://` only.
async fn resolve_listener_token_values(
    configured: &[String],
) -> std::result::Result<Vec<String>, ListenerTokenError> {
    each_listener_token(configured, |secret_ref| async move {
        let value = MemoryStore::new()
            .get(&secret_ref)
            .await
            .map_err(ListenerTokenFailure::Resolve)?;
        // An empty (or all-whitespace) resolved token would silently
        // disable listener authentication: TokenSet would hold a value
        // that matches an absent / empty inbound credential. The
        // literal: parse guard cannot see this -- an env:// / file://
        // source can resolve to "" at use-time -- so reject it here by
        // position, never echoing the raw value.
        if value.trim().is_empty() {
            return Err(ListenerTokenFailure::Empty);
        }
        Ok(value)
    })
    .await
}

/// Refuse the first configured listener token startup would refuse, at the
/// same entry, without holding any token value and without logging. A
/// `Resolve` failure carries only the store's fixed validation text.
pub async fn validate_listener_tokens(
    configured: &[String],
) -> std::result::Result<(), ListenerTokenError> {
    each_listener_token(configured, |secret_ref| async move {
        MemoryStore::new()
            .validate(&secret_ref)
            .await
            .map_err(|problem| match problem {
                SecretRefProblem::Empty => ListenerTokenFailure::Empty,
                other => ListenerTokenFailure::Resolve(Error::Auth(other.to_string())),
            })
    })
    .await
    .map(drop)
}

/// The one walk over `[server.auth].tokens` that startup and `config check`
/// share: parse each entry in order and run `step` on it, stopping at the
/// first failure, which is reported by 1-based position.
async fn each_listener_token<T, F, Fut>(
    configured: &[String],
    mut step: F,
) -> std::result::Result<Vec<T>, ListenerTokenError>
where
    F: FnMut(SecretRef) -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, ListenerTokenFailure>>,
{
    let mut out = Vec::with_capacity(configured.len());
    for (i, uri) in configured.iter().enumerate() {
        // Identify the failing entry by position, never by raw value: a
        // `literal:` token (or a bare misconfigured secret) would otherwise
        // land in startup logs verbatim.
        let entry = i + 1;
        let fail = |failure| ListenerTokenError { entry, failure };
        let secret_ref = SecretRef::parse(uri).map_err(|e| fail(ListenerTokenFailure::Parse(e)))?;
        out.push(step(secret_ref).await.map_err(fail)?);
    }
    Ok(out)
}

/// Whether the read-only `/status*` subtree (and the `GET /` dashboard)
/// must sit behind the listener auth layer for this bind: true whenever
/// tokens are configured OR the bind is non-loopback. One decision point,
/// fail-closed by construction -- a no-tokens + non-loopback bind (which
/// the startup invariant at `serve_on_listener` already refuses) still
/// returns true, so status is never served auth-exempt on a public
/// address even if that invariant ever drifts.
pub(super) fn status_requires_auth(token_set: &TokenSet, bound: std::net::SocketAddr) -> bool {
    !token_set.is_empty() || !bound.ip().is_loopback()
}

/// Paths served WITHOUT the listener auth layer, by explicit declaration.
///
/// `/health` is the sole member, deliberately: an external liveness probe
/// on an `--unsafe-public` deployment must be able to reach it without
/// holding a listener token. Its response carries no configuration, usage,
/// or credential data -- but it DOES carry `version`
/// (`CARGO_PKG_VERSION`), so an unauthenticated caller on a public bind
/// learns the exact build. That is accepted: the version is already
/// discoverable from the release artifacts a public deployment was
/// installed from, and a liveness probe that cannot report which build is
/// live is much less useful. Anything beyond `{status, version}` belongs
/// on the auth-gated `/status/health`, not here.
///
/// Together with `AUTH_GATED_ROUTES` this is the router's declared auth
/// inventory. `serve_tests.rs` scans the crate's production sources for
/// every registered path literal and fails on any path missing from both
/// lists, so a new route is unauthenticated only by a conscious edit HERE
/// -- never as a side effect of which builder its `.route()` line landed
/// on. Both lists are `cfg(test)`: nothing on the request path consults
/// them, so the inventory adds zero runtime cost.
#[cfg(test)]
pub(super) const PUBLIC_ROUTES: &[&str] = &["/health"];

/// Paths that MUST sit behind the listener auth layer whenever tokens are
/// configured. Two separately-gated groups, by construction:
///
///   * `/v1/*` -- gated iff the resolved token set is non-empty. With an
///     empty set (the token-less loopback path) the token layer is skipped
///     and the routes sit under `status_gate::ingress_host_guard` instead,
///     which refuses a request naming a host outside the allowlist.
///   * `/`, `/status*` -- gated by `status_requires_auth`, which is
///     strictly WIDER (tokens configured OR a non-loopback bind) and sits
///     under an additional `Host` allowlist. Listed here because the
///     tokens-configured case is exactly the `/v1/*` condition; the extra
///     no-tokens + non-loopback cell is pinned separately by
///     `status_requires_auth_covers_the_four_cells`.
///   * `/control/*` -- the mutating control surface. Gated on exactly the
///     `/v1/*` condition because it sits on the same builder and under the
///     same layer, and it carries no scheme of its own. It is additionally
///     narrower than every other entry here: it refuses a non-loopback PEER
///     outright, so the token-less loopback dev path is the only case where an
///     unauthenticated caller reaches it at all.
#[cfg(test)]
pub(super) const AUTH_GATED_ROUTES: &[&str] = &[
    "/v1/models",
    "/v1/chat/completions",
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/v1/responses",
    "/control/capability/purge",
    "/",
    "/status",
    "/status/usage",
    "/status/health",
    "/status/config",
    "/status/doctor",
    "/status/accounts",
    "/status/attention",
    "/status/models",
    "/status/problems",
    "/status/query",
];

/// Paths served by `build_axum_router` that are deliberately NOT
/// Anthropic-dialect MITM inference traffic, i.e. the complement of
/// `proxy::split::ANTHROPIC_INFERENCE_PATHS` over the served surface.
///
///   * `/health`, `/`, `/status*` -- routectl's own liveness, dashboard
///     and read-only status surface; Claude Code never sends these to
///     `api.anthropic.com`, so they never arrive through the MITM
///     channel.
///   * `/v1/chat/completions`, `/v1/responses` -- direct-client ingress
///     dialects (OpenAI-shaped), not Anthropic-dialect.
///   * `/control/capability/purge` -- routectl's own control surface, reached
///     by the routectl CLI over loopback. Claude Code never sends it to
///     `api.anthropic.com`, so it never arrives through the MITM channel; and
///     re-injecting a mutating route through that seam would give a proxied
///     client a path to it.
///
/// Together with `ANTHROPIC_INFERENCE_PATHS` this partitions the served
/// surface, which is what closes the reverse direction of MITM drift: a
/// new inference route registered in `build_axum_router` without being
/// named in one of the two lists fails
/// `every_registered_route_is_classified_for_the_mitm_split`, so "does
/// this route arrive through the MITM channel?" is answered in the diff
/// instead of relying on a reviewer noticing the omission. `cfg(test)`
/// like the auth inventory: nothing on the request path consults it.
#[cfg(test)]
pub(super) const NON_MITM_INFERENCE_ROUTES: &[&str] = &[
    "/health",
    "/v1/chat/completions",
    "/v1/responses",
    "/control/capability/purge",
    "/",
    "/status",
    "/status/usage",
    "/status/health",
    "/status/config",
    "/status/doctor",
    "/status/accounts",
    "/status/attention",
    "/status/models",
    "/status/problems",
    "/status/query",
];

/// Served paths that MUST observe the inbound client's self-reported
/// Claude Code version (`server::cc_pin_drift`), i.e. every inference
/// entry point a client body arrives on.
///
/// Three of these funnel through `handlers::ingress_handle`, which carries
/// one observation call covering both its complete and stream paths;
/// `/v1/messages/count_tokens` has its own handler and its own call. The
/// point of naming all four rather than trusting the funnel is that the
/// funnel is an implementation detail: a future inference route that does
/// NOT funnel through it would otherwise ship with no signal at all, and
/// nothing would say so.
///
/// Together with [`NON_OBSERVING_ROUTES`] this partitions the served
/// surface, so a new route's author answers "does a client version arrive
/// here?" in their own diff. `cfg(test)` like the sibling inventories:
/// nothing on the request path consults it, so it costs nothing at
/// runtime.
#[cfg(test)]
pub(super) const VERSION_OBSERVING_ROUTES: &[&str] = &[
    "/v1/messages",
    "/v1/messages/count_tokens",
    "/v1/chat/completions",
    "/v1/responses",
];

/// Served paths that deliberately do NOT observe a client version, with
/// the reason each is exempt.
///
///   * `/health`, `/`, `/status*` -- routectl's own liveness, dashboard
///     and read-only status surface. No client body, no client
///     fingerprint; a version read here would be about whatever tool
///     curled the endpoint, not about the traffic routectl proxies.
///   * `/v1/models` -- a catalog listing, not an inference entry point.
///     A client version seen here says nothing about the bytes routectl
///     puts on an inference wire, and observing it would let a poll loop
///     dominate the signal.
///   * `/control/capability/purge` -- an operator control call from the
///     routectl CLI. Its caller is not a proxied LLM client at all, so a
///     version read here would describe the wrong program.
#[cfg(test)]
pub(super) const NON_OBSERVING_ROUTES: &[&str] = &[
    "/health",
    "/v1/models",
    "/control/capability/purge",
    "/",
    "/status",
    "/status/usage",
    "/status/health",
    "/status/config",
    "/status/doctor",
    "/status/accounts",
    "/status/attention",
    "/status/models",
    "/status/problems",
    "/status/query",
];

/// `max_body_bytes` is the effective value from `compute_max_body_bytes`.
/// Private to this module; the only call site is `serve_on_listener`.
///
/// Every path registered below is classified by `PUBLIC_ROUTES` or
/// `AUTH_GATED_ROUTES`; adding a route without classifying it fails a
/// test in `serve_tests.rs`.
///
/// `proxy::split::ANTHROPIC_INFERENCE_PATHS` is the source of truth for
/// which of these routes the MITM front-proxy classifies as
/// Anthropic-dialect inference traffic (re-injected here over loopback
/// rather than forwarded to the real Anthropic origin). Adding a NEW
/// Anthropic-dialect inference route below must also add its path to
/// that const. Drift is guarded in both directions: an integration test
/// in `tests/server.rs` pins the const's literal set and pins that every
/// const path is still served here, and
/// `every_registered_route_is_classified_for_the_mitm_split` in
/// `serve_tests.rs` fails on a route registered below that appears in
/// neither `ANTHROPIC_INFERENCE_PATHS` nor `NON_MITM_INFERENCE_ROUTES`
/// -- so a new inference route cannot silently miss the const.
#[cfg_attr(
    test,
    expect(
        clippy::too_many_arguments,
        reason = "the eighth parameter is the test-only status seam bundle, absent from release \
                  builds"
    )
)]
fn build_axum_router(
    state: Arc<AppState>,
    token_set: Arc<TokenSet>,
    max_body_bytes: usize,
    config_path: Option<PathBuf>,
    bound: std::net::SocketAddr,
    daemon_meta: Arc<crate::handlers::status::DaemonMeta>,
    warm_report: capability_rebuild::WarmReport,
    #[cfg(test)] status_hooks: crate::handlers::status::test_hooks::StatusTestHooks,
) -> AxumRouter {
    use axum::extract::DefaultBodyLimit;
    use axum::routing::{get, post};

    // Public routes: every path here MUST also appear in `PUBLIC_ROUTES`
    // (which records why each is auth-exempt). A path registered on this
    // builder without that declaration fails the inventory test.
    let public = AxumRouter::new().route("/health", get(handlers::health::health));

    // Ingress routes: /v1/models lists configured aliases (low sensitivity
    // but still gated when auth is on); /v1/chat/completions, /v1/messages,
    // and /v1/responses carry the body of every request and forward
    // upstream. /v1/messages/count_tokens is a probe call claude-code uses
    // for context-budget display.
    let mut ingress = AxumRouter::new()
        .route("/v1/models", get(handlers::models::list_models))
        .route(
            "/v1/chat/completions",
            post(handlers::chat_completions::chat_completions),
        )
        .route("/v1/messages", post(handlers::messages::messages))
        .route(
            "/v1/messages/count_tokens",
            post(handlers::messages_count_tokens::count_tokens),
        )
        .route("/v1/responses", post(handlers::responses::responses));

    // With no listener token, nothing else decides who may spend the
    // configured accounts, so the ingress routes refuse a request naming a
    // host outside the allowlist `/status*` uses. With a token, the token
    // decides and the `Host` is not checked. Layered BEFORE the control
    // route is merged: that route carries its own peer and authority
    // refusal with its own body and log line.
    let host_allowlist = status_gate::HostAllowlist::new(bound);
    if token_set.is_empty() {
        ingress = ingress.layer(axum::middleware::from_fn_with_state(
            host_allowlist.clone(),
            status_gate::ingress_host_guard,
        ));
    }

    let mut authed = ingress
        // The one MUTATING route on this server: it removes a single resident
        // learned-capability entry. It rides the SAME auth layer as `/v1/*`
        // (no bespoke scheme -- see `handlers::control`'s module docs) and adds
        // its own non-loopback peer refusal on top, which the inference routes
        // deliberately do not carry.
        .route(
            "/control/capability/purge",
            post(handlers::control::purge_capability),
        )
        .layer(DefaultBodyLimit::max(max_body_bytes));

    // Mount the auth middleware only when tokens are configured.
    // Loopback dev (empty token list) runs with no token check; the
    // ingress host guard above stands in for it on `/v1/*`.
    //
    // Clone the `Arc` for the status gate BEFORE `token_set` is moved
    // into the /v1 layer below; the status subtree reuses the same
    // `TokenSet` under its own auth layer.
    let status_token_set = Arc::clone(&token_set);
    if !token_set.is_empty() {
        authed = authed.layer(axum::middleware::from_fn_with_state(
            token_set,
            auth::auth_layer,
        ));
    }

    // The `/v1/*` + `/health` surface, with its own `AppState` erased away.
    let versioned = public.merge(authed).with_state(state.clone());

    // The read-only `/status*` subtree. It carries its OWN state and
    // subtree-only layers:
    //   1. the `Host` allowlist (anti-DNS-rebinding) the token-less ingress
    //      routes also use, applied here ALWAYS and OUTERMOST so a rejected
    //      host is turned away before it can consume a shed permit or reach
    //      the auth check;
    //   2. the listener auth layer, applied beneath the host guard whenever
    //      `status_requires_auth` holds (tokens configured OR non-loopback
    //      bind) -- so status/usage/health/config/doctor and the dashboard
    //      shell are gated exactly like `/v1/*`. Token-less loopback keeps
    //      the historical zero-auth dev path;
    //   3. a bounded-concurrency load-shed (see `status_gate`) on the JSON
    //      routes only, so a poller burst sheds as a 503 instead of
    //      contending with the proxy.
    // `with_state` erases `Router<Arc<StatusState>>` to `Router<()>` so it
    // merges into the state-erased `versioned` router below.
    //
    // The dashboard page (`GET /`, stateless `Router<()>`) is merged in
    // ALONGSIDE the JSON routes but OUTSIDE `apply_overload_layers`: it shares
    // the host guard + auth gate, yet does NOT consume the JSON shed
    // budget. A zero-I/O `&'static str` response cannot stall or hold a permit,
    // and keeping it off that budget means an overload sheds status DATA while
    // the operator's incident window (the shell) still loads.
    let status_state =
        crate::handlers::status::StatusState::from_app(&state, config_path, daemon_meta)
            .with_warm_report(warm_report)
            .with_legacy_config_dirs(crate::config_folder::legacy_config_dirs_from_env());
    #[cfg(test)]
    let status_state = status_state.with_test_hooks(status_hooks);
    let status_json = status_gate::apply_overload_layers(
        crate::handlers::status::status_router().with_state(Arc::new(status_state)),
    );
    let status_page = crate::handlers::status::page_router();
    let mut status_authed = status_json.merge(status_page);
    if status_requires_auth(&status_token_set, bound) {
        status_authed = status_authed.layer(axum::middleware::from_fn_with_state(
            status_token_set,
            auth::auth_layer,
        ));
    }
    let status = status_authed.layer(axum::middleware::from_fn_with_state(
        host_allowlist,
        status_gate::host_guard,
    ));

    versioned
        .merge(status)
        .layer(axum::middleware::from_fn(request_id::middleware))
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod serve_tests;

#[cfg(test)]
#[path = "listener_token_parity_tests.rs"]
mod listener_token_parity_tests;

#[cfg(test)]
#[path = "serve_drain_tests.rs"]
mod serve_drain_tests;

#[cfg(test)]
#[path = "serve_renewal_drain_tests.rs"]
mod serve_renewal_drain_tests;

#[cfg(test)]
#[path = "serve_nodelay_tests.rs"]
mod serve_nodelay_tests;

/// ASSEMBLED-DAEMON verification of the pre-flight pipeline.
///
/// Declared here rather than in `tests/` because it drives the `pub(crate)`
/// `cfg(test)` injection seam above: as an integration test it would have required
/// that seam to be `pub` behind a feature, which any consumer enabling the feature
/// could then call.
#[cfg(test)]
#[path = "preflight_daemon_tests.rs"]
mod preflight_daemon_tests;
