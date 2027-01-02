//! One `(learned lane, capability)` cell as the read-only surfaces show it.
//!
//! The read-only surfaces that describe learned lanes (the doctor capability
//! matrix and the status learned projection) key them by the
//! `provider_entry#upstream` lane the learned store shares with `capability
//! purge` and `provider probe`. This module builds the lane rows from the
//! config and resolves a cell through the router's precedence seam in display
//! mode, so every such surface reads the same tiers dispatch applies: the operator wire pin, the lane's representability,
//! overrides, the learned registry, and the shipped beta seed. What a learned
//! refusal of a request field does is the router's own answer, read from its
//! routing gates ([`LearnedRefusalAnswers`]).
//!
//! A cell resolves once per nickname on the lane, because an override or a
//! model `header_extras` pin can be nickname-scoped. The cell's lane-wide view
//! holds a value only when every nickname agrees on it; each nickname's own
//! resolution stays available for the disagreeing case.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use routectl_core::capability::Verdict;
use routectl_router::{
    ACTION_MIXED, BetaSeedScope, CellContext, Config, DisplayInputs, Layer, LearnedInput,
    LearnedLaneProjection, LearnedRefusalAnswers, LearnedRegistryEntry, ModelEntry,
    OverrideRegistry, ProviderEntry, RECHECK_BACKSTOP, RefusalAnswer, RefusalEffect, Resolution,
    Routing, SeedCell, SeedClearMarker, StateKey, VerdictValue, Wire, beta_seed_state_for_key,
    dispatch_carries_out, learned_ceiling_is_usable, operator_pins_capability, resolve_display,
};

/// One configured model that dispatches to a lane.
pub struct LaneModel<'a> {
    pub nickname: &'a str,
    pub entry: &'a ModelEntry,
}

/// A lane row: its identity plus the config bindings a cell consults.
pub struct LaneMeta<'a> {
    /// The serialized lane key, or a legacy key verbatim.
    pub lane: String,
    /// The lane's provider entry; `None` for a legacy key with no separator.
    pub provider_entry: Option<String>,
    /// The lane's upstream model id; empty for a legacy key.
    pub upstream: String,
    /// The provider kind (`kind_str`), empty when the entry is not configured.
    pub provider_kind: &'static str,
    /// The configured models that map to the lane, sorted by nickname.
    pub models: Vec<LaneModel<'a>>,
    /// Whether the loaded config still maps the lane.
    pub routed: bool,
}

/// The lane rows, sorted by lane key: the router's learned-lane projection of
/// `config` (a pooled model contributes one lane per member entry) together
/// with every learned key in `entries` the config no longer maps, surfaced
/// unrouted rather than dropped.
pub fn lane_metas<'a>(config: &'a Config, entries: &[LearnedRegistryEntry]) -> Vec<LaneMeta<'a>> {
    let projection = LearnedLaneProjection::from_config(config);
    let mut metas: Vec<LaneMeta<'a>> = projection
        .lanes()
        .iter()
        .map(|projected| LaneMeta {
            lane: projected.lane.as_lane_key().to_string(),
            provider_entry: Some(projected.lane.provider_entry().to_string()),
            upstream: projected.lane.upstream().to_string(),
            provider_kind: projected.provider_kind,
            models: projected
                .nicknames
                .iter()
                .filter_map(|nickname| config.models.get_key_value(nickname))
                .map(|(nickname, entry)| LaneModel { nickname, entry })
                .collect(),
            routed: true,
        })
        .collect();

    let projected: BTreeSet<&str> = projection
        .lanes()
        .iter()
        .map(|lane| lane.lane.as_lane_key())
        .collect();
    let unrouted: BTreeSet<&str> = entries
        .iter()
        .map(|entry| entry.state_key.as_str())
        .filter(|key| !projected.contains(key))
        .collect();
    metas.extend(unrouted.into_iter().map(|key| unrouted_meta(config, key)));
    metas.sort_by(|a, b| a.lane.cmp(&b.lane));
    metas
}

fn unrouted_meta<'a>(config: &Config, key: &str) -> LaneMeta<'a> {
    let parsed = StateKey::parse(key);
    let provider_entry = parsed
        .as_ref()
        .map(|lane| lane.provider_entry().to_string());
    let provider_kind = provider_entry
        .as_deref()
        .map_or("", |entry| provider_kind_for(config, entry));
    LaneMeta {
        lane: key.to_string(),
        provider_entry,
        upstream: parsed.map_or_else(String::new, |lane| lane.upstream().to_string()),
        provider_kind,
        models: Vec::new(),
        routed: false,
    }
}

/// Provider kind (`kind_str`) for a configured provider, or `""` when the
/// provider is absent: an empty kind normalizes as a pass-through, exactly
/// as the override registry treats an unconfigured provider.
fn provider_kind_for(config: &Config, provider: &str) -> &'static str {
    config
        .providers
        .get(provider)
        .map_or("", ProviderEntry::kind_str)
}

/// The learned registry snapshot a cell reads: the entries, the pinned
/// monotonic and epoch-ms clock anchors they were read against (`None` when
/// nothing is resident), what the resident refusals do to later requests,
/// and the seed-clear markers the registry holds.
#[derive(Clone, Copy)]
pub struct LearnedSnapshot<'a> {
    pub entries: &'a [LearnedRegistryEntry],
    pub now: Option<(Instant, i64)>,
    pub refusal_answers: &'a LearnedRefusalAnswers,
    pub seed_clears: &'a [SeedClearMarker],
}

/// Everything a cell resolves against beyond its lane and capability.
pub struct CellSources<'a> {
    pub config: &'a Config,
    pub overrides: &'a OverrideRegistry,
    pub learned: LearnedSnapshot<'a>,
    pub beta_seed: BetaSeedScope,
}

/// One nickname's resolution of a cell, or the lane's own for a lane no
/// model maps (`nickname` is then `None`).
pub struct NicknameCell {
    pub nickname: Option<String>,
    pub resolution: Resolution,
    /// Whether a learned refusal or an operator override restricts the
    /// capability for this nickname: dispatch drops the target or tries it later,
    /// or leaves the capability out or changes it before sending.
    pub is_restricted: bool,
}

/// A resolved `(lane, capability)` cell: the resident learned entry, when
/// one exists, and the per-nickname resolutions.
pub struct LaneCell<'a> {
    pub entry: Option<&'a LearnedRegistryEntry>,
    pub resolved: Vec<NicknameCell>,
}

/// The display signal a nickname's resolution shows. Two nicknames show the
/// same cell exactly when these agree.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub verdict: &'static str,
    pub supported: Option<bool>,
    pub source: Option<&'static str>,
    /// The learned signal's evidence strength; `None` unless the learned
    /// layer is shown.
    pub evidence: Option<&'static str>,
}

impl Shown {
    const fn of(resolution: &Resolution) -> Self {
        Self {
            verdict: resolution.display_verdict(),
            supported: resolution.display_supported(),
            source: resolution.display_source(),
            evidence: resolution.display_evidence(),
        }
    }
}

impl LaneCell<'_> {
    /// The signal every nickname shows, or `None` when any two differ.
    pub fn shown(&self) -> Option<Shown> {
        self.agreed(Shown::of)
    }

    /// The display layer token of the signal every nickname shows; `None`
    /// when the shown signals differ or no tier holds one.
    pub fn layer(&self) -> Option<&'static str> {
        self.shown()
            .and(self.agreed(Resolution::display_layer))
            .flatten()
            .map(Layer::as_str)
    }

    /// The action token every nickname resolves, or `None` when any two
    /// differ.
    pub fn action(&self) -> Option<&'static str> {
        self.agreed(Resolution::as_str)
    }

    /// The tier every nickname's winner beat; `None` when they disagree or
    /// no lower tier had an opinion.
    pub fn overrode_layer(&self) -> Option<&'static str> {
        self.agreed(Resolution::overridden)
            .flatten()
            .map(Layer::as_str)
    }

    /// What the learned refusal behind the cell does to a request, or that it
    /// is due for a re-test; `None` when none acts or is due, when the router
    /// confirms no effect, while a request holds the re-test, or when the
    /// nicknames disagree.
    pub fn refusal_effect(&self) -> Option<RefusalEffect> {
        self.agreed(Resolution::refusal_effect).flatten()
    }

    /// Whether a learned refusal or an operator override restricts the
    /// capability for at least one nickname, the others' agreement aside.
    pub fn is_restricted(&self) -> bool {
        self.resolved.iter().any(|r| r.is_restricted)
    }

    /// Whether every nickname agrees on the shown signal and the action. The
    /// overridden tier alone does not split a cell: it explains the winner,
    /// and [`Self::overrode_layer`] is simply absent when it differs.
    pub fn nicknames_agree(&self) -> bool {
        self.shown().is_some() && self.action().is_some()
    }

    fn agreed<T: PartialEq + Copy>(&self, field: impl Fn(&Resolution) -> T) -> Option<T> {
        let first = field(&self.resolved.first()?.resolution);
        self.resolved
            .iter()
            .all(|r| field(&r.resolution) == first)
            .then_some(first)
    }
}

/// Resolve `capability` on the lane through the seam's display mode, once per
/// nickname through its own override and `header_extras` pin. A lane
/// no model maps resolves once, against the bare provider-entry override and
/// floor (neither exists when the entry is not configured).
pub fn resolve_cell<'a>(
    meta: &LaneMeta,
    capability: &str,
    sources: &CellSources<'a>,
) -> LaneCell<'a> {
    let entry = sources
        .learned
        .entries
        .iter()
        .find(|e| e.state_key == meta.lane && e.feature_key == capability);
    let lane = LaneInputs {
        learned: entry
            .zip(sources.learned.now)
            .and_then(|(entry, (now, _))| LearnedInput::from_entry(entry, now)),
        refusal_answer: sources.learned.refusal_answers.get(&meta.lane, capability),
        seed: seed_cell(meta, capability, sources),
        ctx: cell_context(meta, capability, sources.config),
    };
    let cell = |nickname, resolution: Resolution| NicknameCell {
        nickname,
        is_restricted: restricts(sources.config, &meta.lane, capability, &resolution),
        resolution,
    };
    let resolved = if meta.models.is_empty() {
        vec![cell(
            None,
            resolve_unmapped(meta, capability, sources, lane),
        )]
    } else {
        meta.models
            .iter()
            .map(|model| {
                cell(
                    Some(model.nickname.to_string()),
                    resolve_nickname(meta, model, capability, sources, lane),
                )
            })
            .collect()
    };
    LaneCell { entry, resolved }
}

/// Whether a learned refusal or an operator override keeps a request from
/// getting `capability` on `lane` as asked, before anything is sent: the target
/// is dropped or moved back, or the capability is left out or changed, and
/// dispatch does so on this lane. A repair that waits for a rejection restricts
/// nothing, and neither does a capability the lane is never sent or a legacy key
/// that names no lane. What the shipped seed withholds, or the lane's format
/// cannot carry, is no restriction.
///
/// The tier that acts decides, not the one shown: the seed can act under a
/// learned signal that has no force.
fn restricts(config: &Config, lane: &str, capability: &str, resolution: &Resolution) -> bool {
    let acts = match (resolution.routing(), resolution.wire()) {
        (
            Routing::Drop | Routing::Tail,
            Wire::Send | Wire::Withhold | Wire::Strip | Wire::Adjust,
        )
        | (Routing::Keep, Wire::Withhold | Wire::Strip | Wire::Adjust) => true,
        (Routing::Keep, Wire::Send) => false,
    };
    acts && match resolution.layer() {
        Some(Layer::Learned) => match resolution.refusal_effect() {
            Some(RefusalEffect::Edited(_) | RefusalEffect::MayMove) => true,
            Some(RefusalEffect::Due) | None => false,
        },
        Some(Layer::Override) => StateKey::parse(lane)
            .is_some_and(|lane| dispatch_carries_out(config, &lane, capability, resolution)),
        Some(Layer::Pin | Layer::Representability | Layer::Seed) | None => false,
    }
}

/// One `(lane, capability)` cell's lane-wide view, owned, with the resident
/// learned entry behind it when one exists.
pub struct ResolvedCell {
    pub capability: String,
    /// The signal every nickname shows, or `None` when any two differ.
    pub shown: Option<Shown>,
    /// The action every nickname resolves, or `mixed` when any two differ.
    pub action: &'static str,
    /// What the learned refusal behind the cell does to a request; see
    /// [`LaneCell::refusal_effect`].
    pub refusal_effect: Option<RefusalEffect>,
    /// See [`LaneCell::is_restricted`].
    pub is_restricted: bool,
    pub layer: Option<&'static str>,
    pub entry: Option<LearnedRegistryEntry>,
}

/// One routed lane's cells, one per column, in column order.
pub struct ResolvedLane {
    pub lane: String,
    pub cells: Vec<ResolvedCell>,
}

/// Resolve every column on every routed lane of `metas`, as [`resolve_cell`]
/// does. A lane the config no longer maps is left out.
pub fn resolve_lanes(
    metas: &[LaneMeta],
    columns: &[String],
    sources: &CellSources,
) -> Vec<ResolvedLane> {
    metas
        .iter()
        .filter(|meta| meta.routed)
        .map(|meta| ResolvedLane {
            lane: meta.lane.clone(),
            cells: columns
                .iter()
                .map(|capability| {
                    let cell = resolve_cell(meta, capability, sources);
                    ResolvedCell {
                        capability: capability.clone(),
                        shown: cell.shown(),
                        action: cell.action().unwrap_or(ACTION_MIXED),
                        refusal_effect: cell.refusal_effect(),
                        is_restricted: cell.is_restricted(),
                        layer: cell.layer(),
                        entry: cell.entry.cloned(),
                    }
                })
                .collect(),
        })
        .collect()
}

/// One resident learned entry with the lane-wide view of its own cell.
pub struct ResolvedEntry {
    pub entry: LearnedRegistryEntry,
    /// The action every nickname resolves, or `mixed` when any two differ.
    pub action: &'static str,
    pub layer: Option<&'static str>,
    pub overrode_layer: Option<&'static str>,
    /// The value the learned verdict applies, encoded (`shape:<v>` /
    /// `ceiling:<n>`); `None` when the verdict writes none.
    pub value: Option<String>,
}

/// Resolve the cell of every entry in `sources.learned`, in entry order:
/// each on its own lane row and capability, as [`resolve_cell`] does.
pub fn resolve_entries(sources: &CellSources) -> Vec<ResolvedEntry> {
    let metas = lane_metas(sources.config, sources.learned.entries);
    let by_lane: BTreeMap<&str, &LaneMeta> = metas
        .iter()
        .map(|meta| (meta.lane.as_str(), meta))
        .collect();
    sources
        .learned
        .entries
        .iter()
        .filter_map(|entry| {
            let meta = by_lane.get(entry.state_key.as_str())?;
            let cell = resolve_cell(meta, &entry.feature_key, sources);
            Some(ResolvedEntry {
                entry: entry.clone(),
                action: cell.action().unwrap_or(ACTION_MIXED),
                layer: cell.layer(),
                overrode_layer: cell.overrode_layer(),
                value: encoded_value(entry),
            })
        })
        .collect()
}

/// The value a learned entry's verdict applies, in its persisted token form
/// (`shape:<v>` / `ceiling:<n>`); `None` when the verdict writes none.
pub fn encoded_value(entry: &LearnedRegistryEntry) -> Option<String> {
    entry.value.as_ref().map(VerdictValue::encode)
}

/// A learned output ceiling, decoded from the entry's value, with whether it
/// passes the router's own usable floor, independent of the cell's action: a
/// value below the floor never reads as a working limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnedCeiling {
    pub tokens: u32,
    pub usable: bool,
}

impl LearnedCeiling {
    /// The ceiling `entry`'s verdict applies; `None` with no entry or for a
    /// verdict that writes no ceiling (a drop, a shape, a catalog key).
    pub fn of(entry: Option<&LearnedRegistryEntry>) -> Option<Self> {
        match entry?.value {
            Some(VerdictValue::Ceiling(tokens)) => Some(Self {
                tokens,
                usable: learned_ceiling_is_usable(tokens),
            }),
            _ => None,
        }
    }
}

/// The lane-wide tier inputs every nickname on the lane shares.
#[derive(Clone, Copy)]
struct LaneInputs {
    learned: Option<LearnedInput>,
    refusal_answer: Option<RefusalAnswer>,
    seed: Option<SeedCell>,
    ctx: CellContext,
}

fn resolve_nickname(
    meta: &LaneMeta,
    model: &LaneModel,
    capability: &str,
    sources: &CellSources,
    lane: LaneInputs,
) -> Resolution {
    let provider = meta.provider_entry.as_deref().unwrap_or("");
    resolve_display(DisplayInputs {
        pinned: operator_pins_capability(
            sources.config,
            provider,
            &model.entry.header_extras,
            capability,
        ),
        override_verdict: sources.overrides.resolve(
            provider,
            model.nickname,
            capability,
            meta.provider_kind,
        ),
        learned: lane.learned,
        refusal_answer: lane.refusal_answer,
        seed: lane.seed,
        ctx: lane.ctx,
    })
}

fn resolve_unmapped(
    meta: &LaneMeta,
    capability: &str,
    sources: &CellSources,
    lane: LaneInputs,
) -> Resolution {
    let provider = meta.provider_entry.as_deref();
    resolve_display(DisplayInputs {
        pinned: provider.is_some_and(|provider| {
            operator_pins_capability(sources.config, provider, &BTreeMap::new(), capability)
        }),
        override_verdict: provider.and_then(|provider| {
            sources
                .overrides
                .resolve(provider, "", capability, meta.provider_kind)
        }),
        learned: lane.learned,
        refusal_answer: lane.refusal_answer,
        seed: lane.seed,
        ctx: lane.ctx,
    })
}

/// The cell's context on the lane's own wire. A legacy key with no provider
/// entry has no egress kind, so nothing on it is unrepresentable.
fn cell_context(meta: &LaneMeta, capability: &str, config: &Config) -> CellContext {
    match meta.provider_entry.as_deref() {
        Some(provider) => CellContext::for_lane(config, provider, &meta.upstream, capability),
        None => CellContext::new(capability, &config.capability, None, &meta.upstream),
    }
}

/// The seed's state on a cell, under the lane's kind: cleared when the
/// registry holds a seed-clear marker for the cell under that kind.
fn seed_cell(meta: &LaneMeta, capability: &str, sources: &CellSources) -> Option<SeedCell> {
    beta_seed_state_for_key(sources.beta_seed, meta.provider_kind, capability, || {
        sources.learned.seed_clears.iter().any(|marker| {
            marker.state_key == meta.lane
                && marker.feature_key == capability
                && marker.provider_kind == meta.provider_kind
        })
    })
}

/// A learned entry's instants as epoch milliseconds.
#[derive(Clone, Copy)]
pub struct EntryStamps {
    pub first_seen: i64,
    pub last_seen: i64,
    /// A negative's decay deadline; `None` for a positive, which never decays.
    pub expires_at: Option<i64>,
}

/// Map an entry's instants onto the wall clock through the pinned
/// `(now, now_ms)` anchor pair.
pub fn entry_stamps(entry: &LearnedRegistryEntry, (now, now_ms): (Instant, i64)) -> EntryStamps {
    let negative = !matches!(entry.verdict, Verdict::VerifiedWorking);
    EntryStamps {
        first_seen: epoch_ms(entry.first_seen, now, now_ms),
        last_seen: epoch_ms(entry.last_seen, now, now_ms),
        expires_at: negative.then(|| epoch_ms(entry.expires_at, now, now_ms)),
    }
}

/// The epoch-ms instant a negative lapses into a re-verification under the
/// runtime lapse rule: its decay deadline, or [`RECHECK_BACKSTOP`] past it
/// for a negative the free re-check owns. `None` for a positive, which never
/// decays, and for a backstop past the monotonic clock's range, which the
/// runtime never reaches either. [`EntryStamps::expires_at`] stays the raw
/// deadline.
pub fn lapse_deadline_ms(
    entry: &LearnedRegistryEntry,
    (now, now_ms): (Instant, i64),
) -> Option<i64> {
    if matches!(entry.verdict, Verdict::VerifiedWorking) {
        return None;
    }
    let deadline = if entry.recheck_owned {
        entry.expires_at.checked_add(RECHECK_BACKSTOP)?
    } else {
        entry.expires_at
    };
    Some(epoch_ms(deadline, now, now_ms))
}

/// Map a monotonic instant onto the wall clock through the pinned anchor
/// pair, saturating rather than overflowing at either end.
fn epoch_ms(instant: Instant, now: Instant, now_ms: i64) -> i64 {
    if instant >= now {
        let ahead = instant.duration_since(now).as_millis();
        now_ms.saturating_add(i64::try_from(ahead).unwrap_or(i64::MAX))
    } else {
        let behind = now.duration_since(instant).as_millis();
        now_ms.saturating_sub(i64::try_from(behind).unwrap_or(i64::MAX))
    }
}
