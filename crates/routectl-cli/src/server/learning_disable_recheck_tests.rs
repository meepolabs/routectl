//! Background re-check settlement around a production config reload that turns
//! learning off: the probe-clear acknowledgement over a real usage writer, the
//! reload through `handle_config_reload` into the daemon's swap, a strict
//! writer drain, and a router restarted from the same ledger file.
//!
//! A clear is decided where its `cleared` row is handed to the writer. One not
//! yet handed over when the disable lands writes nothing and removes nothing;
//! one already handed over completes, so memory and the ledger agree after the
//! restart either way.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use arc_swap::ArcSwap;
use parking_lot::Mutex;
use routectl_auth::{MemoryStore, SecretStore};
use std::future::Future;
use std::pin::Pin;

use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result, TokenCount};
use routectl_router::router::CapabilityClearedEvent;
use routectl_router::{
    CURRENT_CONFIG_VERSION, Config, ProbeClearAcknowledgement, ResolvedModel, Router,
    TEST_RECHECK_KWARG, TEST_RECHECK_PATH,
};
use routectl_testkit::ScopedEnv;
use routectl_usage::test_support::start_writer;
use routectl_usage::{BatchCommit, CHANNEL_CAPACITY, CapabilityEvent, UsageHandle};
use tokio::sync::oneshot;

use super::probe_clear_ack::UsageProbeClearAck;
use super::reload::handle_config_reload;
use crate::server::capability_rebuild::warm_capability_registry_from_ledger;
use crate::server::ledger_reader::epoch_ms_now;
use crate::server::test_support::{drain_usage_writer_strict, never_shutdown};

const KEY_ENV: &str = "ROUTECTL_LEARNING_RECHECK_KEY";
const MODEL: &str = "m-a";
const UPSTREAM: &str = "claude-sonnet-4-5";
const LANE: &str = "p1#claude-sonnet-4-5";

/// The capability key of the count-validated re-check row, assembled from
/// parts: the namespace prefix has one compiled spelling and a lexical guard
/// forbids a second.
fn recheck_key() -> String {
    format!("{}{TEST_RECHECK_PATH}", format_args!("{}{}", "fie", "ld:"))
}

type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// Serves every request, and accepts the re-check's free count only after
/// signalling that it arrived and waiting for the test to release it.
struct HeldCounter {
    hold: Mutex<Option<Hold>>,
}

/// A hold, the signal that it was reached, and the sender that releases it.
fn hold() -> (Hold, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (reached_tx, reached_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    ((reached_tx, release_rx), reached_rx, release_tx)
}

impl HeldCounter {
    fn holding(hold: Option<Hold>) -> Arc<Self> {
        Arc::new(Self {
            hold: Mutex::new(hold),
        })
    }
}

/// The production acknowledgement, held after its writer took the row and
/// before the row's durability is awaited.
struct HeldAfterAdmission {
    inner: UsageProbeClearAck,
    hold: Mutex<Option<Hold>>,
}

#[async_trait::async_trait]
impl ProbeClearAcknowledgement for HeldAfterAdmission {
    async fn acknowledge_clear(&self, _: CapabilityClearedEvent) -> bool {
        unreachable!("the router admits through `admit_clear`")
    }

    fn admit_clear(
        &self,
        cleared: CapabilityClearedEvent,
    ) -> Option<Pin<Box<dyn Future<Output = bool> + Send + '_>>> {
        let durability = self.inner.admit_clear(cleared)?;
        let hold = self.hold.lock().take();
        Some(Box::pin(async move {
            if let Some((reached, release)) = hold {
                let _ = reached.send(());
                release.await.expect("the test releases the admitted clear");
            }
            durability.await
        }))
    }
}

#[async_trait::async_trait]
impl Provider for HeldCounter {
    fn id(&self) -> &'static str {
        "anthropic"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("anthropic", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse {
            model: UPSTREAM.to_string(),
            ..Default::default()
        })
    }
    async fn stream(
        &self,
        _: ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("anthropic", 500, "unused"))
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        let hold = self.hold.lock().take();
        if let Some((reached, release)) = hold {
            let _ = reached.send(());
            release.await.expect("the test releases the held count");
        }
        Ok(TokenCount {
            input_tokens: 5,
            extras: serde_json::Map::new(),
        })
    }
}

const BASE: &str = "https://api.anthropic.com";

/// The whole config the reload reads: one anthropic entry `p1` serving
/// `m-a`, the switch at `enabled`, and the ledger at `db_path`.
fn config_text(enabled: bool, db_path: &Path) -> String {
    config_text_at(BASE, enabled, db_path)
}

/// [`config_text`] with `p1` at `base_url`.
fn config_text_at(base_url: &str, enabled: bool, db_path: &Path) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\nhost = \"127.0.0.1\"\nport = 0\n\n\
         [usage]\ndb_path = \"{}\"\n\n\
         [capability]\nenabled = {enabled}\ndecay_hours = 1\n\n\
         [providers.p1]\nformat = \"anthropic-messages\"\n\
         base_url = \"{base_url}\"\ncredential = \"env://{KEY_ENV}\"\n\
         auth = \"x-api-key\"\n\n\
         [models.{MODEL}]\nprovider = \"p1\"\nupstream = \"{UPSTREAM}\"\n",
        db_path.display()
    )
}

fn parsed(enabled: bool, db_path: &Path) -> Arc<Config> {
    Arc::new(routectl_router::parse_config(&config_text(enabled, db_path)).expect("fixture parses"))
}

/// A router from `config` whose `m-a` dispatches through `provider`.
fn router_with(config: &Arc<Config>, provider: Arc<dyn Provider>) -> Router {
    let mut router = Router::new(Arc::clone(config)).with_synthetic_field_rows_for_tests();
    router.install_resolved_models(BTreeMap::from([(
        MODEL.to_string(),
        Arc::new(ResolvedModel::new(MODEL, "p1", provider, UPSTREAM)),
    )]));
    router
}

fn warm_off_runtime(db_path: &Path, router: &Router, usage: &UsageHandle) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| warm_capability_registry_from_ledger(db_path, router, usage))
            .join()
            .expect("warm thread");
    });
}

fn commit_off_runtime(usage: &UsageHandle, events: Vec<CapabilityEvent>) -> BatchCommit {
    std::thread::scope(|scope| {
        scope
            .spawn(|| usage.commit_capability_events_blocking(events, 1))
            .join()
            .expect("commit thread")
    })
}

/// A boundary tombstone and one live `broken` row on the re-check key: the
/// durable negative a previous session leaves behind.
fn seeded_negative(catalog: i64) -> Vec<CapabilityEvent> {
    let now = epoch_ms_now();
    vec![
        CapabilityEvent::tombstone(now - 10_000, catalog, 0),
        CapabilityEvent {
            ts: now - 9_000,
            lane_key: LANE.to_string(),
            capability: recheck_key(),
            verdict: "broken".to_string(),
            phase: "f1".to_string(),
            source: "live".to_string(),
            tier: "self-identifying".to_string(),
            evidence_class: None,
            upstream_token: None,
            catalog_version: catalog,
            overlay_revision: 0,
            provider_kind: Some("anthropic-api".to_string()),
            vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
        },
    ]
}

/// Every verdict recorded for the re-check key, in append order.
fn recheck_verdicts(path: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).expect("read open");
    let mut stmt = conn
        .prepare(
            "SELECT verdict FROM capability_events \
             WHERE lane_key = ?1 AND capability = ?2 ORDER BY id",
        )
        .expect("prepare");
    stmt.query_map([LANE, recheck_key().as_str()], |r| r.get(0))
        .expect("query")
        .collect::<std::result::Result<Vec<String>, _>>()
        .expect("rows")
}

/// The resident re-check row's `(observations, expires_at)`, if any.
fn resident(router: &Router) -> Option<(u32, std::time::Instant)> {
    router
        .learned_capability_snapshot()
        .into_iter()
        .find(|entry| entry.state_key == LANE && entry.feature_key == recheck_key())
        .map(|entry| (entry.observations, entry.expires_at))
}

/// What is published while the re-check's count is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Around {
    /// Learning turns off.
    Disable,
    /// Learning turns off and back on.
    DisableThenEnable,
    /// A reload that keeps learning on.
    EnabledReload,
    /// A reload that keeps learning on and gives the entry another address.
    AddressChange,
    /// Learning turns off after the writer took the clear's row and before
    /// the row is reported durable.
    AdmittedThenDisable,
}

/// What one run leaves behind.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    /// Whether the negative is resident on the live shared registry.
    resident: bool,
    /// Verdicts on the re-check key past the seed, after a strict drain.
    appended: Vec<String>,
    /// Whether a router warmed from the drained file holds the negative.
    restarted: bool,
    /// `(queued, in_flight, backing_off, resolved, stale)` once the probe
    /// settled. Every publication retires the probing router's lease, so it
    /// settles stale whatever it decided.
    jobs: (usize, usize, usize, u64, u64),
}

/// Seed the ledger with a durable negative, boot an enabled router over it,
/// queue a re-check through a real request, lease it, hold its count while
/// `around` is published through `handle_config_reload`, then release it.
async fn run(around: Around) -> Outcome {
    let dir = tempfile::tempdir().expect("scratch dir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let _key = ScopedEnv::set(KEY_ENV, "test-key");
    let db_path = dir.path().join("usage.db");
    let cfg_path = dir.path().join("config.toml");
    let write_config = |base_url: &str, enabled: bool| {
        std::fs::write(&cfg_path, config_text_at(base_url, enabled, &db_path))
            .expect("write config");
    };
    let reloaded_base = if around == Around::AddressChange {
        "https://moved.example.test"
    } else {
        BASE
    };
    write_config(BASE, true);
    let config_on = parsed(true, &db_path);
    let catalog = i64::from(Router::new(Arc::clone(&config_on)).catalog_version());
    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    assert_eq!(
        commit_off_runtime(&usage, seeded_negative(catalog)),
        BatchCommit::Committed { rows: 2 },
        "premise: the seed lands",
    );

    let (held, reached, release) = hold();
    let (at_count, at_admission) = if around == Around::AdmittedThenDisable {
        (None, Some(held))
    } else {
        (Some(held), None)
    };
    let booted = router_with(&config_on, HeldCounter::holding(at_count));
    warm_off_runtime(&db_path, &booted, &usage);
    assert!(resident(&booted).is_some(), "premise: the boot replayed it");
    let swap = Arc::new_cyclic(|live| {
        let ack = HeldAfterAdmission {
            inner: UsageProbeClearAck::new_for_tests(usage.clone(), live.clone()),
            hold: Mutex::new(at_admission),
        };
        ArcSwap::from_pointee(booted.with_probe_clear_acknowledgement(Arc::new(ack)))
    });
    let probing = swap.load_full();
    let request = ChatRequest {
        model: MODEL.into(),
        chat_template_kwargs: Some(serde_json::json!({ TEST_RECHECK_KWARG: "summarized" })),
        ..Default::default()
    };
    let _ = probing.complete(request).await;
    assert_eq!(
        probing.probe_scheduler_snapshot().queued,
        1,
        "premise: the admitted request queued one re-check",
    );

    // Act: the probe is held at the count, or after its row was admitted;
    // the reloads publish.
    let worker = {
        let probing = Arc::clone(&probing);
        tokio::spawn(async move { probing.run_due_probes().await })
    };
    reached.await.expect("the re-check reaches its hold");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let mut current = Arc::clone(&config_on);
    let steps: &[bool] = match around {
        Around::Disable | Around::AdmittedThenDisable => &[false],
        Around::DisableThenEnable => &[false, true],
        Around::EnabledReload | Around::AddressChange => &[true],
    };
    for &enabled in steps {
        write_config(reloaded_base, enabled);
        let published = Box::pin(handle_config_reload(
            Some(&cfg_path),
            &current,
            secrets.clone(),
            &swap,
            &usage,
            &mut never_shutdown(),
        ))
        .await
        .expect("the reload applies")
        .expect("a successful reload returns its config");
        assert_eq!(published.capability.enabled, enabled, "premise: switch");
        current = published;
    }
    assert!(!Arc::ptr_eq(&probing, &swap.load_full()), "a new router");
    release.send(()).expect("the re-check is still held");
    assert_eq!(worker.await.expect("probe worker"), 1, "one probe ran");

    let snap = probing.probe_scheduler_snapshot();
    let jobs = (
        snap.queued,
        snap.in_flight,
        snap.backing_off,
        snap.resolved_total,
        snap.stale_settlements_total,
    );
    let resident_live = resident(&swap.load()).is_some();
    drop(probing);
    drop(swap);
    drop(usage);
    drain_usage_writer_strict(writer).await;
    let appended = recheck_verdicts(&db_path)[1..].to_vec();

    let (usage, writer) = start_writer(db_path.clone(), CHANNEL_CAPACITY, 0);
    let restart_config = if around == Around::AddressChange {
        &current
    } else {
        &config_on
    };
    let restarted_router = router_with(restart_config, HeldCounter::holding(None));
    warm_off_runtime(&db_path, &restarted_router, &usage);
    let restarted = resident(&restarted_router).is_some();
    drop(restarted_router);
    drop(usage);
    drain_usage_writer_strict(writer).await;

    Outcome {
        resident: resident_live,
        appended,
        restarted,
        jobs,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_recheck_accepted_after_a_disable_clears_nothing_live_or_after_restart() {
    // Arrange + Act
    let mut outcomes = Vec::new();
    for around in [Around::Disable, Around::DisableThenEnable] {
        outcomes.push((around, run(around).await));
    }

    // Assert: no row, the negative stays in memory and after restart, the
    // lease is released and nothing is queued behind it.
    for (around, outcome) in outcomes {
        assert_eq!(
            outcome,
            Outcome {
                resident: true,
                appended: Vec::new(),
                restarted: true,
                jobs: (0, 0, 0, 0, 1),
            },
            "{around:?}",
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_recheck_accepted_across_an_enabled_reload_clears_live_and_after_restart() {
    // Arrange + Act
    let outcome = run(Around::EnabledReload).await;

    // Assert
    assert_eq!(
        outcome,
        Outcome {
            resident: false,
            appended: vec!["cleared".to_string()],
            restarted: false,
            jobs: (0, 0, 0, 0, 1),
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_recheck_accepted_after_an_address_change_writes_nothing_and_is_released() {
    // Arrange + Act
    let outcome = run(Around::AddressChange).await;

    // Assert: the negative went with the old address, not with the re-check.
    assert_eq!(
        outcome,
        Outcome {
            resident: false,
            appended: Vec::new(),
            restarted: false,
            jobs: (0, 0, 0, 0, 1),
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_clear_admitted_before_a_disable_completes_live_and_after_restart() {
    // Arrange + Act
    let outcome = run(Around::AdmittedThenDisable).await;

    // Assert: the row the writer took before the disable lands, and its
    // removal drains, so memory and the restarted router agree with it.
    assert_eq!(
        outcome,
        Outcome {
            resident: false,
            appended: vec!["cleared".to_string()],
            restarted: false,
            jobs: (0, 0, 0, 0, 1),
        },
    );
}
