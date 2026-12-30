//! Read-only router facade for the `/status` family.
//!
//! The panel submodules ([`super::health`], [`super::config`], ...) must be
//! structurally incapable of dialing an upstream or reading raw config
//! secrets: a live `Router` exposes dispatch (`complete`/`stream`) and its
//! `config` field (secret refs). Rust module privacy is the enforcement: the
//! `Arc<ArcSwap<Router>>` lives in [`StatusRouterHandle::inner`] and the
//! loaded `Arc<Router>` in [`StatusRouterView::router`] / [`QueryPricer`], all
//! PRIVATE to this module. A sibling panel module holds a `&StatusRouterView`
//! or a `QueryPricer` and can call only the read methods below -- it can never
//! name the private field, so it can never obtain a `&Router`, call
//! `.complete`/`.stream`, or touch `.config`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use routectl_auth::oauth::known_provider_ids;
use routectl_auth::{RenewalFailure, SecretRef};
use routectl_core::{EligibilityReason, UpstreamReason};
use routectl_router::prices::{PriceBook, PriceTable};
use routectl_router::router::RouteTargetStatus;
#[cfg(test)]
use routectl_router::runtime_state::UnusableCause;
use routectl_router::wire_check_state::{WireCheckSnapshot, WireTransitSnapshot};
use routectl_router::{
    AccountIdentities, AccountReadings, AliasStep, EffectiveView, FidelitySnapshot,
    FieldRepairCounters, LaneBudgetExhaustions, LaneLossyRepairs, ObservationStamp,
    PlacementStatus, PoolEligibility, RequestLimitStatus, Router, alias_steps,
    derive_effective_view, resolve_alias_value, shipped_beta_seed_scope,
};
use routectl_usage::{AggRow, RowCost};

use super::daemon_meta::DaemonMeta;
use crate::commands::doctor::attention::{
    CredentialState as CredentialCondition, LoadFailureSnapshot, RefreshFailure, Remedy,
    failure_behind, remedy_sentence,
};
use crate::commands::doctor::{
    ParkedSeat, ResidentLearned, SeatFix, ServedInputs, ServedPrices, UnusableSeat,
    capability_columns,
};
use crate::commands::pricing::{PriceSnapshot, is_subscription};
use crate::commands::usage::cost_for_row;
use crate::lane_cell::{
    CellSources, LearnedSnapshot, ResolvedEntry, ResolvedLane, lane_metas, resolve_entries,
    resolve_lanes,
};
use crate::server::capability_rebuild::WarmReport;
use crate::server::seat_driver::{accounts_awaiting_login, managed_seats};
use crate::server::usage_poll::{PollStateSnapshot, UsagePollState};

/// Owns the live-router read handle for the status surface. Loads a fresh
/// snapshot per [`view`](Self::view) call so a hot-swap is picked up. The
/// inner `ArcSwap` is private, so nothing outside this module can reach the
/// raw router.
pub struct StatusRouterHandle {
    inner: Arc<ArcSwap<Router>>,
    /// Where each view reads the logins whose token refresh fails.
    meta: Option<Arc<DaemonMeta>>,
}

impl StatusRouterHandle {
    pub const fn new(inner: Arc<ArcSwap<Router>>) -> Self {
        Self { inner, meta: None }
    }

    /// The same handle, whose views know the logins `meta`'s daemon fails to
    /// refresh.
    #[must_use]
    pub fn with_daemon_meta(self, meta: Arc<DaemonMeta>) -> Self {
        Self {
            meta: Some(meta),
            ..self
        }
    }

    /// Snapshot the live router into a read-only view. `load_full` once per
    /// panel build pins a consistent router for that build, and with it the
    /// logins whose token refresh fails.
    pub fn view(&self) -> StatusRouterView {
        let router = self.inner.load_full();
        let failures = self
            .meta
            .as_ref()
            .map_or_else(BTreeMap::new, |meta| meta.renewal_failures());
        StatusRouterView {
            refresh_failures: refresh_failures_on(&router, failures),
            router,
        }
    }

    /// Pin ONE immutable config snapshot and hand back an owned pricer source
    /// over it and `prices`.
    ///
    /// Owned (not borrowed) so the whole grouped query can be priced on a
    /// blocking worker against a single snapshot: a router hot-swap or a new
    /// price table mid-query can never make two rows of one result price
    /// against different rate tables. The book is read once, by
    /// [`UnpinnedPricer::pin`] on that worker, so a table renamed into the
    /// config folder prices the next query with no router rebuild and a
    /// reparse never runs on an async worker.
    pub fn pricer(&self, prices: Arc<PriceBook>) -> UnpinnedPricer {
        UnpinnedPricer {
            router: self.inner.load_full(),
            book: prices,
        }
    }
}

/// A pinned router snapshot and the price book its rows will price against,
/// before the book is read. Only [`Self::pin`] turns it into a pricer.
pub struct UnpinnedPricer {
    router: Arc<Router>,
    book: Arc<PriceBook>,
}

impl UnpinnedPricer {
    /// Every configured credential account of the pinned snapshot, with its
    /// display identity, so a result's seat names and its prices read one
    /// config.
    pub fn account_identities(&self) -> AccountIdentities {
        AccountIdentities::from_config(&self.router.config)
    }

    /// Read the book once (a stat, and a reparse when the file changed) and
    /// pin the tables every row of the result prices against. Call it on the
    /// blocking worker that prices the rows.
    pub fn pin(self) -> QueryPricer {
        QueryPricer {
            prices: PriceSnapshot::pin(&self.book),
            router: self.router,
        }
    }
}

/// An owned, `'static` pricing facade over one pinned router snapshot. The
/// `Arc<Router>` is private to this module, so a caller can price a row and
/// nothing else -- it can never reach dispatch or raw config through it.
pub struct QueryPricer {
    router: Arc<Router>,
    prices: PriceSnapshot,
}

impl QueryPricer {
    /// The cost verdict for one fine-grained aggregate row, resolved against
    /// the pinned config and price tables through the same function the CLI
    /// usage report uses.
    pub fn price(&self, row: &AggRow) -> RowCost {
        cost_for_row(&self.router.config, &self.prices, row)
    }

    /// The `config.toml` key that would price `dimension` (a missing-price
    /// label) for the fine model `model`, or `None` where no key can: a label
    /// that names no rate, a nickname a dotted path cannot spell, or a model
    /// the pinned config does not name under `[models]`, which has no block to
    /// set a rate in.
    pub fn price_config_key(&self, model: &str, dimension: &str) -> Option<String> {
        if !self.router.config.models.contains_key(model) {
            return None;
        }
        crate::commands::pricing::price_config_key(model, dimension)
    }

    /// The top-level steps of the chain the wire model name `wire` resolves
    /// to under the pinned config, by the router's own precedence and
    /// expansion; empty when the name resolves to no chain.
    ///
    /// # Errors
    /// The chain nests past the router's alias depth bound.
    pub fn alias_chain_steps(&self, wire: &str) -> routectl_core::Result<Vec<AliasStep>> {
        let config = &self.router.config;
        match resolve_alias_value(config, wire) {
            Some(value) => alias_steps(config, &value),
            None => Ok(Vec::new()),
        }
    }
}

/// A read-only view over one pinned router snapshot. The `router` field is
/// private, so the only router state a panel can observe is what the
/// methods below expose -- route health, per-pool seat counts, the fix line
/// of a seat, learned negatives, the live envelope-field repair counters, the
/// per-verdict fidelity rows, the live wire-check counters and findings, the
/// derived effective config view (which is computed here so panels never
/// handle raw `Config`), and the doctor's served inputs (an opaque value only
/// the doctor gather can read).
pub struct StatusRouterView {
    router: Arc<Router>,
    refresh_failures: BTreeMap<String, RefreshFailure>,
}

/// `failures` with whether each login is refreshed again by itself. The
/// background check covers the managed seats, a request every login that is
/// built. A placeholder seat has nothing to send a request on.
fn refresh_failures_on(
    router: &Router,
    failures: BTreeMap<String, RenewalFailure>,
) -> BTreeMap<String, RefreshFailure> {
    if failures.is_empty() {
        return BTreeMap::new();
    }
    let checked: BTreeSet<String> = managed_seats(&router.config)
        .into_iter()
        .map(|seat| seat.account)
        .collect();
    failures
        .into_iter()
        .map(|(account, failure)| {
            let failure = RefreshFailure {
                since_ms: failure.since_ms,
                reason: failure.reason,
                is_retried: checked.contains(&account) || !router.is_placeholder_account(&account),
            };
            (account, failure)
        })
        .collect()
}

impl StatusRouterView {
    /// Per-dispatch-target health for the health panel.
    pub fn route_targets(&self, now: Instant) -> Vec<RouteTargetStatus> {
        self.router.status_targets(now)
    }

    /// Every configured model the router was built without and why, each with
    /// the account and the fix the served config gives its provider entry. The
    /// account is left out when the entry's credential names a login provider
    /// this build does not know, as the cause leaves that text out.
    pub fn load_failures(&self) -> Vec<LoadFailureSnapshot> {
        self.router
            .load_failures()
            .iter()
            .map(|failure| LoadFailureSnapshot {
                failure: failure.clone(),
                account: AccountIdentities::account_of_entry(
                    &self.router.config,
                    &failure.provider_entry,
                )
                .filter(|_| !self.reads_unknown_login(&failure.provider_entry)),
                entry_fix: self.seat_fix(&failure.provider_entry),
            })
            .collect()
    }

    /// What the request limit of every model that has one did with the
    /// requests of the last five minutes.
    pub fn request_limits(&self, now: Instant) -> Vec<RequestLimitStatus> {
        self.router.request_limits(now)
    }

    /// Whether the credential of `[providers]` entry `entry` is an `oauth://`
    /// reference to a login provider this build does not know.
    fn reads_unknown_login(&self, entry: &str) -> bool {
        let credential = self
            .router
            .config
            .providers
            .get(entry)
            .and_then(routectl_router::ProviderEntry::api_key_ref)
            .and_then(|uri| SecretRef::parse(uri).ok());
        matches!(
            credential,
            Some(SecretRef::OAuth { provider, .. })
                if !known_provider_ids().contains(&provider.as_str())
        )
    }

    /// Every configured account's meter readings at `now`, with the stale
    /// rule applied, plus the meter's refusal totals. A pure read.
    pub fn account_readings(&self, now: &ObservationStamp) -> AccountReadings {
        self.router.account_readings(now)
    }

    /// The pace rule's counters and its per-pool, per-model seat ranking as
    /// of `now`. Read-only: no rotation, pin, RPM token, probe slot or
    /// counter moves.
    pub fn placement_status(&self, now: &ObservationStamp) -> PlacementStatus {
        self.router.placement_status(now)
    }

    /// Every credential account the served config names, with the display
    /// identity every surface reports it under, including an account whose
    /// provider failed to build.
    pub fn account_identities(&self) -> AccountIdentities {
        AccountIdentities::from_config(&self.router.config)
    }

    /// The usage poll's state for the served config's managed logins, with
    /// the logins the router holds as awaiting a fresh login told apart. One
    /// short lock on the poll schedule; no I/O.
    pub fn usage_poll_snapshot(&self, state: &UsagePollState) -> PollStateSnapshot {
        state.snapshot(&self.router.config, &accounts_awaiting_login(&self.router))
    }

    /// Live seat counts for every pool, read from the same side-effect-free
    /// capacity snapshot [`Self::route_targets`] reads.
    pub fn pool_eligibility(&self, now: Instant) -> Vec<PoolEligibility> {
        self.router.pool_eligibility(now)
    }

    /// What readmits a seat dispatching through `[providers]` entry `entry`,
    /// derived from the served config. Carries the entry, credential scheme,
    /// and `oauth://` provider and label only, never a ref's value.
    pub fn seat_fix(&self, entry: &str) -> SeatFix {
        SeatFix::of(&self.router.config, entry)
    }

    /// Every stored login whose token refresh fails, by credential account,
    /// as pinned with this view.
    pub const fn refresh_failures(&self) -> &BTreeMap<String, RefreshFailure> {
        &self.refresh_failures
    }

    /// The failing refresh behind the credential of `account` in `state`.
    fn failure_behind(
        &self,
        state: &CredentialCondition,
        account: Option<&str>,
    ) -> Option<&RefreshFailure> {
        failure_behind(state, self.refresh_failures.get(account?))
    }

    /// What readmits a `target` marked unusable, `None` for any other.
    pub fn unusable_remedy(&self, target: &RouteTargetStatus, now_ms: i64) -> Option<Remedy> {
        let state = unusable_condition(target, now_ms)?;
        let failure = self.failure_behind(&state, target.account.as_deref());
        Some(Remedy::of(&self.seat_fix(&target.provider_name), failure))
    }

    /// The `[pools]` keys whose members resolve to each configured account,
    /// sorted. An account several entries name lists every pool any of those
    /// entries belongs to; an account in no pool lists none. A member resolves
    /// to its account by the served config's identity rule, the same account
    /// parks and unusable marks are scoped to, so a member whose provider did
    /// not build still places its account in the pool.
    pub fn account_pools(&self) -> BTreeMap<String, Vec<String>> {
        let config = &self.router.config;
        let mut pools: BTreeMap<String, BTreeSet<String>> = self
            .account_identities()
            .iter()
            .map(|(account, _)| (account.to_string(), BTreeSet::new()))
            .collect();
        for (pool, entry) in &config.pools {
            for member in &entry.members {
                let Some(account) = AccountIdentities::account_of_entry(config, member) else {
                    continue;
                };
                if let Some(held) = pools.get_mut(&account) {
                    held.insert(pool.clone());
                }
            }
        }
        pools
            .into_iter()
            .map(|(account, held)| (account, held.into_iter().collect()))
            .collect()
    }

    /// The credential state of every account a dispatch target names, at
    /// `now` (a monotonic instant and its epoch-ms anchor). An unusable mark
    /// outranks a live park, as it does in eligibility. An unusable account
    /// carries its cause, the epoch-ms it was first marked and what readmits
    /// it ([`Self::seat_fix`]): a bare command as `fix`, else a correction as
    /// `remediation`; a parked one carries the park
    /// reason and the epoch-ms the park lapses. A park whose deadline has
    /// passed is a re-test, not a refusal, and reads usable. An account no
    /// built target names is absent.
    pub fn account_credentials(&self, now: (Instant, i64)) -> BTreeMap<String, AccountCredential> {
        let (now, now_ms) = now;
        let identities = self.account_identities();
        let mut out = BTreeMap::new();
        for target in self.router.status_targets(now) {
            let Some(account) = target.account.clone() else {
                continue;
            };
            if out.contains_key(&account) {
                continue;
            }
            let entry = identities
                .get(&account)
                .map_or(target.provider_name.as_str(), |identity| {
                    identity.provider_entry.as_str()
                });
            let unusable = unusable_condition(&target, now_ms);
            let credential = match (unusable, target.gate.credential_park) {
                (Some(state), _) => AccountCredential::readmitted_by(
                    state,
                    Remedy::of(
                        &self.seat_fix(entry),
                        self.failure_behind(&state, Some(&account)),
                    ),
                ),
                (None, Some(park)) if !park.remaining.is_zero() => {
                    AccountCredential::parked(park.reason, epoch_ms_after(now_ms, park.remaining))
                }
                _ => AccountCredential::usable(),
            };
            out.insert(account, credential);
        }
        out
    }

    /// The accounts of the served config's managed logins: the seats the
    /// background refresh and usage poll drivers work on.
    pub fn managed_accounts(&self) -> BTreeSet<String> {
        managed_seats(&self.router.config)
            .into_iter()
            .map(|seat| seat.account)
            .collect()
    }

    /// Whether each configured account bills as a managed-OAuth
    /// subscription now, by the predicate the doctor pricing section uses,
    /// applied to the entry the account is reported under.
    pub fn account_subscriptions(&self) -> BTreeMap<String, bool> {
        self.account_identities()
            .iter()
            .map(|(account, identity)| {
                (
                    account.to_string(),
                    is_subscription(&self.router.config, &identity.provider_entry),
                )
            })
            .collect()
    }

    /// Every resident learned-capability entry for the health panel, each with
    /// its cell resolved at `now` through the shared lane-cell helper, the
    /// way the doctor matrix resolves it: same config, overrides, seed-clear
    /// markers and shipped beta seed.
    pub fn learned_capabilities(&self, now: (Instant, i64)) -> Vec<ResolvedEntry> {
        let read = self.router.answered_capability_snapshot(|| now.0);
        let seed_clears = self.router.learned_seed_clear_snapshot();
        resolve_entries(&CellSources {
            config: &self.router.config,
            overrides: self.router.override_registry(),
            learned: LearnedSnapshot {
                entries: &read.entries,
                now: Some(now),
                refusal_answers: &read.answers,
                seed_clears: &seed_clears,
            },
            beta_seed: shipped_beta_seed_scope(),
        })
    }

    /// Every lane the served config routes, each capability column resolved
    /// at `now` through the shared lane-cell helper against the same config,
    /// overrides, resident learned layer and shipped beta seed as
    /// [`Self::learned_capabilities`].
    pub fn routed_lanes(&self, now: (Instant, i64)) -> Vec<ResolvedLane> {
        let read = self.router.answered_capability_snapshot(|| now.0);
        let seed_clears = self.router.learned_seed_clear_snapshot();
        let sources = CellSources {
            config: &self.router.config,
            overrides: self.router.override_registry(),
            learned: LearnedSnapshot {
                entries: &read.entries,
                now: Some(now),
                refusal_answers: &read.answers,
                seed_clears: &seed_clears,
            },
            beta_seed: shipped_beta_seed_scope(),
        };
        let metas = lane_metas(sources.config, sources.learned.entries);
        let columns =
            capability_columns(sources.beta_seed, &metas, &read.entries, sources.overrides);
        resolve_lanes(&metas, &columns, &sources)
    }

    /// Whether the served config has capability learning on.
    pub fn learning_enabled(&self) -> bool {
        self.router.config.capability.enabled
    }

    /// The per learned-lane response transit counts and the daemon start
    /// stamp. A pure read: no counter moves and the sampler does not advance.
    pub fn wire_transit_snapshot(&self) -> WireTransitSnapshot {
        self.router.wire_transit_snapshot()
    }

    /// The live process-lifetime envelope-field repair counters, for the
    /// health panel to log at INFO.
    pub fn field_repair_counters(&self) -> FieldRepairCounters {
        self.router.field_repair_counters()
    }

    /// The lossy field-repair count split by learned lane, for the doctor panel.
    pub fn lossy_repairs_by_lane(&self) -> Vec<LaneLossyRepairs> {
        self.router.lossy_repairs_by_lane()
    }

    /// The repair-budget exhaustion count split by learned lane, for the
    /// doctor panel.
    pub fn budget_exhaustions_by_lane(&self) -> Vec<LaneBudgetExhaustions> {
        self.router.budget_exhaustions_by_lane()
    }

    /// Finished requests by repairs spent, one bucket per draw count, for the
    /// doctor panel.
    pub fn repairs_per_request(&self) -> Vec<u64> {
        self.router.repairs_per_request()
    }

    /// The WHOLE fidelity surface in one coherent router read: counters, acting
    /// verdicts, detailed per-verdict rows, and the probe scheduler snapshot.
    ///
    /// ONE call rather than four, and that is the point: the acting rows and the
    /// detailed rows come from the same learned snapshot inside the router, so a
    /// reader reconciling their two counts sees only the documented filter
    /// difference -- never a race between two reads.
    ///
    /// A PURE read on the router's side -- it activates no lane, advances no
    /// cadence, claims no slot, and schedules nothing -- which is what makes it
    /// admissible on a facade whose whole contract is that a status poll cannot
    /// mutate the router. That purity is pinned where the read lives, in the
    /// router's own module, both behaviorally and by a source guard.
    pub fn fidelity_snapshot(&self) -> FidelitySnapshot {
        self.router.fidelity_snapshot()
    }

    /// The live wire-check counters and findings ring with the configured
    /// status window. A pure read: no counter resets and the sampler does not
    /// advance.
    pub fn wire_check_snapshot(&self) -> WireCheckSnapshot {
        self.router.wire_check_snapshot()
    }

    /// The derived effective-config view for the config panel, from the live
    /// config the pinned Router was BUILT against -- the generation the
    /// daemon accepted, read out of memory, never re-read from disk.
    ///
    /// Model prices resolve against the `refreshed` and `shipped` tables the
    /// caller pinned for this read. Each model's fill is lowered by the
    /// learned ceiling resident in this router, the same rule doctor applies.
    ///
    /// The raw `Config` is read only inside this method; the panel receives
    /// the already-derived, secret-free [`EffectiveView`].
    pub fn effective_view(
        &self,
        refreshed: Option<&PriceTable>,
        shipped: Option<&PriceTable>,
    ) -> EffectiveView {
        derive_effective_view(&self.router.config, refreshed, shipped)
            .with_learned_fills(&self.router.learned_fills())
    }

    /// The served doctor gather's inputs, owned so the gather can run on a
    /// blocking worker.
    ///
    /// The config comes off this one pinned router and is not re-read from
    /// disk. The learned layer is the
    /// resident registry, read once; its clock anchors are taken under that
    /// read or after it, so every entry's `first_seen` and `last_seen` lie at or
    /// before them. `warm` is the
    /// boot warm that filled the registry. The credential-parked and unusable
    /// seats come off one per-target status read, the same one the health
    /// panel uses, which changes no gate state.
    ///
    /// The pricing section resolves against one snapshot of `prices`, the
    /// book the daemon's cost reads use, pinned by the gather on its
    /// blocking worker.
    ///
    /// `usage_db_path` is the ledger the daemon opened at boot, which the
    /// cache-ignore read opens whatever the reloaded config names.
    ///
    /// The returned value's fields are private to the doctor module: a panel
    /// holding it can pass it to the gather and nothing else.
    pub(crate) fn served_doctor_inputs(
        &self,
        warm: WarmReport,
        prices: Arc<PriceBook>,
        usage_db_path: PathBuf,
    ) -> ServedInputs {
        let read = self.router.answered_capability_snapshot(Instant::now);
        let learned = ResidentLearned {
            refusal_answers: read.answers,
            entries: read.entries,
            seed_clears: self.router.learned_seed_clear_snapshot(),
            now: read.now,
            now_ms: crate::local_time::unix_ms(time::OffsetDateTime::now_utc()),
        };
        let (parked, unusable) = self.credential_marked_seats();
        ServedInputs::new(
            Arc::clone(&self.router.config),
            learned,
            warm,
            ServedPrices::Book(prices),
            usage_db_path,
        )
        .with_parked_seats(parked)
        .with_unusable_seats(unusable)
    }

    /// Every seat whose credential is parked right now, with its deadline as
    /// epoch ms, and every seat whose credential is unusable, with the instant
    /// it was first marked as epoch ms and its fix line. A seat carrying both
    /// marks is in both lists.
    fn credential_marked_seats(&self) -> (Vec<ParkedSeat>, Vec<UnusableSeat>) {
        let now = Instant::now();
        let now_ms = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
        let mut parked = Vec::new();
        let mut unusable = Vec::new();
        for target in self.router.status_targets(now) {
            if let Some(park) = target.gate.credential_park {
                let remaining_ms = i64::try_from(park.remaining.as_millis()).unwrap_or(i64::MAX);
                parked.push(ParkedSeat {
                    state_key: target.state_key.clone(),
                    reason: park.reason,
                    parked_until_ms: now_ms.saturating_add(remaining_ms),
                });
            }
            if let Some(CredentialCondition::Unusable { cause, since_ms }) =
                unusable_condition(&target, now_ms)
            {
                let state = CredentialCondition::Unusable { cause, since_ms };
                unusable.push(UnusableSeat {
                    fix: remedy_sentence(
                        &self.seat_fix(&target.provider_name),
                        self.failure_behind(&state, target.account.as_deref()),
                    ),
                    state_key: target.state_key,
                    reason: EligibilityReason::CredentialUnusable,
                    cause,
                    since_ms,
                });
            }
        }
        (parked, unusable)
    }
}

/// Whether an account's credential can be dispatched on right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialState {
    /// No unusable mark and no live park.
    Usable,
    /// Marked unusable; only a fixed credential readmits it.
    Unusable,
    /// Parked by an upstream rejection until a deadline.
    Parked,
}

impl CredentialState {
    /// The stable snake_case token for this state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::Unusable => "unusable",
            Self::Parked => "parked",
        }
    }
}

/// One account's credential state with what readmits it. The state is held
/// once, in the needs-attention builder's typed form, so every surface words
/// it through that builder's one function; the wire token and times derive
/// from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountCredential {
    /// The state, with its cause and times.
    pub condition: CredentialCondition,
    /// The bare command that readmits an unusable account, copyable as is;
    /// `None` when no command does or the account is not unusable.
    pub fix: Option<String>,
    /// What readmits an unusable account in plain words when no bare
    /// command does; `None` otherwise.
    pub remediation: Option<String>,
}

impl AccountCredential {
    pub(super) const fn usable() -> Self {
        Self {
            condition: CredentialCondition::Usable,
            fix: None,
            remediation: None,
        }
    }

    /// An account marked unusable for `cause` since `since_ms`, readmitted
    /// by `fix`: its bare command, else its correction.
    #[cfg(test)]
    pub fn unusable(cause: UnusableCause, since_ms: i64, fix: &SeatFix) -> Self {
        let state = CredentialCondition::Unusable { cause, since_ms };
        Self::readmitted_by(state, Remedy::of(fix, None))
    }

    fn readmitted_by(condition: CredentialCondition, remedy: Remedy) -> Self {
        Self {
            condition,
            fix: remedy.fix,
            remediation: remedy.remediation,
        }
    }

    /// An account parked for `reason` until `until_ms`; nothing to run.
    pub const fn parked(reason: UpstreamReason, until_ms: i64) -> Self {
        Self {
            condition: CredentialCondition::Parked { reason, until_ms },
            fix: None,
            remediation: None,
        }
    }

    /// The state's wire token.
    pub const fn state(&self) -> CredentialState {
        match self.condition {
            CredentialCondition::Usable => CredentialState::Usable,
            CredentialCondition::Unusable { .. } => CredentialState::Unusable,
            CredentialCondition::Parked { .. } => CredentialState::Parked,
        }
    }

    /// Epoch-ms the unusable mark was first set; `None` unless unusable.
    pub const fn since_ms(&self) -> Option<i64> {
        match self.condition {
            CredentialCondition::Unusable { since_ms, .. } => Some(since_ms),
            CredentialCondition::Usable | CredentialCondition::Parked { .. } => None,
        }
    }

    /// Epoch-ms the park lapses into a re-test; `None` unless parked.
    pub const fn until_ms(&self) -> Option<i64> {
        match self.condition {
            CredentialCondition::Parked { until_ms, .. } => Some(until_ms),
            CredentialCondition::Usable | CredentialCondition::Unusable { .. } => None,
        }
    }
}

/// The unusable mark of `target`, dated against `now_ms`.
fn unusable_condition(target: &RouteTargetStatus, now_ms: i64) -> Option<CredentialCondition> {
    let mark = target.gate.credential_unusable?;
    Some(CredentialCondition::Unusable {
        cause: mark.cause,
        since_ms: epoch_ms_before(now_ms, mark.since_elapsed),
    })
}

fn epoch_ms_before(now_ms: i64, elapsed: Duration) -> i64 {
    now_ms.saturating_sub(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

fn epoch_ms_after(now_ms: i64, remaining: Duration) -> i64 {
    now_ms.saturating_add(i64::try_from(remaining.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
impl StatusRouterView {
    /// The unusable seats of [`Self::served_doctor_inputs`].
    pub fn unusable_seats_for_tests(&self) -> Vec<UnusableSeat> {
        self.credential_marked_seats().1
    }
}

#[cfg(test)]
#[path = "router_view_account_tests.rs"]
mod account_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_router::Config;

    fn handle() -> StatusRouterHandle {
        let router = Router::new(Arc::new(Config::default()));
        StatusRouterHandle::new(Arc::new(ArcSwap::from_pointee(router)))
    }

    #[test]
    fn every_view_read_method_resolves_on_a_default_router() {
        let handle = handle();
        let view = handle.view();

        let _targets: Vec<RouteTargetStatus> = view.route_targets(Instant::now());
        let _pools: Vec<PoolEligibility> = view.pool_eligibility(Instant::now());
        let _fix: SeatFix = view.seat_fix("absent");
        let _learned: Vec<ResolvedEntry> = view.learned_capabilities((
            Instant::now(),
            crate::local_time::unix_ms(time::OffsetDateTime::now_utc()),
        ));
        let _counters: FieldRepairCounters = view.field_repair_counters();
        let _lossy: Vec<LaneLossyRepairs> = view.lossy_repairs_by_lane();
        let _exhaustions: Vec<LaneBudgetExhaustions> = view.budget_exhaustions_by_lane();
        let _per_request: Vec<u64> = view.repairs_per_request();
        let _fidelity: FidelitySnapshot = view.fidelity_snapshot();
        let _wire_check: WireCheckSnapshot = view.wire_check_snapshot();
        let _transit: WireTransitSnapshot = view.wire_transit_snapshot();
        let _lanes: Vec<ResolvedLane> = view.routed_lanes((
            Instant::now(),
            crate::local_time::unix_ms(time::OffsetDateTime::now_utc()),
        ));
        let _readings: AccountReadings = view.account_readings(&ObservationStamp::now());
        let _identities: AccountIdentities = view.account_identities();
        let _effective: EffectiveView = view.effective_view(None, None);
        let book = Arc::new(PriceBook::new(std::path::PathBuf::from(
            "absent-prices.json",
        )));
        let _served: ServedInputs = view.served_doctor_inputs(
            WarmReport::not_run(),
            book,
            std::path::PathBuf::from("absent-usage.db"),
        );
    }

    /// Each learned surface takes its rows and what the router does about them
    /// from one read of the registry.
    ///
    /// Mutation check: take the rows from `learned_capability_snapshot` beside
    /// the paired read in any of the three -> red at that surface.
    #[test]
    fn each_learned_surface_reads_the_registry_once() {
        let handle = handle();
        let view = handle.view();
        let now = (Instant::now(), 0);
        let reads = || view.router.learned_registry().snapshot_reads();
        type Surface<'a> = (&'a str, &'a dyn Fn());
        let surfaces: [Surface; 3] = [
            ("health", &|| drop(view.learned_capabilities(now))),
            ("models", &|| drop(view.routed_lanes(now))),
            ("doctor", &|| {
                drop(view.served_doctor_inputs(
                    WarmReport::not_run(),
                    Arc::new(PriceBook::new(PathBuf::from("absent-prices.json"))),
                    PathBuf::from("absent-usage.db"),
                ));
            }),
        ];
        for (name, surface) in surfaces {
            let before = reads();

            surface();

            assert_eq!(reads() - before, 1, "{name}");
        }
    }

    #[test]
    fn view_reads_a_fresh_snapshot_per_call() {
        // Two independent views over the same handle each load their own
        // snapshot; both resolve the read methods without sharing borrow
        // state, confirming `view()` hands out standalone read handles.
        let handle = handle();
        let a = handle.view();
        let b = handle.view();
        assert_eq!(
            a.route_targets(Instant::now()).len(),
            b.route_targets(Instant::now()).len()
        );
    }
}
