//! `/status/config` panel: the provenance-annotated EFFECTIVE view (the LIVE,
//! in-effect config) plus the auto-activation inventory.
//!
//! The panel answers "what config is actually IN EFFECT", so its source is the
//! live router config -- reached ONLY through the read-only facade
//! ([`super::router_view`]), which derives the secret-free [`EffectiveView`]
//! internally. The raw `Config` is never imported or serialized here; a
//! regression that tried to would trip the forbidden-import seam test.
//!
//! The view is the generation the daemon ACCEPTED at its last successful boot
//! or reload, read from the live router's memory and never re-read from disk
//! per request: a file on disk the daemon REJECTED (routing continues on the
//! previous generation) never reaches the panel.

use std::borrow::Cow;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use serde::Serialize;

use routectl_router::class_policy::ConfigFailureClass;
use routectl_router::config::SeatSelection;
use routectl_router::prices::{PriceSource, shipped_table};
use routectl_router::{
    ActivationEntry, ActivationState, ActivationStatus, AliasChain, ClassPolicyCell,
    ClassPolicySource, EffectiveView, ModelCell, OverrideRow, OverrideVerdict, PoolCell,
    PoolMemberCell, PriceTableDates, ProviderCell, class_debits,
};

use super::daemon_meta::DaemonMetaSnapshot;
use super::vocabulary::{codes, provenance};
use super::{Panel, StatusState, guard_panel, utc_rfc3339};

/// Wire-shape version of the config panel payload.
///
/// At 4 each model dropped `economics` and gained `context_window`, `fill`
/// and `prices`. At 5 each model dropped `source` and `verified_at`. At 6
/// `prices` gained one `cache_write_per_mtok.<duration>` row per priced
/// cache-write lifetime other than 5m and 1h. `pools` was added within 6: an
/// added field does not bump; a removed field or a changed meaning does. At 7
/// `referenced_by_aliases` of an activation row is also true for a login the
/// aliases reach only as a member of a pool; it used to be false there.
pub const SCHEMA_VERSION: u32 = 7;

/// The provenance-annotated effective view plus the activation inventory. Every
/// field is a display-safe projection: model facts and capability verdicts
/// carry no secrets, and the activation entries carry only discriminants.
#[derive(Debug, Clone, Serialize)]
pub(super) struct ConfigPanel {
    /// One entry per `[models.X]` table, with its model facts.
    models: Vec<ModelCellWire>,
    /// One entry per operator-nameable failure class, with its winning layer.
    classes: Vec<ClassPolicyWire>,
    /// Config-derived capability-override cells, with verdict + provenance.
    capabilities: Vec<CapabilityCellWire>,
    /// One entry per `[aliases]` entry, with its ordered fallback chain.
    aliases: Vec<AliasChainWire>,
    /// One entry per `[providers.X]` entry: the routing-shape facts only.
    providers: Vec<ProviderWire>,
    /// One entry per `[pools.X]` block, in pool-key order.
    pools: Vec<PoolWire>,
    /// Provenance of the config in effect plus the daemon serving it.
    source: SourceWire,
    /// Auto-activation inventory: one entry per routectl-owned OAuth provider.
    activation: Vec<ActivationWire>,
}

/// One alias's ordered fallback chain. The chain order IS the sequence
/// dispatch walks, so it is carried verbatim -- never sorted, never deduped.
#[derive(Debug, Clone, Serialize)]
struct AliasChainWire {
    alias: String,
    chain: Vec<String>,
}

/// One `[providers.X]` entry's routing shape, mapped field-by-field from the
/// secret-safe [`ProviderCell`].
///
/// Every field is either a closed-vocabulary token or a structurally
/// secret-free reduction the derivation already performed. Nothing here is
/// reconstructed or widened: the endpoint is carried as the ORIGIN the
/// derivation produced (a raw `base_url` may embed a credential in userinfo,
/// path, or query, and provider validation does not reject that), and the
/// credential ref contributes its SCHEME only, never its body. No field may
/// ever carry a secret-store name, an account id, or a resolved credential.
#[derive(Debug, Clone, Serialize)]
struct ProviderWire {
    /// The `[providers.<id>]` table key.
    provider_id: String,
    /// The entry's provider family token (derived from its `format`).
    provider_kind: String,
    /// The entry's `format = "..."` value: a closed vocabulary.
    format: String,
    /// The CONFIGURED endpoint origin (scheme + host + port), or `null` when
    /// the entry rides a cloud (see `cloud`) or the value does not parse.
    endpoint_origin: Option<String>,
    /// The cloud carrier: its name, then its region only when the region is
    /// a canonical AWS region identifier (`aws us-east-1`); `null` for a
    /// base-URL entry. The cloud derives its endpoint at startup.
    cloud: Option<String>,
    /// The SCHEME of the entry's `credential` (`env`, `file`, `oauth`,
    /// `literal`, `aws-profile`, `aws-chain`, `forwarded`), never the
    /// credential body; `unknown` for a present value off that allowlist.
    credential_ref_scheme: Option<String>,
    /// The entry's `auth = "..."` value. A closed vocabulary from the
    /// router's single extraction point, never an operator-supplied value.
    auth_token: Option<String>,
    /// This entry's OWN configured requests-per-minute cap. Three states reach
    /// the client, none interchangeable: a positive number is a cap set here,
    /// an explicit `0` means IMMEDIATELY rate-limited (it seeds a
    /// zero-capacity bucket), and an explicit `null` means not set here; a
    /// pool or default may apply. The resolved value and its tier are
    /// `config show --effective`'s and doctor's to report, not this field's.
    ///
    /// Deliberately NOT `skip_serializing_if = "Option::is_none"`: skipping
    /// would make "not set here" indistinguishable from "the field never
    /// arrived", and the renderer reports those as different words. The field
    /// is therefore ALWAYS present on this wire, `null` included.
    rpm_limit: Option<u32>,
}

/// One `[pools.X]` block: its strategy and every configured member, whether
/// or not the member's provider built.
#[derive(Debug, Clone, Serialize)]
struct PoolWire {
    /// The `[pools]` table key.
    pool: String,
    /// The block's `seat_selection`, in its config spelling.
    seat_selection: SeatSelection,
    /// One entry per member, in the order the block lists them.
    members: Vec<PoolMemberWire>,
}

/// One pool member, named by its provider entry plus the account and login
/// label every other seat-naming payload carries, as separate fields.
#[derive(Debug, Clone, Serialize)]
struct PoolMemberWire {
    /// The member's `[providers]` table key.
    entry: String,
    /// The credential account key; `null` for an entry that names none.
    account: Option<String>,
    /// The `<label>` of an `oauth://<provider>#<label>` login; `null` for
    /// an unlabeled login, any other credential, and an account no model
    /// dispatches on.
    login_label: Option<String>,
    /// The member as every surface names it.
    display_name: String,
}

/// Where the effective config came from and which daemon is serving it.
///
/// `config_path` is the ONE deliberate filesystem path on this wire: the
/// dashboard's source strip exists to answer "which file is in effect", and
/// the whole status surface is already gated behind the host allowlist plus
/// listener auth. It is the resolved path only -- never config CONTENT.
#[derive(Debug, Clone, Serialize)]
struct SourceWire {
    /// Resolved `config.toml` path, or `None` when serving from a config
    /// with no on-disk backing (a programmatic / test bind).
    config_path: Option<String>,
    /// How long ago the live config was loaded, or `None` before any load
    /// has been stamped.
    loaded_age_ms: Option<i64>,
    /// Number of `[aliases]` entries in the effective view.
    alias_count: usize,
    /// Number of `[providers.X]` entries in the effective view.
    provider_count: usize,
    /// The address the daemon's listener is bound to.
    listen_addr: String,
    /// The running binary's version.
    version: &'static str,
}

/// One `[models.X]` entry's effective model facts.
#[derive(Debug, Clone, Serialize)]
struct ModelCellWire {
    nickname: String,
    provider: String,
    provider_kind: String,
    upstream: String,
    /// `[models.X] context_window`; `null` when none is configured.
    context_window: Option<u32>,
    /// The output fill and its source; `null` when none applies.
    fill: Option<FillWire>,
    /// One entry per price field, cache writes in duration order.
    prices: Vec<PriceWire>,
}

/// A model's output fill and its fixed source token.
#[derive(Debug, Clone, Serialize)]
struct FillWire {
    tokens: u32,
    /// `model-config`, `learned` or `default`.
    source: &'static str,
}

/// One effective price field. Every string is a fixed token or a date
/// rendered from parsed numbers; nothing from a downloaded table is carried.
#[derive(Debug, Clone, Serialize)]
struct PriceWire {
    /// The `[models.X.pricing]` key: `input_per_mtok`, `output_per_mtok`,
    /// `cache_read_per_mtok`, then one cache-write row per lifetime in
    /// duration order: `cache_write_5m_per_mtok` and
    /// `cache_write_1h_per_mtok` always, and `cache_write_per_mtok.<duration>`
    /// (`cache_write_per_mtok.30m`) for each other priced lifetime.
    field: Cow<'static, str>,
    /// USD per million tokens; `null` when unknown.
    per_mtok: Option<f64>,
    /// `model-config`, `refreshed`, `shipped`, `derived` or `unknown`.
    source: &'static str,
    /// The table date (`YYYY-MM-DD`) for a `refreshed` or `shipped` source,
    /// else `null`.
    table_date: Option<String>,
}

/// One failure class's resolved retry/fallback policy and winning layer.
#[derive(Debug, Clone, Serialize)]
struct ClassPolicyWire {
    /// Kebab-case class token (matches the key under `[retry.classes]`).
    class: &'static str,
    retry_cap: u32,
    fallback: bool,
    /// Whether a failure of this class debits the per-seat circuit breaker's
    /// health accounting. Read from the router's own [`class_debits`] -- the
    /// transient-health set has exactly one definition, and this wire field
    /// must never restate it.
    debits_breaker: bool,
    /// `config` (an operator count, for `timeout` its own or an inherited
    /// `network-error` one) or `baked-default`.
    source: &'static str,
}

/// One config-derived capability-override cell.
#[derive(Debug, Clone, Serialize)]
struct CapabilityCellWire {
    target_spec: String,
    capability_key: String,
    /// `route-away` or `force-supported`.
    verdict: &'static str,
    /// Provenance token from the shared routing-filter vocabulary; always
    /// `override` for a config-derived cell.
    provenance: &'static str,
}

/// One provider's activation record, mapped field-by-field from the
/// `#[non_exhaustive]` [`ActivationEntry`].
#[derive(Debug, Clone, Serialize)]
struct ActivationWire {
    provider_id: String,
    provider_kind: String,
    /// `activated`, `unresolved`, or `unknown` (an activation state this
    /// build does not recognize).
    status: &'static str,
    /// Machine-readable reason code, present only when `status` is
    /// `unresolved`.
    reason: Option<String>,
    referenced_by_aliases: bool,
}

/// The winning class-policy-layer token.
const fn class_source_token(source: ClassPolicySource) -> &'static str {
    match source {
        ClassPolicySource::Config => "config",
        ClassPolicySource::BakedDefault => "baked-default",
    }
}

/// The kebab-case class token, delegated to the canonical
/// [`FailureClass::class_token`] so the wire vocabulary has a single source.
/// Every config-facing class names a canonical class, so the token is always
/// present.
///
/// [`FailureClass::class_token`]: routectl_core::failure_class::FailureClass::class_token
fn class_token(class: ConfigFailureClass) -> &'static str {
    class
        .to_failure_class()
        .class_token()
        .expect("a config-facing failure class always has a canonical token")
}

/// The capability verdict token.
const fn verdict_token(verdict: OverrideVerdict) -> &'static str {
    match verdict {
        OverrideVerdict::RouteAway => "route-away",
        OverrideVerdict::ForceSupported => "force-supported",
    }
}

fn map_model(cell: ModelCell, dates: &PriceTableDates) -> ModelCellWire {
    let prices = map_prices(&cell, dates);
    let fill = cell.fill.map(|fill| FillWire {
        tokens: fill.tokens,
        source: fill.source.as_str(),
    });
    ModelCellWire {
        prices,
        nickname: cell.nickname,
        provider: cell.provider,
        provider_kind: cell.provider_kind,
        upstream: cell.upstream,
        context_window: cell.context_window,
        fill,
    }
}

fn map_prices(cell: &ModelCell, dates: &PriceTableDates) -> Vec<PriceWire> {
    cell.price_fields()
        .into_iter()
        .map(|(dimension, per_mtok, source)| {
            price_wire(dimension.config_key(), per_mtok, source, dates)
        })
        .collect()
}

fn price_wire(
    field: Cow<'static, str>,
    per_mtok: Option<f64>,
    source: PriceSource,
    dates: &PriceTableDates,
) -> PriceWire {
    PriceWire {
        field,
        per_mtok,
        source: source.as_str(),
        table_date: dates.date_for(source).map(|date| date.to_string()),
    }
}

fn map_class(cell: ClassPolicyCell) -> ClassPolicyWire {
    ClassPolicyWire {
        class: class_token(cell.class),
        retry_cap: cell.retry_cap,
        fallback: cell.fallback,
        debits_breaker: class_debits(&cell.class.to_failure_class()),
        source: class_source_token(cell.source),
    }
}

fn map_alias(chain: AliasChain) -> AliasChainWire {
    AliasChainWire {
        alias: chain.alias,
        chain: chain.chain,
    }
}

/// Map one secret-safe provider cell onto the wire. A pure field-for-field
/// move: every reduction (the endpoint origin, the ref scheme, the auth token)
/// already happened in the router's derivation, and re-deriving any of them
/// here would mint a second source of truth for a secret boundary.
fn map_provider(cell: ProviderCell) -> ProviderWire {
    ProviderWire {
        provider_id: cell.id,
        provider_kind: cell.kind,
        format: cell.format,
        endpoint_origin: cell.endpoint_origin,
        cloud: cell.cloud,
        credential_ref_scheme: cell.credential_ref_scheme,
        auth_token: cell.auth_token,
        rpm_limit: cell.rpm_limit,
    }
}

fn map_pool(cell: PoolCell) -> PoolWire {
    PoolWire {
        pool: cell.pool,
        seat_selection: cell.seat_selection,
        members: cell.members.into_iter().map(map_pool_member).collect(),
    }
}

fn map_pool_member(cell: PoolMemberCell) -> PoolMemberWire {
    PoolMemberWire {
        entry: cell.entry,
        account: cell.account,
        login_label: cell.login_label,
        display_name: cell.display_name,
    }
}

fn map_capability(row: OverrideRow) -> CapabilityCellWire {
    CapabilityCellWire {
        target_spec: row.target_spec,
        capability_key: row.capability_key,
        verdict: verdict_token(row.verdict),
        // Every config-derived cell comes from `[capability.overrides]`; the
        // token is the routing filter's own skip-log `source` value, so the
        // effective view and a route-away log read one dialect.
        provenance: provenance::OVERRIDE,
    }
}

fn map_activation((id, entry): (&str, &ActivationEntry)) -> ActivationWire {
    let (status, reason) = match entry.status {
        ActivationStatus::Activated => ("activated", None),
        ActivationStatus::Unresolved { reason } => {
            ("unresolved", Some(reason.as_str().to_string()))
        }
        _ => ("unknown", None),
    };
    ActivationWire {
        provider_id: id.to_string(),
        provider_kind: entry.provider_kind.to_string(),
        status,
        reason,
        referenced_by_aliases: entry.referenced_by_aliases,
    }
}

/// Fold the effective view's own counts together with the daemon facts into
/// the source strip. The counts come from the SAME view the tables render
/// from, so a rendered alias can never be missing from the count.
fn build_source(
    effective: &EffectiveView,
    config_path: Option<&str>,
    daemon: DaemonMetaSnapshot,
) -> SourceWire {
    SourceWire {
        config_path: config_path.map(str::to_string),
        loaded_age_ms: daemon.config_loaded_age_ms,
        alias_count: effective.aliases.len(),
        provider_count: effective.providers.len(),
        listen_addr: daemon.listen_addr,
        version: daemon.version,
    }
}

/// Map the derived effective view and activation inventory into the wire DTO.
/// Pure over its inputs, so the mapping is unit-testable without the router or
/// a disk read.
fn build_panel(
    effective: EffectiveView,
    activation: &ActivationState,
    config_path: Option<&str>,
    daemon: DaemonMetaSnapshot,
) -> ConfigPanel {
    let source = build_source(&effective, config_path, daemon);
    let dates = effective.price_tables;
    ConfigPanel {
        models: effective
            .models
            .into_iter()
            .map(|cell| map_model(cell, &dates))
            .collect(),
        classes: effective.classes.into_iter().map(map_class).collect(),
        capabilities: effective
            .capabilities
            .into_iter()
            .map(map_capability)
            .collect(),
        aliases: effective.aliases.into_iter().map(map_alias).collect(),
        providers: effective.providers.into_iter().map(map_provider).collect(),
        pools: effective.pools.into_iter().map(map_pool).collect(),
        source,
        activation: activation.iter().map(map_activation).collect(),
    }
}

pub(super) async fn build(state: &StatusState) -> Panel<ConfigPanel> {
    // Read order is load-bearing. ONE clock read anchors both the `as_of` and
    // the source strip's config-load age, so a request crossing a second
    // boundary cannot report an age inconsistent with the `as_of` beside it.
    //
    // A reload writes three cells independently (router, then the config-load
    // stamp, then activation), so a read landing mid-reload cannot see one
    // generation and no ordering can give it one -- ordering only picks the
    // skew DIRECTION. Reachable states are ordered
    // `gen(router) >= gen(stamp) >= gen(activation)`, and that holds ONLY
    // because `crate::server::reload` swaps the new router in BEFORE it stamps
    // the load. Given that, taking the stamp FIRST skews conservatively: a
    // mid-reload read shows the NEW alias/provider counts beside an age still
    // measured from the previous load, which self-corrects on the next poll.
    // Pinning the router first produces the harmful skew instead -- "loaded 0s
    // ago" beside PRE-reload counts, which an operator reads as their edit
    // having been ignored. Reordering these lines back to the intuitive
    // router-first shape reintroduces that lie; the source-order guard in this
    // module's tests fails if it does.
    //
    // Residual, accepted: router-vs-activation can still skew either way and
    // no ordering fixes it. The dashboard already footnotes those as different
    // sets.
    let now_ms = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
    let as_of = utc_rfc3339(now_ms);
    let daemon = state.daemon_meta.snapshot(now_ms);
    let view = state.router.view();
    let book = Arc::clone(&state.prices);
    let activation = state.activation.load_full();
    let config_path = state
        .config_path
        .as_ref()
        .map(|path| path.display().to_string());
    let panel = guard_panel(
        &state.builder_capacity,
        SCHEMA_VERSION,
        codes::CONFIG_UNAVAILABLE,
        move || {
            // Read once per build, here on the blocking worker: a changed
            // file reparses off the async runtime.
            let refreshed = book.current();
            let effective = view.effective_view(refreshed.as_deref(), shipped_table());
            let dto = build_panel(effective, &activation, config_path.as_deref(), daemon);
            Panel::available(SCHEMA_VERSION, as_of, dto)
        },
    )
    .await;
    state.observability.config.record(&panel);
    panel
}

pub(super) async fn handler(State(state): State<Arc<StatusState>>) -> Json<Panel<ConfigPanel>> {
    Json(build(&state).await)
}

#[cfg(test)]
pub(super) mod fixture;
#[cfg(test)]
#[path = "config_pools_tests.rs"]
mod pools_tests;
#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
