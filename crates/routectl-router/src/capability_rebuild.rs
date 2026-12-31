//! Warm rebuild of the learned-capability registry from the usage ledger.
//!
//! On a fresh process start the in-memory [`LearnedCapabilityRegistry`] is
//! empty, so every capability the router previously learned as unsupported
//! (or confirmed working) would have to be re-learned from live traffic. This
//! module replays a bounded slice of the persisted capability-event ledger
//! back through the SAME stage-2 admission calls the live path uses, so the
//! registry answers from history immediately after boot.
//!
//! The ledger lives in a leaf crate this crate does not depend on, so the
//! read is expressed through the [`CapabilityLedgerReader`] dependency-
//! inversion seam: a concrete reader bridging the usage crate to the
//! router-side row type is injected from the binary that owns both clocks and
//! both crates. That bridge owns the wall-clock-to-`Instant` map, the row
//! cap, and writing the boot tombstone; this module owns replay only.
//!
//! # Replay boundary
//!
//! A tombstone row marks the correctness boundary: only events after it are
//! replayed. Which events survive is owned by the pure [`should_replay`]
//! seam so the replay loop stays oblivious. Survivors are replayed in append
//! order (ascending `rowid`), so the negative-then-cleared ordering is
//! deterministic. A row's time sets the deadline it gives, and decides one
//! transition: a refused re-probe backs a restriction off only when it is later
//! than the last refusal replayed for it, because its row is appended when its
//! request ends and a refusal that followed it can be appended first.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use routectl_core::capability::{
    BETA_ACCEPTED, EvidenceSource, FailurePhase, MODEL_ACCESS, RECHECK_REFUSED, SignalTier,
    Verdict, is_known_evidence_class, normalize_capability_key,
};

use crate::capability_owner::owner_decision;
use crate::config::ProviderEntry;
use crate::field_verdict_value::{ValueSlot, VerdictValue};
use crate::learned_capability::{
    LearnKey, LearnedCapabilityRegistry, LearnedRegistryEntry, PositiveOutcome,
    RecordedLearnedEntry,
};

/// The catalog version every capability event and tombstone is stamped with.
///
/// Frozen at the last value the baked catalog shipped, so a ledger written by
/// an earlier build keeps a matching stamp. The revision stamp no longer
/// tracks any catalog data; the persisted column stays for compatibility.
pub const FROZEN_CATALOG_VERSION: u32 = 4;

/// The overlay revision every capability event and tombstone is stamped with.
///
/// Zero, the stamp a build without an overlay always wrote. A ledger whose
/// newest tombstone carries another overlay revision is restated past a fresh
/// boundary at this one on the next boot, evicting nothing.
pub const FROZEN_OVERLAY_REVISION: u64 = 0;

/// The replay boundary: the latest tombstone's ledger `rowid` plus the
/// catalog/overlay revision it was stamped with. Events at or before
/// `rowid` predate the boundary; events carrying a different revision are
/// stragglers an old router appended after a reload swap and are not this
/// boot's truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayTombstone {
    /// Implicit ledger rowid of the tombstone row -- the boundary key.
    pub rowid: i64,
    /// Baked catalog version the tombstone was stamped with.
    pub catalog_version: u32,
    /// Catalog-overlay revision the tombstone was stamped with.
    pub overlay_revision: u64,
}

impl ReplayTombstone {
    /// Construct a boundary descriptor from the mapped tombstone columns.
    pub const fn new(rowid: i64, catalog_version: u32, overlay_revision: u64) -> Self {
        Self {
            rowid,
            catalog_version,
            overlay_revision,
        }
    }
}

/// One capability-event ledger row the rebuild consumes, in router-side
/// terms. The verdict/phase/source/tier/evidence-class fields carry the
/// RAW persisted tokens: replay parses them here so an unrecognized token
/// skips the row rather than crashing the boot (open-set tolerance at the
/// rebuild boundary).
///
/// `#[non_exhaustive]` so an additional column can be carried later
/// without a breaking change; the cross-crate reader builds rows through
/// [`CapabilityEventRow::new`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityEventRow {
    /// Implicit ledger rowid -- the insertion-order identity used for the
    /// replay boundary and the replay order.
    pub rowid: i64,
    /// Monotonic instant the event maps to, produced by the bridge's
    /// wall-clock-to-`Instant` clock map. Replay feeds it as `now`. On a clock
    /// that runs [`CapabilityLedgerReader::clock_lead`] ahead of this process's.
    pub observed_at: Instant,
    /// Raw persisted verdict token (`verified`/`broken`/`suspect`/
    /// `cleared`/...).
    pub verdict: String,
    /// Raw persisted phase token, absent for data-free verdicts.
    pub phase: Option<String>,
    /// Raw persisted evidence-source token (`live`/`probe`).
    pub source: String,
    /// Raw persisted signal-tier token, absent for events that carry none.
    pub tier: Option<String>,
    /// Raw persisted evidence-class token. Replay requires a recognized one on
    /// a `verified` or `suspect` row, and on a `broken` row acts on
    /// [`RECHECK_REFUSED`] alone.
    pub evidence_class: Option<String>,
    /// Normalized capability key.
    pub capability: String,
    /// Learned lane (`provider_entry#upstream`) the event was recorded for.
    pub state_key: String,
    /// Kind of the provider entry the event was recorded under, empty when
    /// the row carries none. Normalizes the capability key on replay and is
    /// the recorded half of the owner check.
    pub provider_kind: String,
    /// Baked catalog version in force when the event was written.
    pub catalog_version: u32,
    /// Catalog-overlay revision in force when the event was written.
    pub overlay_revision: u64,
    /// Persisted-token vocabulary version the row was written under; `None`
    /// is the legacy v1 vocabulary. Replay maps the tokens forward to the
    /// current vocabulary before decoding them.
    pub vocab_version: Option<i64>,
    /// Raw persisted value token. Read only for a `field:` row whose
    /// code-owned repair row declares a value (a rewrite or a ceiling), and
    /// decoded strictly against that row; ignored on every other row.
    pub upstream_token: Option<String>,
}

impl CapabilityEventRow {
    /// Construct a row from the mapped ledger columns. Provided because the
    /// type is `#[non_exhaustive]`: the concrete [`CapabilityLedgerReader`]
    /// lives in a different crate and cannot use a struct literal.
    // The row mirrors a wide ledger schema one-to-one; grouping the columns
    // into sub-structs would only leak intermediate types across the crate
    // boundary the reader spans.
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        rowid: i64,
        observed_at: Instant,
        verdict: String,
        phase: Option<String>,
        source: String,
        tier: Option<String>,
        evidence_class: Option<String>,
        capability: String,
        state_key: String,
        provider_kind: String,
        catalog_version: u32,
        overlay_revision: u64,
    ) -> Self {
        Self {
            rowid,
            observed_at,
            verdict,
            phase,
            source,
            tier,
            evidence_class,
            capability,
            state_key,
            provider_kind,
            catalog_version,
            overlay_revision,
            vocab_version: None,
            upstream_token: None,
        }
    }

    /// Stamp the persisted vocabulary version (`None` = legacy v1). Separate
    /// from [`Self::new`] so a reader that predates the column keeps building
    /// legacy rows unchanged.
    #[must_use]
    pub const fn with_vocab_version(mut self, vocab_version: Option<i64>) -> Self {
        self.vocab_version = vocab_version;
        self
    }

    /// Stamp the persisted value token. Separate from [`Self::new`] for the
    /// same reason as [`Self::with_vocab_version`].
    #[must_use]
    pub fn with_upstream_token(mut self, upstream_token: Option<String>) -> Self {
        self.upstream_token = upstream_token;
        self
    }
}

/// Dependency-inversion seam between the usage ledger and the learned
/// registry. The concrete implementation lives in the binary that depends
/// on both the usage crate and the router crate; this crate (and its tests)
/// only ever sees the trait. `Send + Sync` so a caller may hold one behind
/// an `Arc`.
pub trait CapabilityLedgerReader: Send + Sync {
    /// The replay boundary, or `None` when the ledger carries no tombstone.
    /// A missing boundary is fail-closed: [`rebuild_capabilities_into`]
    /// replays nothing and the caller writes a fresh boot tombstone.
    fn tombstone(&self) -> Option<ReplayTombstone>;

    /// Every candidate event row in any order; the rebuild filters through
    /// `should_replay` and sorts by `rowid` itself.
    fn read_events(&self) -> Vec<CapabilityEventRow>;

    /// How far the clock the rows are mapped onto runs ahead of
    /// `Instant::now`. Not zero when `Instant` cannot reach back to the rows.
    fn clock_lead(&self) -> Duration {
        Duration::ZERO
    }
}

/// Whether one event survives the replay boundary. The single pure owner of
/// "which events survive": the rebuild loop is oblivious. Every
/// post-tombstone event replays whatever revision it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayDecision {
    Replay,
    /// At or before the tombstone rowid: this boot has already accounted for
    /// the event. Unconditional -- it applies to every key class.
    SkipBoundary,
}

/// Pure replay-boundary rule. Skips rows at or before the tombstone rowid;
/// the stamped catalog and overlay revisions never decide.
pub const fn should_replay(
    event: &CapabilityEventRow,
    tombstone: &ReplayTombstone,
) -> ReplayDecision {
    if event.rowid <= tombstone.rowid {
        return ReplayDecision::SkipBoundary;
    }
    ReplayDecision::Replay
}

/// Per-rebuild tally, surfaced for boot observability and pinned by tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CapabilityRebuildSummary {
    /// `verified` events replayed as positive observations.
    pub replayed_verified: usize,
    /// `broken`/`suspect` events replayed as negative observations.
    pub replayed_negative: usize,
    /// `cleared` events that removed a resident entry.
    pub replayed_cleared: usize,
    /// `cleared` events with no resident entry to remove (e.g. a cleared
    /// event replayed before its negative, or a seed lift). A `beta:` row
    /// still records its seed-clear marker.
    pub cleared_noop: usize,
    /// Probe-source events replayed through the shared admission arms. A
    /// by-source tally bumped ALONGSIDE the by-verdict counter each probe
    /// row hits -- a probe `broken` row bumps both `replayed_probe` and
    /// `replayed_negative`.
    pub replayed_probe: usize,
    /// Events skipped because a token (source/verdict/tier/phase) was not
    /// recognized.
    pub skipped_unknown: usize,
    /// Always 0: no event is skipped for its stamped catalog / overlay
    /// revision. Kept so the tally's field set is unchanged.
    pub skipped_revision: usize,
    /// Events skipped whole before decoding because their vocabulary version
    /// is unknown to this build or a vocabulary step retires one of their
    /// tokens -- distinct from `skipped_unknown`, which counts a token the
    /// CURRENT vocabulary does not recognize.
    pub skipped_vocab: usize,
    /// Events in the current vocabulary skipped because their lane key does
    /// not parse as a learned lane (`provider_entry#upstream`): every current
    /// fact keys on the lane, so a row keyed any other way names no provider
    /// entry the owner check could hold it to, and no identity this build can
    /// attribute it to.
    pub skipped_lane: usize,
    /// Lane-keyed events skipped because the provider entry their lane names
    /// is absent from the current config, carries a different kind than the
    /// row recorded, or the row recorded no kind: the fact belongs to an
    /// owner the current config no longer egresses to.
    pub skipped_owner: usize,
    /// Events skipped because their capability key lands in the envelope-field
    /// namespace but no field-repair guard could have written them: the key
    /// reaches the namespace only once the lane's key normalization runs, or
    /// the row's source is not live (a probe-sourced `cleared` row excepted).
    /// Replaying one would make a resident field verdict out of evidence the
    /// field-repair guard never produced. Also counts an event under
    /// [`MODEL_ACCESS`], a key that is never persisted.
    pub skipped_namespace: usize,
    /// Field rows whose persisted value token was refused by the strict
    /// decode: each still replayed, as a plain negative carrying no value, so
    /// pre-flight can never apply it as a rewrite.
    pub degraded_value: usize,
}

/// The value each replayed field identity's LATEST row carried, keyed by the
/// identity the learned registry stores it under. Only identities whose
/// code-owned repair row declares a value are tracked.
#[derive(Debug, Default)]
pub struct ReplayedFieldValues {
    latest: HashMap<FieldIdentity, Option<VerdictValue>>,
}

type FieldIdentity = (String, String, String);

impl ReplayedFieldValues {
    /// The value the latest replayed row for this identity carried, or `None`
    /// when it carried none, carried a refused one, or was never replayed.
    #[must_use]
    pub fn value_for(
        &self,
        state_key: &str,
        capability: &str,
        provider_kind: &str,
    ) -> Option<VerdictValue> {
        let identity = (
            state_key.to_string(),
            capability.to_string(),
            provider_kind.to_string(),
        );
        self.latest.get(&identity).copied().flatten()
    }

    /// `recorded` carrying the value its identity's latest replayed row
    /// restored, so a restatement of an entry this replay left resident
    /// persists the value with it.
    #[must_use]
    pub fn attach(&self, recorded: RecordedLearnedEntry) -> RecordedLearnedEntry {
        let value = self.value_for(
            &recorded.entry.state_key,
            &recorded.entry.feature_key,
            &recorded.provider_kind,
        );
        RecordedLearnedEntry {
            entry: LearnedRegistryEntry {
                value,
                ..recorded.entry
            },
            ..recorded
        }
    }

    fn identity(row: &CapabilityEventRow) -> FieldIdentity {
        (
            row.state_key.clone(),
            row.capability.clone(),
            row.provider_kind.clone(),
        )
    }
}

/// Replay a ledger slice into `registry` through the live stage-2 admission
/// calls. Reads the boundary and rows via `reader`, keeps the survivors,
/// replays them in APPEND order (ascending `rowid`), and returns the tally. A
/// missing tombstone replays nothing (fail-closed).
///
/// `providers` is the current `[providers]` table: a lane-keyed row whose
/// provider entry it no longer configures under the recorded kind is skipped
/// (`skipped_owner`), the same owner check the hot-reload carry-over applies.
///
/// Precedence is `rowid` alone, never the mapped `observed_at`. The instant is
/// derived from a persisted wall-clock stamp, so a clock rollback between two
/// appends can map a later-appended row to an earlier instant; ordering by it
/// would replay a settled negative-then-cleared pair backwards and resurrect
/// the cleared negative. `observed_at` is the decay age fed into the admission
/// calls, and decides one state transition: whether a refused re-probe backs a
/// resident restriction off or, no later than its last refusal, only counts.
///
/// The entries are left on the reader's clock, which runs
/// [`CapabilityLedgerReader::clock_lead`] ahead of `Instant::now`: read them
/// against the reader's own present. A registry that goes on to serve is moved
/// onto the process's clock by `Router::rebuild_learned_from_ledger`.
pub fn rebuild_capabilities_into(
    reader: &dyn CapabilityLedgerReader,
    registry: &LearnedCapabilityRegistry,
    providers: &BTreeMap<String, ProviderEntry>,
) -> CapabilityRebuildSummary {
    rebuild_capabilities_with_values(reader, registry, providers).0
}

/// [`rebuild_capabilities_into`], additionally returning the value each
/// replayed field identity carries, for the caller that owns the value store.
pub fn rebuild_capabilities_with_values(
    reader: &dyn CapabilityLedgerReader,
    registry: &LearnedCapabilityRegistry,
    providers: &BTreeMap<String, ProviderEntry>,
) -> (CapabilityRebuildSummary, ReplayedFieldValues) {
    let mut summary = CapabilityRebuildSummary::default();
    let mut values = ReplayedFieldValues::default();
    let Some(tombstone) = reader.tombstone() else {
        return (summary, values);
    };

    let mut rows: Vec<CapabilityEventRow> = Vec::new();
    for row in reader.read_events() {
        // The boundary is checked on the raw row so a pre-boundary row in an
        // unknown vocabulary stays uncounted bookkeeping.
        if should_replay(&row, &tombstone) == ReplayDecision::SkipBoundary {
            continue;
        }
        let row = match crate::capability_vocab::map_to_current(row) {
            Ok(row) => row,
            Err(skip) => {
                tracing::debug!(
                    event = "rebuild_skip",
                    reason = skip.reason(),
                    "capability rebuild skipped a row it cannot map to the current vocabulary",
                );
                summary.skipped_vocab += 1;
                continue;
            }
        };
        let Some(lane) = crate::state_key::StateKey::parse(&row.state_key) else {
            tracing::debug!(
                event = "rebuild_skip",
                reason = "unparseable_lane",
                "capability rebuild skipped a row whose lane key is not a learned lane",
            );
            summary.skipped_lane += 1;
            continue;
        };
        if let Some(reason) = owner_decision(&lane, &row.provider_kind, providers).skip_reason() {
            tracing::debug!(
                event = "rebuild_skip",
                reason,
                "capability rebuild skipped a row whose provider entry no longer owns its lane",
            );
            summary.skipped_owner += 1;
            continue;
        }
        rows.push(row);
    }
    rows.sort_by_key(|row| row.rowid);

    for row in &rows {
        if normalize_capability_key(&row.capability, &row.provider_kind) == MODEL_ACCESS {
            // The key is kept in memory only. A row under it can still be on
            // disk: earlier builds learned under any tool type a client sent,
            // this name included, and such a row is about that tool.
            tracing::debug!(
                event = "rebuild_skip",
                reason = "memory_only_key",
                "capability rebuild skipped a row under a key that is never persisted",
            );
            summary.skipped_namespace += 1;
            continue;
        }
        if let Some(reason) = field_namespace_skip(row) {
            tracing::warn!(
                event = "rebuild_skip",
                reason,
                state_key = %routectl_core::sanitize_for_log(&row.state_key),
                provider_kind = %row.provider_kind,
                "capability rebuild skipped a field-namespace row no field-repair guard \
                 could have written",
            );
            summary.skipped_namespace += 1;
            continue;
        }
        replay_row(row, registry, &mut values, &mut summary);
    }
    (summary, values)
}

/// Why a row the registry would store under a field-namespace key is not a
/// field verdict's own row, or `None` when it is (or is outside the
/// namespace). A field-repair guard writes the exact key it minted, which
/// normalization returns unchanged, and mints a verdict only from a live
/// request. A clear is the one exception to the source rule: a routectl-issued
/// re-check probe retracts a field verdict with a `probe`-sourced `cleared`
/// row, and skipping it would bring the retracted negative back at boot.
fn field_namespace_skip(row: &CapabilityEventRow) -> Option<&'static str> {
    let normalized = normalize_capability_key(&row.capability, &row.provider_kind);
    if !crate::field_capability::capability_key_is_field_verdict(&normalized) {
        return None;
    }
    if normalized != row.capability {
        return Some("normalized_field_namespace");
    }
    let admitted = match EvidenceSource::parse(&row.source) {
        Some(EvidenceSource::Live) => true,
        Some(EvidenceSource::Probe) => row.verdict == Verdict::Cleared.as_str(),
        None => false,
    };
    (!admitted).then_some("non_live_field_namespace")
}

/// Replay one surviving row through the matching admission call. The parsed
/// evidence source is threaded into the admission so probe and live rows
/// share the same arms; an unrecognized source token skips the row with a
/// counter. Nothing here panics.
fn replay_row(
    row: &CapabilityEventRow,
    registry: &LearnedCapabilityRegistry,
    values: &mut ReplayedFieldValues,
    summary: &mut CapabilityRebuildSummary,
) {
    let Some(source) = EvidenceSource::parse(&row.source) else {
        tracing::debug!(
            event = "rebuild_skip",
            reason = "unknown_source",
            source = %row.source,
            "capability rebuild skipped a row with an unrecognized source token",
        );
        summary.skipped_unknown += 1;
        return;
    };

    // The verdict tokens mirror `Verdict::as_str`; the catch-all arm is the
    // open-set skip.
    match row.verdict.as_str() {
        "verified" => {
            // The live positive path always stamps a recognized evidence
            // class; a missing or unrecognized one is malformed -- fail
            // closed rather than mint a positive on unattributable evidence.
            if !evidence_class_recognized(row) {
                skip_unknown_evidence_class(row, summary);
                return;
            }
            // An accepted beta re-probe superseded the negative it settled; a
            // plain positive would be suppressed by the earlier `broken` row.
            let outcome = if row.evidence_class.as_deref() == Some(BETA_ACCEPTED) {
                registry.replay_accepted_beta(
                    &row.state_key,
                    &row.capability,
                    &row.provider_kind,
                    source,
                    row.observed_at,
                )
            } else {
                registry.observe_positive(
                    &row.state_key,
                    &row.capability,
                    &row.provider_kind,
                    source,
                    row.evidence_class.as_deref(),
                    row.observed_at,
                )
            };
            if outcome == PositiveOutcome::Refused {
                tracing::debug!(
                    event = "rebuild_skip",
                    reason = "positive_refused",
                    "capability rebuild skipped a positive the registry refused",
                );
                return;
            }
            summary.replayed_verified += 1;
            bump_probe(source, summary);
        }
        "broken" => {
            if let Some((tier, phase)) = parse_tier_phase(row, summary) {
                reconcile_field_value(row, registry, values, summary);
                if is_refused_recheck(row)
                    && registry.replay_refused_recheck(learn_key(row), row.observed_at)
                {
                    summary.replayed_negative += 1;
                    bump_probe(source, summary);
                } else {
                    mint_negative(row, registry, tier, phase, source, summary);
                }
            }
        }
        "suspect" => {
            // A suspect-absence negative is a positive-detection (F3) signal
            // and always carries a recognized evidence class on the live
            // path. Enforce both on replay: any other phase, or an
            // absent/unrecognized class, is malformed -- skip, fail closed.
            if !evidence_class_recognized(row) {
                skip_unknown_evidence_class(row, summary);
                return;
            }
            let Some((tier, phase)) = parse_tier_phase(row, summary) else {
                return;
            };
            if phase != FailurePhase::F3 {
                tracing::debug!(
                    event = "rebuild_skip",
                    reason = "unexpected_suspect_phase",
                    phase = %phase.as_str(),
                    "capability rebuild skipped a suspect row whose phase was not f3",
                );
                summary.skipped_unknown += 1;
                return;
            }
            mint_negative(row, registry, tier, phase, source, summary);
        }
        "cleared" => {
            values.latest.remove(&ReplayedFieldValues::identity(row));
            if registry.replay_cleared(&row.state_key, &row.capability, &row.provider_kind) {
                summary.replayed_cleared += 1;
            } else {
                summary.cleared_noop += 1;
            }
            bump_probe(source, summary);
        }
        other => {
            tracing::debug!(
                event = "rebuild_skip",
                reason = "unknown_verdict",
                verdict = %other,
                "capability rebuild skipped a row with an unrecognized verdict token",
            );
            summary.skipped_unknown += 1;
        }
    }
}

/// Track the value a field row carries and, when it differs from the value the
/// identity's previous row carried, retire the resident entry first so the row
/// starts a new lifecycle rather than corroborating one recorded for another
/// value -- the same rule a live commit applies.
///
/// A row whose key no value-declaring repair row owns (every catalog key, and
/// every field row whose transform is a drop) is left alone: its token is
/// never read.
fn reconcile_field_value(
    row: &CapabilityEventRow,
    registry: &LearnedCapabilityRegistry,
    values: &mut ReplayedFieldValues,
    summary: &mut CapabilityRebuildSummary,
) {
    let Some(slot) =
        crate::router::value_slot_for_capability(registry.field_repair_table(), &row.capability)
    else {
        return;
    };
    let value = decode_row_value(row, slot, summary);
    let previous = values
        .latest
        .insert(ReplayedFieldValues::identity(row), value);
    if previous.is_some_and(|previous| previous != value)
        && let Some(key) = field_verdict_key(row)
    {
        registry.remove_field_verdict(&key);
    }
}

/// The value `row` carries against `slot`. A missing token is a verdict
/// recorded without a value; a refused one degrades the row to the same and
/// is counted (the decode itself logs the WARN).
fn decode_row_value(
    row: &CapabilityEventRow,
    slot: ValueSlot,
    summary: &mut CapabilityRebuildSummary,
) -> Option<VerdictValue> {
    let token = row.upstream_token.as_deref()?;
    let value = VerdictValue::decode(token, slot);
    if value.is_none() {
        summary.degraded_value += 1;
    }
    value
}

/// Bump the by-source probe tally when the replayed row carried probe
/// evidence. Called alongside each by-verdict counter so a probe row is
/// counted once per arm it reaches.
const fn bump_probe(source: EvidenceSource, summary: &mut CapabilityRebuildSummary) {
    if matches!(source, EvidenceSource::Probe) {
        summary.replayed_probe += 1;
    }
}

/// Whether the row carries a recognized (and present) evidence-class token.
/// A `NULL` class fails the check: the verdicts that reach this predicate
/// (`verified`/`suspect`) always stamp one on the live path.
fn evidence_class_recognized(row: &CapabilityEventRow) -> bool {
    row.evidence_class
        .as_deref()
        .is_some_and(is_known_evidence_class)
}

/// Record the shared skip event + counter for a row skipped on its evidence class.
fn skip_unknown_evidence_class(row: &CapabilityEventRow, summary: &mut CapabilityRebuildSummary) {
    tracing::debug!(
        event = "rebuild_skip",
        reason = "unknown_evidence_class",
        verdict = %row.verdict,
        "capability rebuild skipped a row with a missing or unrecognized evidence class",
    );
    summary.skipped_unknown += 1;
}

/// Parse the tier and phase a negative observation needs, logging and
/// counting a skip on the first missing or unrecognized token. `None` means
/// the caller must skip the row.
fn parse_tier_phase(
    row: &CapabilityEventRow,
    summary: &mut CapabilityRebuildSummary,
) -> Option<(SignalTier, FailurePhase)> {
    let Some(tier) = row.tier.as_deref().and_then(SignalTier::parse) else {
        tracing::debug!(
            event = "rebuild_skip",
            reason = "unknown_tier",
            verdict = %row.verdict,
            "capability rebuild skipped a negative row with a missing or unrecognized tier",
        );
        summary.skipped_unknown += 1;
        return None;
    };
    let Some(phase) = row.phase.as_deref().and_then(FailurePhase::parse) else {
        tracing::debug!(
            event = "rebuild_skip",
            reason = "unknown_phase",
            verdict = %row.verdict,
            "capability rebuild skipped a negative row with a missing or unrecognized phase",
        );
        summary.skipped_unknown += 1;
        return None;
    };
    Some((tier, phase))
}

/// Whether the row records a refused re-probe of a resident negative.
fn is_refused_recheck(row: &CapabilityEventRow) -> bool {
    row.evidence_class.as_deref() == Some(RECHECK_REFUSED)
}

/// The class a negative minted from `row` keeps. A refused re-probe replayed
/// with nothing to back off is an ordinary refusal: kept, its class would be
/// restated at the next boundary and read as another refused re-probe.
fn negative_class(row: &CapabilityEventRow) -> Option<&str> {
    row.evidence_class
        .as_deref()
        .filter(|_| !is_refused_recheck(row))
}

fn learn_key(row: &CapabilityEventRow) -> LearnKey<'_> {
    LearnKey {
        state_key: &row.state_key,
        feature_key_raw: &row.capability,
        provider_kind: &row.provider_kind,
    }
}

/// Replay a parsed negative through the shared admission call, attributing
/// the evidence source the row carried.
fn mint_negative(
    row: &CapabilityEventRow,
    registry: &LearnedCapabilityRegistry,
    tier: SignalTier,
    phase: FailurePhase,
    source: EvidenceSource,
    summary: &mut CapabilityRebuildSummary,
) {
    let recorded = if crate::field_capability::capability_key_is_field_verdict(&row.capability) {
        mint_field_negative(row, registry, tier, phase, source)
    } else {
        registry
            .observe(
                learn_key(row),
                crate::learned_capability::NegativeEvidence {
                    tier,
                    phase,
                    source,
                    evidence_class: negative_class(row),
                },
                row.observed_at,
            )
            .is_some()
    };
    if !recorded {
        tracing::debug!(
            event = "rebuild_skip",
            reason = "field_namespace_refused",
            "capability rebuild skipped a negative the registry refused for its namespace",
        );
        summary.skipped_namespace += 1;
        return;
    }
    summary.replayed_negative += 1;
    bump_probe(source, summary);
}

/// The field-verdict identity an exact field-namespace row is stored under, or
/// `None` when the row's lane is not a learned lane.
fn field_verdict_key(row: &CapabilityEventRow) -> Option<crate::field_verdict::FieldVerdictKey> {
    let lane = crate::state_key::StateKey::parse(&row.state_key)?;
    Some(crate::field_verdict::FieldVerdictKey::from_capability_key(
        lane,
        row.capability.clone(),
        row.provider_kind.clone(),
    ))
}

/// Replay an exact field-namespace negative through the registry's
/// field-verdict entry. `false` when the row's lane is not a learned lane.
fn mint_field_negative(
    row: &CapabilityEventRow,
    registry: &LearnedCapabilityRegistry,
    tier: SignalTier,
    phase: FailurePhase,
    source: EvidenceSource,
) -> bool {
    let Some(key) = field_verdict_key(row) else {
        return false;
    };
    registry.observe_field_verdict(
        &key,
        crate::learned_capability::NegativeEvidence {
            tier,
            phase,
            source,
            evidence_class: negative_class(row),
        },
        row.observed_at,
    );
    true
}

#[cfg(test)]
#[path = "capability_rebuild_tests.rs"]
mod tests;
