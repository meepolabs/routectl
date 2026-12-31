//! Server module hub: the shared `AppState` every axum handler reads,
//! the loopback bind-safety guard, and the per-concern submodules (the
//! `serve` loop / router build / bounded drain, config load, reload
//! coordinator, auth, file watch, status gate), re-exported here at the
//! `server::` paths callers use. Each submodule owns its own
//! `#[path]`-included unit-test sidecar; hub-local tests (bind safety)
//! live in the sibling `tests.rs`.

use std::sync::Arc;

use arc_swap::ArcSwap;
use routectl_core::{Error, Result};
use routectl_router::prices::PriceBook;
use routectl_router::{ActivationState, Router};
use routectl_usage::UsageHandle;

pub mod auth;
pub mod calibration_rebuild;
pub mod capability_boundary;
mod capability_health;
pub mod capability_rebuild;
pub mod cc_pin_drift;
mod config_load;
pub mod confirmation_advance;
pub mod file_watch;
pub mod ledger_reader;
mod metrics_driver;
mod probe_clear_ack;
mod probe_driver;
pub mod problems;
pub mod purge_settlement;
pub(crate) mod reading_history;
mod reload;
pub mod reload_failure;
mod reload_shutdown;
pub mod request_id;
mod router_build;
mod router_publish;
pub mod seat_driver;
pub mod secrets;
mod serve;
pub mod status_gate;
pub mod unread_cache_writes;
pub(crate) mod usage_poll;

pub(crate) use config_load::parse_config_only;
pub use config_load::{LoadedConfig, load_effective_config, load_effective_config_unvalidated};
#[cfg(test)]
pub(crate) use router_build::build_router_from_config_with_cookie_path_for_tests;
pub(crate) use router_build::{build_router_from_config, log_advisory_warnings};
pub use secrets::CompositeStore;
pub(crate) use serve::{ListenerTokenFailure, validate_listener_tokens};
pub use serve::{serve, serve_on_listener, serve_on_listener_with_secrets};
/// The usage poll's test-build network fence, for the integration tests that
/// prove it is on in their build.
#[cfg(feature = "test-utils")]
pub use usage_poll::{
    FenceProbe as UsagePollFenceProbe, probe_production_client as probe_usage_poll_fence,
};

#[cfg(test)]
use routectl_usage::CHANNEL_CAPACITY;

/// Shared state every axum handler reads from. The `Router` lives
/// behind an `ArcSwap` so the file-watch / SIGHUP coordinator can
/// hot-swap a freshly-built routing surface without per-request
/// locking; handlers `load_full()` once at entry and use that
/// snapshot for the lifetime of the request.
///
/// `max_body_bytes` is not held here: it is computed from `config.server`
/// and passed to `build_axum_router` at wiring time.
///
/// `usage` is the `Clone` producer handle for the usage-accounting
/// writer. It lives DIRECTLY on `AppState`, NOT inside the
/// `Arc<ArcSwap<Router>>`, so a Router hot-swap never rebuilds or
/// disturbs the writer (which owns a DB handle opened once at boot).
/// The owning `UsageWriter` (the shutdown handle) is kept in the
/// `serve_on_listener` scope, not here.
pub struct AppState {
    pub router: Arc<ArcSwap<Router>>,
    pub usage: UsageHandle,
    /// Auto-activation inventory: which routectl-owned OAuth providers
    /// currently carry a usable local credential. A SIBLING of `router`,
    /// NOT a field inside the `Arc<ArcSwap<Router>>` -- keeping it
    /// physically outside the Router makes "inventory never reaches
    /// dispatch" true by construction (the dispatch path reads only the
    /// Router). The reload coordinator swaps this alongside the router on a
    /// config or credentials change; `apply_activation` is the sole writer.
    pub activation: Arc<ArcSwap<ActivationState>>,
    /// The per-process value that makes the `x-routectl-mitm-proxied` seam
    /// header unspoofable in practice (see
    /// `crate::ingress::MitmSeamNonce`). Generated ONCE at server bootstrap
    /// and shared with the MITM proxy listener's `MitmCtx` (the sole
    /// legitimate stamper) via the SAME `Arc` -- never regenerated
    /// per-request, never logged, never in config.
    pub mitm_seam_nonce: Arc<crate::ingress::MitmSeamNonce>,
    /// Dedup state for the compiled-pin Claude Code version drift warning
    /// (see `cc_pin_drift`). Lives HERE rather than inside the
    /// `Arc<ArcSwap<Router>>` so a config reload does not re-warn a
    /// version already reported, and on the instance rather than in a
    /// process global so each test's traffic is its own.
    pub cc_pin_drift: cc_pin_drift::CcPinDriftGuard,
    /// Repeated prompt-cache writes that nothing read, per provider and
    /// upstream model. A SIBLING of `router`, like `cc_pin_drift`, so a config
    /// reload neither loses a count nor warns again.
    pub unread_cache_writes: Arc<unread_cache_writes::UnreadCacheWrites>,
    /// The problems and known limits seen since the daemon started, for
    /// `/status/problems`. A SIBLING of `router`, so a config reload keeps
    /// the list. In memory only: a restart starts over.
    pub problems: Arc<problems::ProblemStore>,
    /// Tracks in-flight capability-purge settlements.
    ///
    /// A SIBLING of `router`, like `activation`: the settlement is the daemon's
    /// obligation rather than any request's, so it must outlive the handler that
    /// started it (a cancelled client would otherwise abandon a lease
    /// mid-commit). Shutdown closes and awaits this before draining the writer,
    /// because an in-flight settlement is waiting on a commit that needs the
    /// writer alive.
    pub purge_settlements: Arc<purge_settlement::SettlementTracker>,
    /// Tracks in-flight field-verdict confirmation advancements.
    ///
    /// A SIBLING of `purge_settlements`, and for the same structural reason: the
    /// advancement must outlive the handler that admitted its row, or a cancelled
    /// client abandons a committed row and the verdict stays dormant until a restart.
    /// Shutdown closes and awaits this alongside the purge settlements, before the
    /// writer drains, because an in-flight advancement is waiting on a commit.
    ///
    /// Its shutdown contract is LOOSER than the purge tracker's: abandoning one loses
    /// only an in-memory count the next boot's ledger replay restores, so a timeout is
    /// logged rather than treated as ambiguous routing state. See
    /// `confirmation_advance`.
    pub confirmation_advances: Arc<confirmation_advance::ConfirmationTracker>,
    /// Session anchors for the Anthropic ingress's opening context count.
    ///
    /// A SIBLING of `router`, so a hot reload keeps the store; records from
    /// before the reload stop applying because each carries the publication
    /// generation of the Router that served it. In memory only: a restart
    /// starts cold.
    pub context_anchors: Arc<crate::ingress::anthropic::context_anchor::ContextAnchorStore>,
    /// The per-install secret keying conversation keys derived at arrival
    /// for clients that send no conversation id. Loaded once at startup;
    /// `None` when it could be neither read nor written, and then no key is
    /// derived.
    pub conversation_key_salt: Option<Arc<crate::ingress::ConversationKeySalt>>,
    /// The refreshed price table file (`prices.json` in the config folder).
    ///
    /// A SIBLING of `router`: nothing in routing reads a price, so a new table
    /// is picked up by the next cost read with no Router rebuild, and a Router
    /// hot-swap leaves the book's last good table in place.
    pub prices: Arc<PriceBook>,
}

impl AppState {
    /// Test-only constructor over a usage handle with no writer behind it, so
    /// it starts no thread and opens no ledger.
    ///
    /// The channel stays open and is never read: a record counts as enqueued,
    /// as with a live writer, where a closed channel would warn and count a
    /// loss. Nothing is ever persisted and an acknowledged write never
    /// resolves, so a test that needs either starts a writer and passes its
    /// handle to [`Self::for_test_with_usage`].
    #[cfg(test)]
    pub fn for_test(router: Arc<ArcSwap<Router>>) -> Arc<Self> {
        let (sender, receiver) = tokio::sync::mpsc::channel(CHANNEL_CAPACITY);
        // Leaked, because dropping the receiver closes the channel.
        std::mem::forget(receiver);
        Self::for_test_with_usage(router, routectl_usage::handle_over_channel(sender))
    }

    /// Test-only constructor over a caller-owned usage handle, for a test
    /// that reads back the rows its requests persist.
    #[cfg(test)]
    pub fn for_test_with_usage(router: Arc<ArcSwap<Router>>, usage: UsageHandle) -> Arc<Self> {
        Self::for_test_with_salt(router, usage, None)
    }

    /// [`Self::for_test_with_usage`] with the conversation key salt a
    /// test supplies, so derivation at arrival runs without the serve
    /// bootstrap touching any config folder.
    #[cfg(test)]
    pub(crate) fn for_test_with_salt(
        router: Arc<ArcSwap<Router>>,
        usage: UsageHandle,
        conversation_key_salt: Option<Arc<crate::ingress::ConversationKeySalt>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            router,
            usage,
            activation: Arc::new(ArcSwap::from_pointee(ActivationState::default())),
            mitm_seam_nonce: Arc::new(crate::ingress::MitmSeamNonce::generate()),
            cc_pin_drift: cc_pin_drift::CcPinDriftGuard::new(),
            unread_cache_writes: Arc::default(),
            problems: Arc::default(),
            purge_settlements: Arc::new(purge_settlement::SettlementTracker::new().0),
            confirmation_advances: Arc::new(confirmation_advance::ConfirmationTracker::new()),
            context_anchors: Arc::default(),
            conversation_key_salt,
            prices: Arc::new(PriceBook::new(
                crate::test_usage_dir::usage_dir().join("prices.json"),
            )),
        })
    }
}

/// Validate that `host` is loopback or that `unsafe_public` has been set.
/// Returns an error (without binding) if the check fails.
pub fn check_bind_safety(host: &str, unsafe_public: bool) -> Result<()> {
    if unsafe_public {
        if !is_loopback(host) {
            tracing::warn!(
                "WARNING: routectl bound to {host}, exposing your local LLM credentials \
                 to anyone reachable on this address"
            );
        }
        return Ok(());
    }
    if !is_loopback(host) {
        return Err(Error::Config(format!(
            "refusing to bind to non-loopback address `{host}`; \
             pass --unsafe-public to override"
        )));
    }
    Ok(())
}

pub(crate) fn is_loopback(host: &str) -> bool {
    use std::net::IpAddr;
    use std::str::FromStr;
    match IpAddr::from_str(host) {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.is_loopback(),
            None => v6.is_loopback(),
        },
        Err(_) => host == "localhost",
    }
}

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "capability_lifecycle_tests.rs"]
mod capability_lifecycle_tests;

#[cfg(test)]
#[path = "replay_learning_switch_restart_tests.rs"]
mod replay_learning_switch_restart_tests;

#[cfg(test)]
#[path = "replay_learning_switch_reload_tests.rs"]
mod replay_learning_switch_reload_tests;

#[cfg(test)]
#[path = "field_repair_learning_switch_restart_tests.rs"]
mod field_repair_learning_switch_restart_tests;

#[cfg(test)]
#[path = "learning_disable_settlement_tests.rs"]
mod learning_disable_settlement_tests;

#[cfg(test)]
#[path = "learning_disable_recheck_tests.rs"]
mod learning_disable_recheck_tests;

#[cfg(test)]
#[path = "learning_disable_confirmation_tests.rs"]
mod learning_disable_confirmation_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "held_clock_tests.rs"]
pub(crate) mod held_clock;

#[cfg(all(test, target_os = "linux"))]
#[path = "recheck_restart_tests.rs"]
mod recheck_restart_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "ledger_times_tests.rs"]
mod ledger_times_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "request_limit_tests.rs"]
mod request_limit_tests;

#[cfg(test)]
#[path = "capability_positive_window_tests.rs"]
mod capability_positive_window_tests;

#[cfg(test)]
#[path = "beta_capability_restart_tests.rs"]
mod beta_capability_restart_tests;

#[cfg(test)]
#[path = "address_change_tests.rs"]
mod address_change_tests;

#[cfg(test)]
#[path = "reading_history_daemon_tests.rs"]
mod reading_history_daemon_tests;

#[cfg(test)]
#[path = "wire_loss_daemon_tests.rs"]
mod wire_loss_daemon_tests;

#[cfg(test)]
#[path = "managed_login_wire_daemon_tests.rs"]
mod managed_login_wire_daemon_tests;

#[cfg(test)]
#[path = "responses_store_daemon_tests.rs"]
mod responses_store_daemon_tests;

#[cfg(test)]
#[path = "bedrock_denial_detail_daemon_tests.rs"]
mod bedrock_denial_detail_daemon_tests;

#[cfg(test)]
#[path = "malformed_success_reply_daemon_tests.rs"]
mod malformed_success_reply_daemon_tests;

#[cfg(test)]
#[path = "attempt_count_daemon_tests.rs"]
mod attempt_count_daemon_tests;

#[cfg(test)]
#[path = "mantle_credential_park_daemon_tests.rs"]
mod mantle_credential_park_daemon_tests;

#[cfg(test)]
#[path = "foreign_reasoning_fallback_daemon_tests.rs"]
mod foreign_reasoning_fallback_daemon_tests;

#[cfg(test)]
#[path = "essential_routeaway_daemon_tests.rs"]
mod essential_routeaway_daemon_tests;

#[cfg(test)]
#[path = "observation_reconcile_daemon_tests.rs"]
mod observation_reconcile_daemon_tests;

#[cfg(test)]
#[path = "problems_rig_tests.rs"]
mod problems_rig_tests;

#[cfg(test)]
#[path = "problems_daemon_tests.rs"]
mod problems_daemon_tests;

#[cfg(test)]
#[path = "problems_model_tests.rs"]
mod problems_model_tests;

#[cfg(test)]
#[path = "problems_refused_tests.rs"]
mod problems_refused_tests;

#[cfg(test)]
#[path = "problems_secrets_tests.rs"]
mod problems_secrets_tests;

#[cfg(test)]
#[path = "problems_reply_secrets_tests.rs"]
mod problems_reply_secrets_tests;

#[cfg(test)]
#[path = "problems_order_tests.rs"]
pub(crate) mod problems_order_tests;

#[cfg(test)]
#[path = "placeholder_seat_daemon_tests.rs"]
mod placeholder_seat_daemon_tests;

#[cfg(test)]
#[path = "offline_start_daemon_tests.rs"]
mod offline_start_daemon_tests;

#[cfg(test)]
#[path = "observation_lifecycle_daemon_tests.rs"]
mod observation_lifecycle_daemon_tests;

#[cfg(test)]
#[path = "login_token_record_tests.rs"]
pub(crate) mod login_token_record_tests;

#[cfg(test)]
#[path = "login_token_walk_tests.rs"]
mod login_token_walk_tests;

#[cfg(test)]
#[path = "login_walk_on_tests.rs"]
mod login_walk_on_tests;

#[cfg(test)]
#[path = "failure_scope_daemon_tests.rs"]
mod failure_scope_daemon_tests;

#[cfg(test)]
#[path = "walk_counts_daemon_tests.rs"]
mod walk_counts_daemon_tests;

#[cfg(test)]
#[path = "cache_writes_daemon_tests.rs"]
mod cache_writes_daemon_tests;

#[cfg(test)]
#[path = "unread_cache_writes_handler_tests.rs"]
mod unread_cache_writes_handler_tests;
