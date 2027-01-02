//! The `[capability] enabled` master switch over the reasoning-replay learned
//! lifecycle, driven through real dispatch.
//!
//! With the switch off, learned replay state is neither read nor written: a
//! resident negative forces no proactive strip, a concurrent carry is not
//! stripped as a peer probe, a repaired success commits nothing and an
//! unrepaired success clears nothing. The immediate one-shot strip repair a
//! classified replay rejection triggers is not learned state, so it still
//! serves. Each case runs beside an enabled twin on the identical fixture, so
//! the switch is the only input that differs.

use super::super::{DispatchMeta, Router, RouterOptions};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use futures::stream::{self, BoxStream, StreamExt};
use parking_lot::Mutex;
use routectl_core::{
    CODEX_OAUTH, ChatChunk, ChatRequest, ChatResponse, Choice, ChunkChoice, ChunkDelta, Error,
    Message, MessageContent, Provider, ReasoningDetail, ReasoningDetailKind, ReplayScheme, Result,
    Role,
};
use serde_json::json;

use crate::capability_rebuild::{CapabilityEventRow, CapabilityLedgerReader, ReplayTombstone};
use crate::config::Config;
use crate::learned_capability::LearnedRegistryEntry;
use crate::resolved::ResolvedModel;

/// The pinned replay-rejection body, byte-exact (mirrors
/// `replay_repair_tests`). Inline because the fixture corpus never ships; it
/// carries no secret.
const REPLAY_REJECT_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

/// The learned lane the single target keys on (`provider_entry#upstream`).
const LANE: &str = "p1#wire-model";
const KIND: &str = "openai-responses";
/// The learned identity of a codex artifact replayed onto [`LANE`].
const CODEX_REPLAY_KEY: &str = "reasoning_replay:codex";

const PROVIDER_TOML: &str = r#"
[providers.p1]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
credential = "literal:k"
auth = "bearer"
"#;

const ON: bool = true;
const OFF: bool = false;

/// A backend of a configurable replay lane that records, per upstream call,
/// whether the request it was handed still carried a reasoning artifact. It
/// rejects a carried artifact with the proven replay rejection unless
/// `healed`, and always serves a stripped request. `gate`, when set, holds
/// every call until released, so overlapping requests can be in flight at
/// once.
struct RecordingReplayProvider {
    lane: ReplayScheme,
    healed: AtomicBool,
    carried: Mutex<Vec<bool>>,
    gate: Option<Arc<tokio::sync::Barrier>>,
}

impl RecordingReplayProvider {
    fn rejecting(lane: ReplayScheme) -> Self {
        Self {
            lane,
            healed: AtomicBool::new(false),
            carried: Mutex::new(Vec::new()),
            gate: None,
        }
    }

    fn serving(lane: ReplayScheme) -> Self {
        let provider = Self::rejecting(lane);
        provider.healed.store(true, Ordering::SeqCst);
        provider
    }

    fn gated(lane: ReplayScheme, gate: Arc<tokio::sync::Barrier>) -> Self {
        Self {
            gate: Some(gate),
            ..Self::serving(lane)
        }
    }

    /// Per upstream call, in order: whether that call carried an artifact.
    fn carried(&self) -> Vec<bool> {
        self.carried.lock().clone()
    }
}

#[async_trait::async_trait]
impl Provider for RecordingReplayProvider {
    fn id(&self) -> &'static str {
        "replay-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("replay-mock", "unused"))
    }
    fn replay_lane(&self) -> ReplayScheme {
        self.lane
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.admit(&req).await?;
        Ok(success_response())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.admit(&req).await?;
        Ok(stream::once(async { Ok(content_chunk()) }).boxed())
    }
}

impl RecordingReplayProvider {
    /// Record what `req` carried, hold at the gate if any, then refuse a
    /// carried artifact unless healed.
    async fn admit(&self, req: &ChatRequest) -> Result<()> {
        let carries = req
            .messages
            .iter()
            .any(|message| !message.reasoning_details.is_empty());
        self.carried.lock().push(carries);
        if let Some(gate) = &self.gate {
            gate.wait().await;
        }
        if carries && !self.healed.load(Ordering::SeqCst) {
            return Err(Error::upstream("replay-mock", 400, REPLAY_REJECT_BODY));
        }
        Ok(())
    }
}

/// A content-bearing chunk, so the stream walk commits on first content.
fn content_chunk() -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                content: Some("ok".into()),
                ..Default::default()
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        ..Default::default()
    }
}

/// The dispatch surface a row drives.
#[derive(Clone, Copy, Debug)]
enum Surface {
    Complete,
    Stream,
}

/// Dispatch `req` on `surface`, returning whether it served and its meta. A
/// stream is drained to its end, so first-content settlement has run.
async fn dispatch(router: &Router, surface: Surface, req: ChatRequest) -> (bool, DispatchMeta) {
    match surface {
        Surface::Complete => {
            let dispatched = router
                .complete_with_options(req, RouterOptions::default())
                .await;
            (dispatched.result.is_ok(), dispatched.meta)
        }
        Surface::Stream => {
            let dispatched = router
                .stream_with_options(req, RouterOptions::default())
                .await;
            let served = match dispatched.result {
                Ok(body) => body.collect::<Vec<_>>().await.iter().all(Result::is_ok),
                Err(_) => false,
            };
            (served, dispatched.meta)
        }
    }
}

/// Every (surface, switch) row, enabled first so each run shows the twin.
const SURFACE_ROWS: [(Surface, bool); 4] = [
    (Surface::Complete, true),
    (Surface::Complete, false),
    (Surface::Stream, true),
    (Surface::Stream, false),
];

fn success_response() -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        ..Default::default()
    }
}

/// A request whose one assistant turn echoes a codex-lane artifact: nonportable
/// onto a mantle lane, gray onto a gray one.
fn req_carrying_codex() -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![Message {
            role: Role::Assistant,
            content: MessageContent::Text("prior answer".into()),
            reasoning: None,
            reasoning_details: vec![ReasoningDetail {
                kind: ReasoningDetailKind::Encrypted,
                id: Some("rs_1".into()),
                format: Some(CODEX_OAUTH.to_string()),
                index: None,
                payload: json!({"encrypted_content": "opaque"}),
            }],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            refusal: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

/// The config for one switch position; `decay_hours = 0` lapses every
/// negative at once, so its next carry is admitted as a re-probe.
fn config_toml(enabled: bool, decay_hours: Option<u32>) -> String {
    let decay = decay_hours.map_or(String::new(), |hours| format!("decay_hours = {hours}\n"));
    format!("[capability]\nenabled = {enabled}\n{decay}{PROVIDER_TOML}")
}

fn router_with(toml_text: &str, provider: Arc<dyn Provider>) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        "m1".to_string(),
        Arc::new(ResolvedModel::new("m1", "p1", provider, "wire-model")),
    )]));
    router
}

/// A scratch capability-event ledger: the rows a warm rebuild reads back.
struct Ledger(Vec<CapabilityEventRow>);

impl CapabilityLedgerReader for Ledger {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        Some(ReplayTombstone::new(0, crate::FROZEN_CATALOG_VERSION, 0))
    }

    fn read_events(&self) -> Vec<CapabilityEventRow> {
        self.0.clone()
    }
}

/// The `broken` row a committed codex-onto-[`LANE`] replay negative persists.
fn persisted_replay_negative(rowid: i64) -> CapabilityEventRow {
    CapabilityEventRow::new(
        rowid,
        Instant::now(),
        "broken".to_string(),
        Some("f1".to_string()),
        "live".to_string(),
        Some("self-identifying".to_string()),
        None,
        CODEX_REPLAY_KEY.to_string(),
        LANE.to_string(),
        KIND.to_string(),
        crate::FROZEN_CATALOG_VERSION,
        0,
    )
    .with_vocab_version(Some(crate::capability_vocab::CURRENT_VOCAB_VERSION))
}

/// Seed `router` from a ledger holding one persisted replay negative.
fn seed_replay_negative(router: &Router) {
    let summary = router.rebuild_learned_from_ledger(&Ledger(vec![persisted_replay_negative(1)]));
    assert_eq!(
        summary.replayed_negative, 1,
        "premise: the negative replayed"
    );
}

fn replay_entries(router: &Router) -> Vec<LearnedRegistryEntry> {
    router
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.feature_key == CODEX_REPLAY_KEY)
        .collect()
}

#[tokio::test]
async fn disabled_learning_carries_past_a_resident_replay_negative() {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red on
    // the OFF row (the resident negative strips the carry proactively).
    for (surface, enabled) in SURFACE_ROWS {
        // Arrange: a ledger-seeded acting negative for codex onto the lane, and
        // an upstream that serves the carried variant.
        let provider = Arc::new(RecordingReplayProvider::serving(ReplayScheme::Mantle));
        let router = router_with(&config_toml(enabled, None), provider.clone());
        seed_replay_negative(&router);
        let resident_before = replay_entries(&router);

        // Act
        let (served, meta) = dispatch(&router, surface, req_carrying_codex()).await;

        // Assert: only the enabled router strips before sending.
        let row = format!("{surface:?} enabled={enabled}");
        assert!(served, "{row}: served");
        assert_eq!(
            router.shown_refusal_for_tests(LANE, CODEX_REPLAY_KEY),
            (if enabled { "route_away" } else { "none" }, None),
            "{row}: no request is moved over a replayed artifact"
        );
        assert_eq!(
            provider.carried(),
            vec![!enabled],
            "{row}: what each upstream call carried",
        );
        assert_eq!(
            replay_entries(&router),
            resident_before,
            "{row}: the resident negative is unchanged",
        );
        assert!(meta.learned_capabilities.is_empty(), "{row}");
        assert!(meta.cleared_capabilities.is_empty(), "{row}");
    }
}

/// The ledger rows a dispatch's meta persists, mapped as the usage drain maps
/// them: each learned negative a `broken` row, each clear a `cleared` row.
fn persisted_rows(meta: &DispatchMeta, first_rowid: i64) -> Vec<CapabilityEventRow> {
    let learned = meta.learned_capabilities.iter().map(|ev| {
        (
            "broken",
            Some(ev.phase.as_str().to_string()),
            Some(ev.signal_tier.as_str().to_string()),
            ev.state_key.clone(),
            ev.capability_key.clone(),
            ev.provider_kind.clone(),
        )
    });
    let cleared = meta.cleared_capabilities.iter().map(|ev| {
        (
            "cleared",
            None,
            None,
            ev.state_key.clone(),
            ev.capability_key.clone(),
            ev.provider_kind.clone(),
        )
    });
    learned
        .chain(cleared)
        .zip(first_rowid..)
        .map(|((verdict, phase, tier, lane, capability, kind), rowid)| {
            CapabilityEventRow::new(
                rowid,
                Instant::now(),
                verdict.to_string(),
                phase,
                "live".to_string(),
                tier,
                None,
                capability,
                lane,
                kind,
                crate::FROZEN_CATALOG_VERSION,
                0,
            )
            .with_vocab_version(Some(crate::capability_vocab::CURRENT_VOCAB_VERSION))
        })
        .collect()
}

/// The repair records a dispatch carried: (attempted, succeeded, learned).
fn repair_records(meta: &DispatchMeta) -> Vec<(bool, bool, bool)> {
    meta.replay_degradations
        .iter()
        .map(|record| {
            (
                record.repair_attempted,
                record.repair_succeeded,
                record.learned,
            )
        })
        .collect()
}

#[tokio::test]
async fn disabled_learning_repairs_a_cold_replay_rejection_without_learning() {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red on
    // the OFF row (the stripped success commits a negative).
    for (surface, enabled) in SURFACE_ROWS {
        // Arrange: nothing learned; the upstream refuses a carried artifact.
        let provider = Arc::new(RecordingReplayProvider::rejecting(ReplayScheme::Mantle));
        let router = router_with(&config_toml(enabled, None), provider.clone());

        // Act
        let (served, meta) = dispatch(&router, surface, req_carrying_codex()).await;

        // Assert: the immediate repair served on either switch position; only
        // the enabled one learned from it.
        let row = format!("{surface:?} enabled={enabled}");
        assert!(served, "{row}: repair served");
        assert_eq!(
            provider.carried(),
            vec![true, false],
            "{row}: carried attempt, then the stripped repair",
        );
        assert_eq!(
            repair_records(&meta),
            vec![(true, true, enabled)],
            "{row}: the repair record",
        );
        assert_eq!(
            meta.learned_capabilities.len(),
            usize::from(enabled),
            "{row}: committed rows",
        );
        assert!(meta.cleared_capabilities.is_empty(), "{row}: cleared rows");
        assert_eq!(
            replay_entries(&router).len(),
            usize::from(enabled),
            "{row}: resident entries",
        );
    }
}

#[tokio::test]
async fn disabled_learning_leaves_a_lapsed_replay_negative_uncleared() {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red on
    // the OFF row (the carried success clears the lapsed negative).
    for (enabled, cleared) in [(ON, true), (OFF, false)] {
        // Arrange: a ledger-seeded negative that lapses at once (zero-hour
        // decay), and an upstream that now serves the carried variant.
        let provider = Arc::new(RecordingReplayProvider::serving(ReplayScheme::Mantle));
        let toml_text = config_toml(enabled, Some(0));
        let router = router_with(&toml_text, provider.clone());
        seed_replay_negative(&router);
        let resident_before = replay_entries(&router);

        // Act
        let dispatched = router
            .complete_with_options(req_carrying_codex(), RouterOptions::default())
            .await;

        // Assert: the carried variant served outright; only the enabled
        // router cleared the negative and persisted the clear.
        assert!(dispatched.result.is_ok(), "enabled={enabled}: served");
        assert_eq!(provider.carried(), vec![true], "enabled={enabled}: carried");
        assert_eq!(
            dispatched.meta.cleared_capabilities.len(),
            usize::from(cleared),
            "enabled={enabled}: cleared rows",
        );
        let expected_resident = if cleared {
            Vec::new()
        } else {
            resident_before.clone()
        };
        assert_eq!(
            replay_entries(&router),
            expected_resident,
            "enabled={enabled}: resident entries",
        );

        // And a rebuild from the same ledger plus this dispatch's rows reads
        // back the same state.
        let mut ledger = vec![persisted_replay_negative(1)];
        ledger.extend(persisted_rows(&dispatched.meta, 2));
        assert_eq!(
            ledger.len(),
            1 + usize::from(cleared),
            "enabled={enabled}: persisted rows",
        );
        let rebuilt = router_with(&toml_text, provider.clone());
        let _ = rebuilt.rebuild_learned_from_ledger(&Ledger(ledger));
        assert_eq!(
            replay_entries(&rebuilt).len(),
            usize::from(!cleared),
            "enabled={enabled}: entries after the rebuild",
        );
    }
}

#[tokio::test]
async fn disabled_learning_never_strips_an_overlapping_carry_as_a_peer_probe() {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red on
    // the OFF row (the second request finds the slot taken and strips).
    for (enabled, expected_carried) in [(ON, vec![false, true]), (OFF, vec![true, true])] {
        // Arrange: an upstream that holds every call until both requests are
        // in flight, so neither settles before the other is admitted.
        let gate = Arc::new(tokio::sync::Barrier::new(2));
        let provider = Arc::new(RecordingReplayProvider::gated(ReplayScheme::Mantle, gate));
        let router = router_with(&config_toml(enabled, None), provider.clone());

        // Act
        let (first, second) = tokio::join!(
            router.complete_with_options(req_carrying_codex(), RouterOptions::default()),
            router.complete_with_options(req_carrying_codex(), RouterOptions::default()),
        );

        // Assert
        assert!(first.result.is_ok() && second.result.is_ok());
        let mut carried = provider.carried();
        carried.sort_unstable();
        assert_eq!(carried, expected_carried, "enabled={enabled}: carried");
        assert!(replay_entries(&router).is_empty(), "enabled={enabled}");
    }
}

#[tokio::test]
async fn overlapping_requests_both_carry_reasoning_the_lane_accepts() {
    // Arrange: an upstream that holds every call until both are in flight.
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let provider = Arc::new(RecordingReplayProvider::gated(ReplayScheme::Codex, gate));
    let router = router_with(&config_toml(ON, None), provider.clone());

    // Act
    let (first, second) = tokio::join!(
        router.complete_with_options(req_carrying_codex(), RouterOptions::default()),
        router.complete_with_options(req_carrying_codex(), RouterOptions::default()),
    );

    // Assert
    assert!(first.result.is_ok() && second.result.is_ok());
    assert_eq!(provider.carried(), vec![true, true]);
}

/// A learned pair that may not be read now, here because a purge holds it:
/// the reasoning goes out as sent, and its refusal is neither repaired nor
/// learned.
#[tokio::test]
async fn a_pair_that_may_not_be_read_carries_with_no_repair() {
    for surface in [Surface::Complete, Surface::Stream] {
        // Arrange
        let provider = Arc::new(RecordingReplayProvider::rejecting(ReplayScheme::Mantle));
        let router = router_with(&config_toml(ON, None), provider.clone());
        seed_replay_negative(&router);
        let registry = &router.learned_capabilities;
        let crate::learned_capability::PurgePreparation::Reserved(lease) =
            registry.prepare_purge(registry.generation(), LANE, CODEX_REPLAY_KEY, KIND)
        else {
            panic!("premise: the purge holds the pair");
        };

        // Act
        let (served, meta) = dispatch(&router, surface, req_carrying_codex()).await;

        // Assert
        assert!(!served, "{surface:?}");
        assert_eq!(provider.carried(), [true], "{surface:?}");
        assert!(meta.replay_degradations.is_empty(), "{surface:?}");
        assert!(meta.learned_capabilities.is_empty(), "{surface:?}");
        registry.restore_purge(lease);
    }
}

#[tokio::test]
async fn disabled_learning_does_not_apply_or_commit_replay_across_requests_and_rebuild() {
    // Mutation check: drop the switch guard in `plan_replay_carry` -> red on
    // the OFF row (the first repair commits, so the second request strips).
    let off = (
        OFF,
        [vec![true, false], vec![true, false], vec![true, false]],
        0,
    );
    let on = (ON, [vec![true, false], vec![false], vec![false]], 1);
    for (enabled, expected, persisted) in [on, off] {
        // Arrange
        let toml_text = config_toml(enabled, None);
        let provider = Arc::new(RecordingReplayProvider::rejecting(ReplayScheme::Mantle));
        let router = router_with(&toml_text, provider.clone());
        let mut ledger: Vec<CapabilityEventRow> = Vec::new();

        // Act: a cold request, then a second one on the same router.
        let mut carried_per_request = Vec::new();
        for _ in 0..2 {
            let before = provider.carried().len();
            let dispatched = router
                .complete_with_options(req_carrying_codex(), RouterOptions::default())
                .await;
            assert!(dispatched.result.is_ok(), "enabled={enabled}: served");
            let next_rowid = i64::try_from(ledger.len()).expect("small") + 1;
            ledger.extend(persisted_rows(&dispatched.meta, next_rowid));
            carried_per_request.push(provider.carried()[before..].to_vec());
        }
        // Then a third on a router rebuilt from what the two persisted.
        let rebuilt_provider = Arc::new(RecordingReplayProvider::rejecting(ReplayScheme::Mantle));
        let rebuilt = router_with(&toml_text, rebuilt_provider.clone());
        let _ = rebuilt.rebuild_learned_from_ledger(&Ledger(ledger.clone()));
        let third = rebuilt
            .complete_with_options(req_carrying_codex(), RouterOptions::default())
            .await;
        assert!(
            third.result.is_ok(),
            "enabled={enabled}: served after rebuild"
        );
        carried_per_request.push(rebuilt_provider.carried());

        // Assert
        assert_eq!(
            carried_per_request,
            expected.to_vec(),
            "enabled={enabled}: what each request carried",
        );
        assert_eq!(ledger.len(), persisted, "enabled={enabled}: persisted rows");
        assert_eq!(
            replay_entries(&rebuilt).len(),
            persisted,
            "enabled={enabled}: entries after the rebuild",
        );
    }
}

#[tokio::test]
async fn a_gray_lane_replay_rejection_takes_the_ordinary_path_either_way() {
    for enabled in [ON, OFF] {
        // Arrange: a lane with no established replay scheme, so no carry plan
        // is admitted and no rejection is lifted to a replay rejection.
        let provider = Arc::new(RecordingReplayProvider::rejecting(ReplayScheme::Gray));
        let router = router_with(&config_toml(enabled, None), provider.clone());

        // Act
        let dispatched = router
            .complete_with_options(req_carrying_codex(), RouterOptions::default())
            .await;

        // Assert: one carried call, no repair, nothing learned.
        assert!(dispatched.result.is_err(), "enabled={enabled}");
        assert_eq!(provider.carried(), vec![true], "enabled={enabled}: carried");
        assert!(
            dispatched.meta.replay_degradations.is_empty(),
            "enabled={enabled}"
        );
        assert!(
            dispatched.meta.learned_capabilities.is_empty(),
            "enabled={enabled}"
        );
        assert!(replay_entries(&router).is_empty(), "enabled={enabled}");
    }
}

/// A replay refusal read back from the ledger after a restart is due once its
/// window has ended, and no longer while a request carries the artifact. A
/// served carry clears it; when the client leaves it is due again. With
/// learning off nothing is said.
#[tokio::test]
async fn a_due_replay_refusal_says_so_after_a_restart_except_while_a_request_carries_it() {
    const DUE: (&str, Option<&str>) = ("reprobe", Some("due"));
    for leaves in [false, true] {
        // Arrange
        let gate = Arc::new(tokio::sync::Barrier::new(2));
        let upstream = RecordingReplayProvider::gated(ReplayScheme::Mantle, Arc::clone(&gate));
        let provider = Arc::new(upstream);
        let router = Arc::new(router_with(&config_toml(ON, Some(0)), provider.clone()));
        seed_replay_negative(&router);
        let off = router_with(&config_toml(OFF, Some(0)), provider.clone());
        seed_replay_negative(&off);
        let shown = |router: &Router| router.shown_refusal_for_tests(LANE, CODEX_REPLAY_KEY);
        assert_eq!([shown(&router), shown(&off)], [DUE, ("none", None)]);

        // Act
        let sender = Arc::clone(&router);
        let request = tokio::spawn(async move {
            dispatch(&sender, Surface::Complete, req_carrying_codex()).await
        });
        while provider.carried().is_empty() {
            tokio::task::yield_now().await;
        }
        let held = shown(&router);
        if leaves {
            request.abort();
        } else {
            gate.wait().await;
        }
        let ended = request.await;

        // Assert
        assert_eq!(held, ("reprobe", None), "leaves={leaves}");
        assert_eq!(ended.is_err(), leaves, "premise");
        if leaves {
            assert_eq!(shown(&router), DUE);
        } else {
            assert!(replay_entries(&router).is_empty(), "served, so cleared");
        }
    }
}
