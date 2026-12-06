//! Bounded, in-memory store of per-session anchor records.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lru::LruCache;
use parking_lot::Mutex;
use routectl_core::ChatRequest;
use routectl_router::K_SESSION_CAPACITY;

use super::ratio::{MODEL_RATIO_CAPACITY, RatioSample, model_average_step};
use super::{AnchorKey, AnchorLane, AnchorRecord, MAX_ANCHOR_MODEL_BYTES, RequestIdentity};

/// Bound on the number of anchored (session, requested model) pairs.
/// Matches the session LRU used for K windows and sticky pins, so a
/// session alive there can also hold an anchor.
pub const ANCHOR_CAPACITY: usize = K_SESSION_CAPACITY;

/// A turn's place in one store's order, for one key, reserved at admission
/// before any hashing so a slow-to-measure older request stays older.
///
/// Owns a handle to the store that issued it and the key it was reserved
/// for, so the eventual publication can only land in that store under that
/// key.
#[derive(Debug)]
pub struct TurnTicket {
    store: Arc<Shared>,
    key: AnchorKey,
    turn: u64,
}

impl TurnTicket {
    /// The session's current record, to evaluate the measured request
    /// against. `None` when the session is cold.
    pub fn current_record(&self) -> Option<Arc<AnchorRecord>> {
        self.store.get(&self.key)
    }

    /// Measure the request this turn carries. The only way to obtain a
    /// [`PendingAnchor`], so measurement always follows the reservation.
    pub fn measure(self, req: &ChatRequest, prior_message_count: Option<usize>) -> PendingAnchor {
        PendingAnchor {
            identity: RequestIdentity::measure(req, prior_message_count),
            ticket: self,
        }
    }
}

/// A measured request waiting for its terminal outcome. Not `Clone`:
/// [`PendingAnchor::settle`] consumes it, so a turn settles at most once.
/// Dropping it unsettled publishes nothing.
///
/// ```
/// # use routectl_cli::ingress::anthropic::context_anchor::*;
/// # use routectl_core::ChatRequest;
/// let store = ContextAnchorStore::new();
/// let key = AnchorKey::new("session", "model").unwrap();
/// let pending = store.reserve_turn(key).measure(&ChatRequest::default(), None);
/// let _ = pending.settle(TurnOutcome::Failed);
/// ```
///
/// Settling twice does not compile:
///
/// ```compile_fail,E0382
/// # use routectl_cli::ingress::anthropic::context_anchor::*;
/// # use routectl_core::ChatRequest;
/// let store = ContextAnchorStore::new();
/// let key = AnchorKey::new("session", "model").unwrap();
/// let pending = store.reserve_turn(key).measure(&ChatRequest::default(), None);
/// let _ = pending.settle(TurnOutcome::Failed);
/// let _ = pending.settle(TurnOutcome::Failed);
/// ```
///
/// Nor does copying a measurement to settle it again:
///
/// ```compile_fail,E0599
/// # use routectl_cli::ingress::anthropic::context_anchor::*;
/// # use routectl_core::ChatRequest;
/// let store = ContextAnchorStore::new();
/// let key = AnchorKey::new("session", "model").unwrap();
/// let pending = store.reserve_turn(key).measure(&ChatRequest::default(), None);
/// let copy = pending.clone();
/// let _ = pending.settle(TurnOutcome::Failed);
/// let _ = copy.settle(TurnOutcome::Failed);
/// ```
#[derive(Debug)]
pub struct PendingAnchor {
    ticket: TurnTicket,
    identity: RequestIdentity,
}

impl PendingAnchor {
    /// The measured identity, for checking against the session's anchor.
    pub const fn identity(&self) -> &RequestIdentity {
        &self.identity
    }

    /// Publish this turn into the store and under the key it was reserved
    /// for, if `outcome` is a measured success and no newer turn could
    /// already anchor the session.
    pub fn settle(self, outcome: TurnOutcome) -> SettleOutcome {
        let Self { ticket, identity } = self;
        let Some(record) = measured_record(&identity, ticket.turn, outcome) else {
            return SettleOutcome::NotPublished;
        };
        ticket.store.publish(ticket.key, record)
    }

    /// [`Self::settle`], then learn the turn's real/raw ratio for its pair
    /// and its requested model from `raw_total`, the turn's
    /// `estimate_request(req).total`. A ratio needs a natural completion
    /// with a nonzero input report over at least
    /// [`super::ratio::RATIO_SAMPLE_FLOOR_TOKENS`] raw tokens; unlike the
    /// anchor it does not need the request's digest.
    pub fn settle_measured(self, outcome: TurnOutcome, raw_total: u64) -> SettledTurn {
        let sample = admitted_sample(&outcome, raw_total);
        let store = Arc::clone(&self.ticket.store);
        let key = self.ticket.key.clone();
        let turn = self.ticket.turn;
        let anchor = self.settle(outcome);
        let ratios = sample.map_or_else(RatioOutcome::default, |sample| {
            store.publish_ratios(Some((key.clone(), turn)), &key.requested_model, sample)
        });
        SettledTurn { anchor, ratios }
    }
}

/// The model-ratio update an unkeyed turn may make at settle, bound to the
/// store that issued it. Dropping it unsettled publishes nothing.
#[derive(Debug)]
pub struct ModelRatioSlot {
    store: Arc<Shared>,
    requested_model: String,
}

impl ModelRatioSlot {
    /// Fold the turn's ratio into its requested model's average, under the
    /// same admission rule as [`PendingAnchor::settle_measured`].
    pub fn settle(self, outcome: &TurnOutcome, raw_total: u64) -> SettleOutcome {
        admitted_sample(outcome, raw_total).map_or(SettleOutcome::NotPublished, |sample| {
            self.store
                .publish_ratios(None, &self.requested_model, sample)
                .model
        })
    }
}

/// What settling a keyed turn did to the anchor and to both ratio maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettledTurn {
    /// The anchor record.
    pub anchor: SettleOutcome,
    /// The pair and model ratios.
    pub ratios: RatioOutcome,
}

/// What settling a turn did to the ratio maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RatioOutcome {
    /// The (session, requested model) pair's ratio.
    pub pair: SettleOutcome,
    /// The requested model's average.
    pub model: SettleOutcome,
}

impl Default for RatioOutcome {
    fn default() -> Self {
        Self {
            pair: SettleOutcome::NotPublished,
            model: SettleOutcome::NotPublished,
        }
    }
}

/// The ratios an opening may apply, read once at admission.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RatioSnapshot {
    /// The pair's latest admitted ratio, in permille.
    pub pair_permille: Option<u64>,
    /// The requested model's average ratio, in permille.
    pub model_permille: Option<u64>,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The stream completed naturally.
    Completed {
        /// Lane that actually served the turn.
        served_lane: AnchorLane,
        /// Provider-reported cache-inclusive input total, when reported.
        cache_inclusive_input: Option<u64>,
    },
    /// The turn ended in an error.
    Failed,
    /// The client went away or the stream was interrupted.
    Cancelled,
}

/// What settling a turn did to the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleOutcome {
    /// A new record now anchors the session.
    Published,
    /// A newer turn already anchors the session; nothing changed.
    Superseded,
    /// The outcome carries no usable measurement; nothing changed.
    NotPublished,
}

/// Bounded LRU of [`AnchorKey`] -> immutable [`AnchorRecord`], plus the
/// learned ratios: an LRU of [`AnchorKey`] -> the pair's latest ratio
/// (same capacity and turn order, its own eviction mark) and an LRU of
/// requested model -> average ratio, updated in settle order.
///
/// Turn order is global to the store. `evicted_through` is the newest turn
/// any evicted record carried: a turn at or below it may be older than a
/// record the store has forgotten, so it is refused rather than allowed to
/// republish stale state. Only turns in flight across an eviction pay this.
///
/// Handler flow: [`ContextAnchorStore::reserve_turn`] at admission, then
/// [`TurnTicket::current_record`] and [`TurnTicket::measure`], then
/// [`super::evaluate`] against [`PendingAnchor::identity`], and finally
/// [`PendingAnchor::settle`] with the turn's outcome.
pub struct ContextAnchorStore {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    state: Mutex<StoreState>,
    next_turn: AtomicU64,
}

#[derive(Debug)]
struct StoreState {
    records: LruCache<AnchorKey, Arc<AnchorRecord>>,
    evicted_through: Option<u64>,
    pair_ratios: LruCache<AnchorKey, PairRatio>,
    pair_ratios_evicted_through: Option<u64>,
    model_ratios: LruCache<String, u64>,
}

#[derive(Debug, Clone, Copy)]
struct PairRatio {
    permille: u64,
    turn: u64,
}

impl Default for ContextAnchorStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ContextAnchorStore {
    /// An empty store bounded at the session LRU capacity.
    pub fn new() -> Self {
        let cap = NonZeroUsize::new(ANCHOR_CAPACITY).expect("ANCHOR_CAPACITY > 0");
        let model_cap = NonZeroUsize::new(MODEL_RATIO_CAPACITY).expect("MODEL_RATIO_CAPACITY > 0");
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(StoreState {
                    records: LruCache::new(cap),
                    evicted_through: None,
                    pair_ratios: LruCache::new(cap),
                    pair_ratios_evicted_through: None,
                    model_ratios: LruCache::new(model_cap),
                }),
                next_turn: AtomicU64::new(0),
            }),
        }
    }

    /// The current record for `key`, if any.
    pub fn get(&self, key: &AnchorKey) -> Option<Arc<AnchorRecord>> {
        self.shared.get(key)
    }

    /// Reserve the next turn in this store's order for `key`. Call at
    /// admission, before measuring the request.
    pub fn reserve_turn(&self, key: AnchorKey) -> TurnTicket {
        TurnTicket {
            turn: self.shared.next_turn.fetch_add(1, Ordering::Relaxed),
            store: Arc::clone(&self.shared),
            key,
        }
    }

    /// The pair ratio for `key` (when the turn is keyed) and the average
    /// for `requested_model`, read under one lock. A model name past
    /// [`MAX_ANCHOR_MODEL_BYTES`] has no average.
    pub fn ratio_snapshot(&self, key: Option<&AnchorKey>, requested_model: &str) -> RatioSnapshot {
        let mut state = self.shared.state.lock();
        let pair_permille = key
            .and_then(|key| state.pair_ratios.get(key))
            .map(|pair| pair.permille);
        let model_permille = if requested_model.len() > MAX_ANCHOR_MODEL_BYTES {
            None
        } else {
            state.model_ratios.get(requested_model).copied()
        };
        RatioSnapshot {
            pair_permille,
            model_permille,
        }
    }

    /// The model-ratio update for a turn with no [`AnchorKey`], or `None`
    /// when `requested_model` is past [`MAX_ANCHOR_MODEL_BYTES`].
    pub fn model_ratio_slot(&self, requested_model: &str) -> Option<ModelRatioSlot> {
        (requested_model.len() <= MAX_ANCHOR_MODEL_BYTES).then(|| ModelRatioSlot {
            store: Arc::clone(&self.shared),
            requested_model: requested_model.to_owned(),
        })
    }

    /// Number of pairs holding a ratio.
    pub fn pair_ratio_count(&self) -> usize {
        self.shared.state.lock().pair_ratios.len()
    }

    /// Number of requested models holding an average.
    pub fn model_ratio_count(&self) -> usize {
        self.shared.state.lock().model_ratios.len()
    }

    /// Number of anchored sessions.
    pub fn len(&self) -> usize {
        self.shared.state.lock().records.len()
    }

    /// True when no session is anchored.
    pub fn is_empty(&self) -> bool {
        self.shared.state.lock().records.is_empty()
    }
}

impl Shared {
    fn get(&self, key: &AnchorKey) -> Option<Arc<AnchorRecord>> {
        self.state.lock().records.get(key).cloned()
    }

    fn publish(&self, key: AnchorKey, record: AnchorRecord) -> SettleOutcome {
        let record = Arc::new(record);
        let mut state = self.state.lock();
        let newer_held = state
            .records
            .peek(&key)
            .is_some_and(|held| held.turn > record.turn);
        let maybe_newer_evicted = state
            .evicted_through
            .is_some_and(|through| record.turn <= through);
        if newer_held || maybe_newer_evicted {
            return SettleOutcome::Superseded;
        }
        // `push` also hands back the entry it replaced for this same key;
        // only a different key leaving the cache is an eviction.
        if let Some((evicted_key, evicted)) = state.records.push(key.clone(), record)
            && evicted_key != key
        {
            state.evicted_through = Some(
                state
                    .evicted_through
                    .map_or(evicted.turn, |through| through.max(evicted.turn)),
            );
        }
        SettleOutcome::Published
    }

    /// Store an admitted sample: as the pair's ratio when `pair` is given
    /// and no newer turn could hold it, and into the model's average when
    /// the sample is inside the model band. `requested_model` is already
    /// within [`MAX_ANCHOR_MODEL_BYTES`].
    fn publish_ratios(
        &self,
        pair: Option<(AnchorKey, u64)>,
        requested_model: &str,
        sample: RatioSample,
    ) -> RatioOutcome {
        let model_sample = sample.model_permille();
        let mut state = self.state.lock();
        let pair = pair.map_or(SettleOutcome::NotPublished, |(key, turn)| {
            state.publish_pair_ratio(key, turn, sample.permille())
        });
        let model = model_sample.map_or(SettleOutcome::NotPublished, |permille| {
            state.publish_model_sample(requested_model, permille)
        });
        RatioOutcome { pair, model }
    }
}

impl StoreState {
    fn publish_pair_ratio(&mut self, key: AnchorKey, turn: u64, permille: u64) -> SettleOutcome {
        let newer_held = self
            .pair_ratios
            .peek(&key)
            .is_some_and(|held| held.turn > turn);
        let maybe_newer_evicted = self
            .pair_ratios_evicted_through
            .is_some_and(|through| turn <= through);
        if newer_held || maybe_newer_evicted {
            return SettleOutcome::Superseded;
        }
        if let Some((evicted_key, evicted)) = self
            .pair_ratios
            .push(key.clone(), PairRatio { permille, turn })
            && evicted_key != key
        {
            self.pair_ratios_evicted_through = Some(
                self.pair_ratios_evicted_through
                    .map_or(evicted.turn, |through| through.max(evicted.turn)),
            );
        }
        SettleOutcome::Published
    }

    fn publish_model_sample(&mut self, requested_model: &str, permille: u64) -> SettleOutcome {
        if let Some(average) = self.model_ratios.get_mut(requested_model) {
            *average = model_average_step(Some(*average), permille);
        } else {
            self.model_ratios.push(
                requested_model.to_owned(),
                model_average_step(None, permille),
            );
        }
        SettleOutcome::Published
    }
}

/// The ratio sample a turn offers: a natural completion's reported input
/// over its raw estimate, if admitted.
fn admitted_sample(outcome: &TurnOutcome, raw_total: u64) -> Option<RatioSample> {
    let TurnOutcome::Completed {
        cache_inclusive_input: Some(input),
        ..
    } = outcome
    else {
        return None;
    };
    RatioSample::admit(raw_total, *input)
}

/// The record a turn would publish: only a natural completion that
/// reported its input and whose request could be fingerprinted.
fn measured_record(
    identity: &RequestIdentity,
    turn: u64,
    outcome: TurnOutcome,
) -> Option<AnchorRecord> {
    let TurnOutcome::Completed {
        served_lane,
        cache_inclusive_input: Some(actual_input),
    } = outcome
    else {
        return None;
    };
    Some(AnchorRecord {
        message_count: identity.message_count(),
        prefix_digest: identity.digest()?,
        normalized_estimate: identity.normalized_estimate(),
        actual_input,
        lane: served_lane,
        turn,
    })
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "ratio_store_tests.rs"]
mod ratio_store_tests;
