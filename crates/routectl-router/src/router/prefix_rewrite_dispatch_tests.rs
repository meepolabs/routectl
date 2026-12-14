//! Dispatch-path wiring of the prefix-rewrite detector.
//!
//! The store itself is unit-tested in `prefix_rewrite.rs`; what is pinned
//! here is the wiring contract: exactly ONE observation per client request
//! (above the chain loop, so retries and fallback hops cannot mint extra
//! epochs), keyed on the inbound session key alone, stamped onto
//! `meta.prefix_epoch_event` on both the completion and streaming paths,
//! logging the INFO advisory at most once per process and never for a
//! compaction reseed, and carried across a hot-reload rebuild by SHARING the
//! store and the latch.

use super::*;
use crate::config::{ProviderEntry, RetryPolicy};
use async_trait::async_trait;
use routectl_core::schema::{Message, MessageContent, Role};
use routectl_testkit::{CapturedEvent, with_capture};

/// A caller-controlled value distinctive enough that any raw rendering of it
/// is unambiguous in a captured event.
const RAW_SESSION_KEY: &str = "sess-prefix-rewrite-canary-4c71";
/// Message of the advisory line. Matches the emit in `prefix_rewrite.rs`.
const REWRITE_NEEDLE: &str = "cache_prefix_rewritten_in_epoch";

/// Every entry fails fallbackably, so the chain is always walked to the end
/// and every retry / hop runs. The detector must be unaffected by that.
struct AlwaysFailing {
    id: String,
}

impl AlwaysFailing {
    fn arc(id: &str) -> Arc<dyn Provider> {
        Arc::new(Self { id: id.into() })
    }
}

#[async_trait]
impl Provider for AlwaysFailing {
    fn id(&self) -> &str {
        &self.id
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response(&self.id, "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::upstream(&self.id, 503, "unavailable"))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream(&self.id, 503, "unavailable"))
    }
}

fn compat_entry() -> ProviderEntry {
    ProviderEntry::openai_compat("https://example.test/v1", "literal:k")
}

/// A router whose `chain` alias walks `entries`, retrying `max_attempts`
/// times per entry -- so one client request drives several dispatch passes.
fn router_over(entries: &[&str], max_attempts: u32) -> Router {
    let mut providers = BTreeMap::new();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    let mut chain: Vec<String> = Vec::new();
    for name in entries {
        providers.insert((*name).to_string(), compat_entry());
        models.insert(
            (*name).to_string(),
            Arc::new(ResolvedModel::new(
                *name,
                *name,
                AlwaysFailing::arc(name),
                "wire-model",
            )),
        );
        chain.push((*name).to_string());
    }
    let config = Config {
        retry: RetryPolicy {
            max_attempts,
            initial_backoff_ms: 1,
            backoff_multiplier: 1.0,
            jitter_ms: 0,
            ..RetryPolicy::default()
        },
        providers,
        aliases: {
            let mut a = BTreeMap::new();
            a.insert("chain".to_string(), AliasValue::Chain(chain));
            a
        },
        ..Config::default()
    };
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn text_msg(text: &str) -> Message {
    Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A request carrying `texts` as its history and the caller-controlled
/// session key the detector keys on.
fn keyed_req(texts: &[&str]) -> ChatRequest {
    let mut req = ChatRequest {
        model: "chain".into(),
        messages: texts.iter().map(|t| text_msg(t)).collect(),
        ..Default::default()
    };
    req.routectl_internal.inbound_session_key = Some(RAW_SESSION_KEY.into());
    req
}

/// The same request shape with NO session key.
fn unkeyed_req(texts: &[&str]) -> ChatRequest {
    ChatRequest {
        model: "chain".into(),
        messages: texts.iter().map(|t| text_msg(t)).collect(),
        ..Default::default()
    }
}

/// The advisory lines among `events`. Asserts first that none of them is a
/// WARN: the line fires on an ordinary session's first rewrite, so it must not
/// read as something needing attention.
fn rewrite_lines(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    let lines: Vec<&CapturedEvent> = events
        .iter()
        .filter(|e| e.message == REWRITE_NEEDLE)
        .collect();
    assert!(
        lines.iter().all(|e| e.level == tracing::Level::INFO),
        "the advisory line must be INFO, got: {lines:?}",
    );
    lines
}

/// Drive one completion request and return its meta plus the captured events.
async fn complete_once(router: &Router, req: ChatRequest) -> (DispatchMeta, Vec<CapturedEvent>) {
    let (dispatched, events) = Box::pin(with_capture(
        router.complete_with_options(req, RouterOptions::new()),
    ))
    .await;
    (dispatched.meta, events)
}

#[tokio::test]
async fn first_request_for_a_session_records_a_baseline_without_classifying() {
    // Arrange
    let router = router_over(&["m1"], 1);

    // Act
    let (meta, events) = Box::pin(complete_once(&router, keyed_req(&["a", "b", "c"]))).await;

    // Assert: a first-seen session has nothing to compare against, so no
    // event code and no advisory line -- the bounded false negative a restart
    // accepts.
    assert_eq!(meta.prefix_epoch_event, None);
    assert!(rewrite_lines(&events).is_empty());
    assert_eq!(router.prefix_epoch_store.len(), 1);
}

#[tokio::test]
async fn a_pure_append_turn_stamps_stable() {
    // Arrange
    let router = router_over(&["m1"], 1);
    Box::pin(complete_once(&router, keyed_req(&["a", "b"]))).await;

    // Act
    let (meta, events) = Box::pin(complete_once(&router, keyed_req(&["a", "b", "c"]))).await;

    // Assert
    assert_eq!(meta.prefix_epoch_event, Some(0));
    assert!(rewrite_lines(&events).is_empty());
}

#[tokio::test]
async fn the_detector_observes_once_per_client_request_not_once_per_attempt() {
    // Arrange: two entries and one same-target retry per request -- three
    // dispatch passes per client request (the first entry, its retry, the
    // second entry). An observation inside the chain loop would advance the
    // epoch on every pass.
    let router = router_over(&["m1", "m2"], 2);
    let (baseline, _) = Box::pin(complete_once(&router, keyed_req(&["a", "b", "c"]))).await;
    assert_eq!(baseline.attempt_count, 3, "the whole chain must be walked");

    // Act: one rewriting request across the same three-pass walk.
    let (meta, events) = Box::pin(complete_once(&router, keyed_req(&["A", "b", "c"]))).await;

    // Assert: exactly one rewrite was observed for the request, so the epoch
    // advanced by one and the next identical turn reads Stable against the
    // reseeded baseline.
    assert_eq!(meta.prefix_epoch_event, Some(1));
    assert_eq!(meta.attempt_count, 3);
    assert_eq!(
        rewrite_lines(&events).len(),
        1,
        "retries and fallback hops must not each emit an observation",
    );
    let (after, _) = Box::pin(complete_once(&router, keyed_req(&["A", "b", "c", "d"]))).await;
    assert_eq!(
        after.prefix_epoch_event,
        Some(0),
        "a single reseed happened, not one per attempt",
    );
}

#[tokio::test]
async fn a_request_without_a_session_key_records_no_state_and_no_line() {
    // Arrange
    let router = router_over(&["m1"], 1);

    // Act: two turns whose prefix visibly changes between them.
    let (first, first_events) =
        Box::pin(complete_once(&router, unkeyed_req(&["a", "b", "c"]))).await;
    let (second, second_events) =
        Box::pin(complete_once(&router, unkeyed_req(&["A", "b", "c"]))).await;

    // Assert
    assert_eq!(first.prefix_epoch_event, None);
    assert_eq!(second.prefix_epoch_event, None);
    assert!(router.prefix_epoch_store.is_empty());
    assert!(rewrite_lines(&first_events).is_empty());
    assert!(rewrite_lines(&second_events).is_empty());
}

/// Two conversations that share an opening, interleaved: B's second message
/// differs from A's, so under one key the second request reads as a rewrite.
type EventCodes = Vec<Option<i64>>;

const INTERLEAVED: [&[&str]; 3] = [&["a", "b", "c"], &["a", "X", "c"], &["a", "b", "c", "d"]];

#[tokio::test]
async fn a_derived_key_is_invisible_to_the_detector_while_a_client_key_is_classified() {
    // A client key on the same interleaving is the positive control: it proves
    // the sequence reads as a rewrite when the detector sees it.
    // (case, derived, per-request event codes, stored sessions, lines)
    let cases: [(&str, bool, EventCodes, usize, usize); 2] = [
        ("client key", false, vec![None, Some(1), Some(1)], 1, 1),
        ("derived key", true, vec![None, None, None], 0, 0),
    ];
    for (name, derived, expected_events, expected_sessions, expected_lines) in cases {
        // Arrange
        let router = router_over(&["m1"], 1);
        let mut events_seen = Vec::new();
        let mut lines = 0;

        // Act
        for texts in INTERLEAVED {
            let mut req = keyed_req(texts);
            req.routectl_internal.inbound_session_key_derived = derived;
            let (meta, events) = Box::pin(complete_once(&router, req)).await;
            events_seen.push(meta.prefix_epoch_event);
            lines += rewrite_lines(&events).len();
        }

        // Assert
        assert_eq!(events_seen, expected_events, "{name}");
        assert_eq!(router.prefix_epoch_store.len(), expected_sessions, "{name}");
        assert_eq!(lines, expected_lines, "{name}");
    }
}

#[tokio::test]
async fn repeated_rewrites_log_exactly_once_per_process_but_keep_stamping_the_event() {
    // Arrange
    let router = router_over(&["m1"], 1);
    Box::pin(complete_once(&router, keyed_req(&["a", "b", "c"]))).await;

    // Act
    let (first, first_events) = Box::pin(complete_once(&router, keyed_req(&["A", "b", "c"]))).await;
    let (second, second_events) =
        Box::pin(complete_once(&router, keyed_req(&["B", "b", "c"]))).await;

    // Assert: the line is edge-triggered per process; the event code carries
    // the unsuppressed volume.
    assert_eq!(rewrite_lines(&first_events).len(), 1);
    assert!(
        rewrite_lines(&second_events).is_empty(),
        "a second rewrite must not log again in the same process",
    );
    assert_eq!(first.prefix_epoch_event, Some(1));
    assert_eq!(
        second.prefix_epoch_event,
        Some(1),
        "every rewritten turn stamps the code even when the line is suppressed",
    );
}

#[tokio::test]
async fn a_shortening_turn_reseeds_with_no_line() {
    // Arrange: a summary-replaces-history compaction -- shorter AND different
    // bytes, which must never read as a client rewrite.
    let router = router_over(&["m1"], 1);
    Box::pin(complete_once(
        &router,
        keyed_req(&["a", "b", "c", "d", "e"]),
    ))
    .await;

    // Act
    let (meta, events) = Box::pin(complete_once(&router, keyed_req(&["summary", "e"]))).await;

    // Assert
    assert_eq!(
        meta.prefix_epoch_event,
        Some(2),
        "the reseed is still recorded for the ledger",
    );
    assert!(
        rewrite_lines(&events).is_empty(),
        "compaction must never produce a false-positive rewrite line",
    );
}

#[tokio::test]
async fn the_streaming_path_stamps_the_event_too() {
    // Arrange
    let router = router_over(&["m1"], 1);
    let (primed, _) = Box::pin(with_capture(
        router.stream_with_options(keyed_req(&["a", "b", "c"]), RouterOptions::new()),
    ))
    .await;
    assert_eq!(primed.meta.prefix_epoch_event, None);

    // Act
    let (dispatched, events) = Box::pin(with_capture(
        router.stream_with_options(keyed_req(&["A", "b", "c"]), RouterOptions::new()),
    ))
    .await;

    // Assert
    assert_eq!(dispatched.meta.prefix_epoch_event, Some(1));
    assert_eq!(rewrite_lines(&events).len(), 1);
}

#[tokio::test]
async fn the_line_carries_only_a_hashed_session_key_lengths_and_the_epoch() {
    // Arrange
    let router = router_over(&["m1"], 1);
    Box::pin(complete_once(&router, keyed_req(&["a", "b", "c"]))).await;

    // Act
    let (_, events) = Box::pin(complete_once(&router, keyed_req(&["A", "b", "c"]))).await;

    // Assert: the payload identifies the session only through the salted
    // hash, and no captured event renders the raw key anywhere.
    let lines = rewrite_lines(&events);
    let line = lines
        .first()
        .unwrap_or_else(|| panic!("expected a rewrite line, got events: {events:?}"));
    assert_eq!(line.target, "routectl_router::router::prefix_rewrite");
    assert_eq!(line.level, tracing::Level::INFO);
    assert_eq!(
        line.field("session_key_hash"),
        Some(
            crate::log_hash::salted_log_hash(RAW_SESSION_KEY)
                .to_string()
                .as_str()
        ),
    );
    assert_ne!(
        line.field("session_key_hash"),
        Some(
            crate::context_trim::fnv1a_hash(RAW_SESSION_KEY.as_bytes())
                .to_string()
                .as_str()
        ),
        "the logged hash must be salted, not the invertible fingerprint hash",
    );
    assert_eq!(line.field("previous_prefix_len"), Some("2"));
    assert_eq!(line.field("prefix_len"), Some("2"));
    assert_eq!(line.field("epoch"), Some("1"));
    let field_names: Vec<&str> = line.fields.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        field_names,
        vec![
            "session_key_hash",
            "previous_prefix_len",
            "prefix_len",
            "epoch",
        ],
        "no prompt bytes and no content fingerprint may ride the line",
    );
    for event in &events {
        assert!(!event.message.contains(RAW_SESSION_KEY));
        for (_, value) in &event.fields {
            assert!(
                !value.contains(RAW_SESSION_KEY),
                "raw session key must never appear in a structured field: {event:?}",
            );
        }
    }
}

#[tokio::test]
async fn a_fresh_router_starts_from_a_first_seen_baseline() {
    // A process restart (or a rebuild with no carry-over) must degrade to a
    // false NEGATIVE -- an unclassified turn -- never to a false positive.
    // Arrange
    let before = router_over(&["m1"], 1);
    Box::pin(complete_once(&before, keyed_req(&["a", "b", "c"]))).await;

    // Act
    let after = router_over(&["m1"], 1);
    let (meta, events) = Box::pin(complete_once(&after, keyed_req(&["A", "b", "c"]))).await;

    // Assert
    assert_eq!(meta.prefix_epoch_event, None);
    assert!(rewrite_lines(&events).is_empty());
}

#[tokio::test]
async fn the_store_survives_a_hot_reload_via_the_carry_over_chain() {
    // Arrange: build a baseline (and an epoch) on the outgoing router.
    let before = router_over(&["m1"], 1);
    Box::pin(complete_once(&before, keyed_req(&["a", "b", "c"]))).await;
    let (rewritten, _) = Box::pin(complete_once(&before, keyed_req(&["A", "b", "c"]))).await;
    assert_eq!(rewritten.prefix_epoch_event, Some(1));
    let mut after = router_over(&["m1"], 1);

    // Act
    after.carry_over_prefix_epochs_from(&before);
    let (stable, _) = Box::pin(complete_once(&after, keyed_req(&["A", "b", "c", "d"]))).await;
    let (again, _) = Box::pin(complete_once(&after, keyed_req(&["Z", "b", "c", "d"]))).await;

    // Assert: the carried baseline classifies the very next turn (no
    // first-seen gap), and the carried epoch counter keeps counting.
    assert_eq!(stable.prefix_epoch_event, Some(0));
    assert_eq!(again.prefix_epoch_event, Some(1));
    assert_eq!(after.prefix_epoch_store.len(), 1);
}

#[tokio::test]
async fn the_carry_over_shares_the_store_rather_than_snapshotting_it() {
    // A snapshotting carry-over loses any observation that lands between the
    // snapshot and the swap -- the request already dispatching against the
    // outgoing Router. Sharing the Arc makes the window unobservable.
    // Arrange
    let before = router_over(&["m1"], 1);
    Box::pin(complete_once(&before, keyed_req(&["a", "b"]))).await;
    let mut after = router_over(&["m1"], 1);

    // Act: carry over, THEN a late observation through the outgoing Router --
    // the order a request in flight across a reload takes.
    after.carry_over_prefix_epochs_from(&before);
    Box::pin(complete_once(&before, keyed_req(&["a", "b", "c"]))).await;

    // Assert: the incoming Router sees the late baseline, so the next turn
    // classifies against `["a", "b", "c"]` rather than the pre-swap snapshot.
    let (stable, _) = Box::pin(complete_once(&after, keyed_req(&["a", "b", "c", "d"]))).await;
    assert_eq!(
        stable.prefix_epoch_event,
        Some(0),
        "an observation racing the swap must not be lost",
    );
    assert_eq!(after.prefix_epoch_store.len(), 1);
}

#[tokio::test]
async fn the_line_stays_once_per_process_across_a_hot_reload() {
    // The latch rides the same carry-over as the store: a per-Router latch
    // would log again on every config reload, so the line's frequency would
    // track reloads rather than rewrites.
    // Arrange: one rewrite on the outgoing Router burns the latch.
    let before = router_over(&["m1"], 1);
    Box::pin(complete_once(&before, keyed_req(&["a", "b", "c"]))).await;
    let (rewritten, before_events) =
        Box::pin(complete_once(&before, keyed_req(&["A", "b", "c"]))).await;
    assert_eq!(rewritten.prefix_epoch_event, Some(1));
    assert_eq!(rewrite_lines(&before_events).len(), 1);
    let mut after = router_over(&["m1"], 1);

    // Act
    after.carry_over_prefix_epochs_from(&before);
    let (again, after_events) = Box::pin(complete_once(&after, keyed_req(&["B", "b", "c"]))).await;

    // Assert: the event code still records the rewrite, the line does not
    // repeat.
    assert_eq!(again.prefix_epoch_event, Some(1));
    assert!(
        rewrite_lines(&after_events).is_empty(),
        "a reload must not re-arm the once-per-process line",
    );
}

#[tokio::test]
async fn the_carry_over_preserves_lru_recency_order() {
    // A carry-over that rebuilt the map would keep every entry but race the
    // eviction frontier across the rebuild. Sharing the store makes the
    // ordering identical by construction, which this pins.
    // Arrange
    let before = router_over(&["m1"], 1);
    let store = &before.prefix_epoch_store;
    let req = keyed_req(&["a", "b"]);
    store.observe("A", &req);
    store.observe("B", &req);
    store.observe("C", &req);
    store.observe("A", &req);
    let mut after = router_over(&["m1"], 1);

    // Act
    after.carry_over_prefix_epochs_from(&before);

    // Assert
    assert_eq!(
        after.prefix_epoch_store.keys_lru_first(),
        vec!["B".to_string(), "C".to_string(), "A".to_string()]
    );
}

/// `keyed_req` with every message as one text block, the one at `marked`
/// carrying a cache marker: the way a client that marks its newest turn
/// sends history.
fn keyed_marked_req(texts: &[&str], marked: usize) -> ChatRequest {
    let mut req = keyed_req(texts);
    for (i, message) in Arc::make_mut(&mut req.messages).iter_mut().enumerate() {
        message.content = MessageContent::Parts(vec![routectl_core::ContentPart::Known(
            routectl_core::KnownContentPart::Text {
                text: texts[i].into(),
                citations: None,
                cache_control: (i == marked).then(routectl_core::CacheControl::ephemeral_5m),
                extras: serde_json::Map::new(),
            },
        )]);
    }
    req
}

#[tokio::test]
async fn a_breakpoint_moved_to_the_newest_turn_stamps_stable_and_an_edit_still_stamps_a_rewrite() {
    // (case, second turn's history, expected event code). The client marks
    // message 2 on turn N, then message 4 on turn N+1, leaving message 2
    // unmarked; the edited row also changes message 1.
    let cases: [(&str, [&str; 6], Option<i64>); 2] = [
        ("marker moved only", ["a", "b", "c", "d", "e", "f"], Some(0)),
        (
            "marker moved and history edited",
            ["a", "B", "c", "d", "e", "f"],
            Some(1),
        ),
    ];
    for (name, second_turn, expected) in cases {
        // Arrange
        let router = router_over(&["m1"], 1);
        Box::pin(complete_once(
            &router,
            keyed_marked_req(&["a", "b", "c", "d"], 2),
        ))
        .await;

        // Act
        let (meta, _) = Box::pin(complete_once(&router, keyed_marked_req(&second_turn, 4))).await;

        // Assert
        assert_eq!(meta.prefix_epoch_event, expected, "{name}");
    }
}
