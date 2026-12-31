//! Quota headers on answered requests reach the reading history through the
//! assembled daemon: real HTTP into the ingress, a stub upstream whose reply
//! carries the quota family, and the daemon's own writer drained before the
//! ledger is read.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use routectl_auth::{MemoryStore, SecretRef, SecretStore};
use routectl_core::upstream_meta::{AnthropicUnifiedQuota, CodexQuota, UpstreamMeta};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Choice, ChunkChoice, ChunkDelta, Error, Provider, Result,
    test_utils,
};
use routectl_router::{CURRENT_CONFIG_VERSION, Config, ResolvedModel, Router};
use tokio::net::TcpListener;

use super::serve::{DaemonTestSeams, serve_on_listener_with_injected_router};

const WAIT: Duration = Duration::from_mins(1);
const FIVE_HOURS_SECS: i64 = 18_000;

#[derive(Clone, Copy, Debug)]
enum Vendor {
    Anthropic,
    Codex,
}

impl Vendor {
    const fn model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-a",
            Self::Codex => "codex-c",
        }
    }

    const fn account(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic#a",
            Self::Codex => "codex#c",
        }
    }

    /// The quota family of a five-hour window 60% used, resetting in an hour.
    fn quota(self) -> UpstreamMeta {
        let reset = (unix_now() + 3_600).to_string();
        match self {
            Self::Anthropic => {
                let mut quota = AnthropicUnifiedQuota::default();
                quota.utilization = Some("0.60".into());
                quota.extras = vec![("5h-reset".into(), reset)];
                UpstreamMeta::from_anthropic_unified(quota)
            }
            Self::Codex => {
                let mut quota = CodexQuota::default();
                quota.primary_used_percent = Some("60".into());
                quota.primary_reset_at = Some(reset);
                quota.extras = vec![("primary-window-minutes".into(), "300".into())];
                UpstreamMeta::from_codex(quota)
            }
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a post-epoch clock")
        .as_secs()
}

/// Answers every request with `vendor`'s quota family: on the whole reply,
/// or on the first chunk of a stream.
struct QuotaProvider(Vendor);

fn text_chunk(text: &str, finish: Option<&str>, meta: Option<UpstreamMeta>) -> ChatChunk {
    ChatChunk {
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                content: Some(text.into()),
                ..Default::default()
            },
            finish_reason: finish.map(Into::into),
            matched_stop_sequence: None,
        }],
        upstream_meta: meta,
        ..Default::default()
    }
}

#[async_trait]
impl Provider for QuotaProvider {
    fn id(&self) -> &'static str {
        "quota-stub"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("quota-stub", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse {
            choices: vec![Choice {
                index: 0,
                message: test_utils::assistant_text_msg("ok"),
                finish_reason: Some("stop".into()),
                matched_stop_sequence: None,
                logprobs: None,
            }],
            upstream_meta: Some(self.0.quota()),
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Ok(futures::stream::iter([
            Ok(text_chunk("o", None, Some(self.0.quota()))),
            Ok(text_chunk("k", Some("stop"), None)),
        ])
        .boxed())
    }
}

fn config(usage_db: &Path) -> Config {
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\ndb_path = \"{}\"\n\n\
         [providers.seat_a]\nformat = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\ncredential = \"oauth://anthropic#a\"\nauth = \"bearer\"\n\n\
         [providers.codex_c]\nformat = \"openai-responses\"\nbase_url = \"https://chatgpt.com/backend-api/codex\"\ncredential = \"oauth://codex#c\"\nauth = \"bearer\"\n\n\
         [models.claude-a]\nprovider = \"seat_a\"\nupstream = \"claude-sonnet-4-6\"\n\n\
         [models.codex-c]\nprovider = \"codex_c\"\nupstream = \"gpt-5\"\n",
        usage_db.display()
    );
    routectl_router::parse_config(&text).expect("fixture parses")
}

fn router(config: &Config) -> Router {
    let mut router = Router::new(Arc::new(config.clone()));
    let models: BTreeMap<String, Arc<ResolvedModel>> = [
        (Vendor::Anthropic, "seat_a", "anthropic", "a"),
        (Vendor::Codex, "codex_c", "codex", "c"),
    ]
    .into_iter()
    .map(|(vendor, entry, provider, label)| {
        let stub: Arc<dyn Provider> = Arc::new(QuotaProvider(vendor));
        let model = ResolvedModel::new(vendor.model(), entry, stub, "upstream")
            .with_auth_secret_ref(SecretRef::OAuth {
                provider: provider.into(),
                label: Some(label.into()),
            });
        (vendor.model().to_string(), Arc::new(model))
    })
    .collect();
    router.install_resolved_models(models);
    router
}

/// Send one request through a daemon on the ledger at `usage_db`, then stop
/// the daemon with its writer drained.
async fn serve_one_request(usage_db: &Path, vendor: Vendor, stream: bool) {
    let config = config(usage_db);
    let router = router(&config);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().expect("read addr")
    );
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let (trigger, shutdown) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(serve_on_listener_with_injected_router(
        Arc::new(config),
        listener,
        None,
        Some(secrets),
        DaemonTestSeams {
            injected_router: Some(router),
            shutdown: Some(shutdown),
            must_drain_usage: true,
            ..DaemonTestSeams::default()
        },
    ));
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .expect("client");
    let response = client
        .post(url)
        .json(&serde_json::json!({
            "model": vendor.model(), "stream": stream,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .expect("the daemon answers");
    let status = response.status();
    let body = response.text().await.expect("the whole reply");
    assert!(status.is_success(), "{vendor:?}: {status} {body}");
    trigger.send(()).expect("the daemon holds the trigger");
    tokio::time::timeout(WAIT, daemon)
        .await
        .expect("serve returns after the shutdown trigger")
        .expect("the serve task does not panic")
        .expect("graceful shutdown returns Ok");
}

/// `(account, source, window_secs, used)` of every history row.
fn history(usage_db: &Path) -> Vec<(String, String, i64, f64)> {
    let conn = rusqlite::Connection::open(usage_db).expect("raw open");
    let mut stmt = conn
        .prepare("SELECT account, source, window_secs, used FROM account_readings ORDER BY id")
        .expect("prepare");
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .expect("query")
        .collect::<std::result::Result<_, _>>()
        .expect("rows")
}

#[tokio::test]
async fn a_quota_header_reading_on_an_answered_request_leaves_a_history_row() {
    let rows = [
        ("anthropic whole", Vendor::Anthropic, false),
        ("anthropic streamed", Vendor::Anthropic, true),
        ("codex whole", Vendor::Codex, false),
        ("codex streamed", Vendor::Codex, true),
    ];
    let mut recorded = Vec::new();
    for (name, vendor, stream) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("fixture dir");
        let usage_db = dir.path().join("usage.db");

        // Act
        serve_one_request(&usage_db, vendor, stream).await;

        // Assert
        let requests: i64 = rusqlite::Connection::open(&usage_db)
            .expect("raw open")
            .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
            .expect("count");
        assert_eq!(requests, 1, "{name}: premise, the writer drained");
        recorded.push((name, history(&usage_db)));
    }
    let expected: Vec<_> = rows
        .iter()
        .map(|(name, vendor, _)| {
            let row = (
                vendor.account().to_string(),
                "response".to_string(),
                FIVE_HOURS_SECS,
                0.6,
            );
            (*name, vec![row])
        })
        .collect();
    assert_eq!(recorded, expected);
}
