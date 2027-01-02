//! The needs-attention item for a request limit that keeps holding requests
//! back, read off `/status/attention` over a real router whose own walk
//! produced every count.
//!
//! Substituted: the upstreams, and both clocks (see `held_clock`), so minutes
//! pass without waiting for them.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use futures::stream::BoxStream;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result};
use routectl_router::{CURRENT_CONFIG_VERSION, Config, ResolvedModel, Router};
use routectl_testkit::ScopedEnv;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use super::held_clock::{HeldClock, with_held_clock};
use super::reload::handle_config_reload;
use super::router_build::build_router_from_config;
use super::serve::build_usage_writer;
use super::test_support::{drain_usage_writer_strict, isolate_usage_db, never_shutdown};
use crate::commands::doctor::daemon_attention::{DaemonAttention, parse, render};
use crate::handlers::status::{DaemonMeta, StatusState, status_router};
use crate::server::AppState;
use crate::test_child::current_thread;

const ALIAS: &str = "a";
const KEY_ENV: &str = "ROUTECTL_REQUEST_LIMIT_TEST_KEY";
const HEALTHY: &str = "All routes healthy";
const CAUSE: &str = "Request limit reached, more requests held back than let through";
const FIRST_ITEM: &str = "request_limit_reached:m0";
const SECOND_ITEM: &str = "request_limit_reached:m1";

const MINUTE: Duration = Duration::from_mins(1);

struct Upstream {
    answers: bool,
}

#[async_trait::async_trait]
impl Provider for Upstream {
    fn id(&self) -> &'static str {
        "upstream"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(Value::Null)
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("upstream", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        if !self.answers {
            return Err(Error::upstream("upstream", 500, "down"));
        }
        Ok(ChatResponse {
            model: req.model,
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        unreachable!("never streamed")
    }
}

/// One model of the alias's chain: its provider's limit and whether that
/// provider answers.
#[derive(Clone, Copy)]
struct Step {
    limit: Option<u32>,
    answers: bool,
}

const fn limited(rpm: u32) -> Step {
    Step {
        limit: Some(rpm),
        answers: true,
    }
}

/// Models `m0`, `m1`, ... on providers `p0`, `p1`, ..., all in alias
/// [`ALIAS`], in order.
fn router(chain: &[Step]) -> Router {
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 1\n");
    let names: Vec<String> = (0..chain.len()).map(|n| format!("\"m{n}\"")).collect();
    text.push_str(&format!("[aliases]\n{ALIAS} = [{}]\n", names.join(", ")));
    let mut models = BTreeMap::new();
    for (n, step) in chain.iter().enumerate() {
        text.push_str(&format!(
            "[providers.p{n}]\nformat = \"openai-chat\"\nauth = \"bearer\"\n\
             base_url = \"https://p{n}.example.invalid/v1\"\ncredential = \"env://{KEY_ENV}\"\n"
        ));
        if let Some(limit) = step.limit {
            text.push_str(&format!("rpm_limit = {limit}\n"));
        }
        let upstream = Arc::new(Upstream {
            answers: step.answers,
        });
        let model = ResolvedModel::new(format!("m{n}"), format!("p{n}"), upstream, "u");
        models.insert(format!("m{n}"), Arc::new(model));
    }
    let config: Config = toml::from_str(&text).expect("fixture config parses");
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

/// One daemon: its router and the status surface over it.
struct Daemon {
    swap: Arc<ArcSwap<Router>>,
    status: Arc<StatusState>,
}

impl Daemon {
    fn over(router: Router) -> Self {
        let swap = Arc::new(ArcSwap::from_pointee(router));
        let app = AppState::for_test(Arc::clone(&swap));
        let status = Arc::new(StatusState::from_app(&app, None, DaemonMeta::for_test()));
        Self { swap, status }
    }

    /// Send `count` requests one after another; how many were held back.
    async fn send(&self, model: &str, count: usize) -> usize {
        let mut held = 0;
        for _ in 0..count {
            let request = ChatRequest {
                model: model.into(),
                ..Default::default()
            };
            let reply = self.swap.load_full().complete(request).await;
            held += usize::from(matches!(reply, Err(Error::LocallyUnavailable { .. })));
        }
        held
    }

    async fn attention(&self) -> Value {
        let request = Request::get("/status/attention")
            .body(Body::empty())
            .expect("a request");
        let reply = status_router()
            .with_state(Arc::clone(&self.status))
            .oneshot(request)
            .await
            .expect("infallible");
        let bytes = to_bytes(reply.into_body(), usize::MAX).await.expect("body");
        serde_json::from_slice(&bytes).expect("JSON")
    }
}

/// `key state` of every item.
fn listed(attention: &Value) -> Vec<String> {
    attention["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            let text = |field: &str| item[field].as_str().expect("text").to_string();
            format!("{} {}", text("key"), text("state"))
        })
        .collect()
}

fn active(keys: &[&str]) -> Vec<String> {
    keys.iter().map(|key| format!("{key} active")).collect()
}

struct Case {
    name: &'static str,
    chain: &'static [Step],
    /// How long after the step before it each burst of requests arrives.
    bursts: &'static [(Duration, usize)],
    held: usize,
    items: &'static [&'static str],
}

const NOW: Duration = Duration::ZERO;
const DOWN: Step = Step {
    limit: None,
    answers: false,
};
const UP: Step = Step {
    limit: None,
    answers: true,
};

const CASES: [Case; 12] = [
    Case {
        name: "99 of every 100 held over four minutes",
        chain: &[limited(1)],
        bursts: &[(NOW, 100), (MINUTE, 100), (MINUTE, 100), (MINUTE, 100)],
        held: 396,
        items: &[FIRST_ITEM],
    },
    Case {
        name: "30 in ten seconds, 20 held",
        chain: &[limited(10)],
        bursts: &[(NOW, 15), (Duration::from_secs(5), 15)],
        held: 20,
        items: &[],
    },
    Case {
        name: "3 of 50 held, one in each of three minutes",
        chain: &[limited(16)],
        bursts: &[
            (Duration::from_secs(10), 17),
            (MINUTE, 17),
            (Duration::from_secs(57), 16),
        ],
        held: 3,
        items: &[],
    },
    Case {
        name: "a limit of zero, a request in each of three minutes",
        chain: &[limited(0)],
        bursts: &[(NOW, 1), (MINUTE, 1), (MINUTE, 1)],
        held: 3,
        items: &[FIRST_ITEM],
    },
    Case {
        name: "a limit of zero, requests in two minutes only",
        chain: &[limited(0)],
        bursts: &[(NOW, 50), (MINUTE, 50)],
        held: 100,
        items: &[],
    },
    Case {
        name: "a limit of zero, held in the window's first, third and last minute",
        chain: &[limited(0)],
        bursts: &[
            (NOW, 1),
            (Duration::from_mins(2), 1),
            (Duration::from_mins(2), 1),
        ],
        held: 3,
        items: &[FIRST_ITEM],
    },
    Case {
        name: "a limit of zero, the first of three minutes is out of the window",
        chain: &[limited(0)],
        bursts: &[
            (NOW, 1),
            (Duration::from_mins(2), 1),
            (Duration::from_mins(3), 1),
        ],
        held: 3,
        items: &[],
    },
    Case {
        name: "a fallback that answers",
        chain: &[limited(0), UP],
        bursts: &[(NOW, 5), (MINUTE, 5), (MINUTE, 5)],
        held: 0,
        items: &[],
    },
    Case {
        name: "a fallback that fails",
        chain: &[limited(0), DOWN],
        bursts: &[(NOW, 1), (MINUTE, 1), (MINUTE, 1)],
        held: 0,
        items: &[],
    },
    Case {
        name: "two limited models in one chain",
        chain: &[limited(0), limited(0)],
        bursts: &[(NOW, 1), (MINUTE, 1), (MINUTE, 1)],
        held: 3,
        items: &[FIRST_ITEM, SECOND_ITEM],
    },
    Case {
        name: "as many let through as held",
        chain: &[limited(1)],
        bursts: &[(NOW, 2), (MINUTE, 2), (MINUTE, 2)],
        held: 3,
        items: &[],
    },
    Case {
        name: "one more held than let through",
        chain: &[limited(1)],
        bursts: &[(NOW, 2), (MINUTE, 2), (MINUTE, 3)],
        held: 4,
        items: &[FIRST_ITEM],
    },
];

/// Every case is its own daemon, read once after its last burst.
#[test]
fn a_limit_is_listed_once_it_held_most_requests_back_in_three_of_five_minutes() {
    with_held_clock(
        module_path!(),
        "a_limit_is_listed_once_it_held_most_requests_back_in_three_of_five_minutes",
        &[],
        || {
            current_thread(async {
                let clock = HeldClock::hold();
                let mut wrong = Vec::new();
                for case in &CASES {
                    // Arrange
                    let daemon = Daemon::over(router(case.chain));
                    let mut held = 0;
                    for (after, count) in case.bursts {
                        clock.advance(*after);
                        held += daemon.send(ALIAS, *count).await;
                    }
                    assert_eq!(held, case.held, "{}: premise", case.name);

                    // Act
                    let attention = daemon.attention().await;

                    // Assert (collected)
                    let items = listed(&attention);
                    let verdict = &attention["data"]["verdict"];
                    let is_healthy = verdict["text"] == HEALTHY;
                    if items != active(case.items) || is_healthy != case.items.is_empty() {
                        wrong.push(format!("{}: {items:?}, {verdict}", case.name));
                    }
                }
                assert!(wrong.is_empty(), "{wrong:#?}");
            });
        },
    );
}

/// The item in full, on the wire and as `routectl doctor` prints the
/// daemon's list; then the same item recovered once the minutes have passed,
/// with no request in between.
#[test]
fn the_item_reads_the_same_on_every_surface_and_recovers_without_traffic() {
    with_held_clock(
        module_path!(),
        "the_item_reads_the_same_on_every_surface_and_recovers_without_traffic",
        &[],
        || {
            current_thread(async {
                // Arrange
                let clock = HeldClock::hold();
                let daemon = Daemon::over(router(&[limited(1)]));
                for _ in 0..3 {
                    clock.advance(MINUTE);
                    daemon.send(ALIAS, 34).await;
                }

                // Act
                let held = daemon.attention().await;
                clock.advance(Duration::from_mins(3));
                let after = daemon.attention().await;

                // Assert
                let remediation = "raise `rpm_limit` of provider entry `p0` in the config, \
                                   or use an alias with a fallback model";
                let item = &held["data"]["items"][0];
                assert_eq!(held["schema_version"], 1);
                assert_eq!(
                    *item,
                    json!({
                        "key": FIRST_ITEM,
                        "kind": "request_limit_reached",
                        "severity": "degraded",
                        "state": "active",
                        "subject": "m0",
                        "account": null,
                        "cause": CAUSE,
                        "raw_token": "rate_limited (held=99, let_through=3)",
                        "since_ms": item["since_ms"],
                        "until_ms": null,
                        "recovered_at_ms": null,
                        "fix": null,
                        "remediation": remediation,
                        "target": "traffic",
                        "targets": null,
                    })
                );
                assert!(item["since_ms"].is_i64(), "{item:#}");
                assert_eq!(
                    held["data"]["verdict"],
                    json!({
                        "severity": "degraded",
                        "text": format!("m0: {CAUSE}"),
                        "target": "traffic",
                    })
                );
                let lines = printed_by_doctor(&held);
                for line in [
                    format!("  degraded request_limit_reached: m0: {CAUSE}"),
                    format!("      remediation: {remediation}"),
                ] {
                    assert!(lines.contains(&line), "{line}: {lines:#?}");
                }
                assert_eq!(listed(&after), [format!("{FIRST_ITEM} recovered")]);
                assert_eq!(after["data"]["verdict"]["text"], HEALTHY);
            });
        },
    );
}

fn printed_by_doctor(attention: &Value) -> Vec<String> {
    let body = serde_json::to_vec(attention).expect("serializes");
    let parsed = parse(&body).expect("the served list reads");
    render(&DaemonAttention {
        address: "http://127.0.0.1:1/status/attention".to_string(),
        schema_version: parsed.schema_version,
        as_of: parsed.as_of,
        data: parsed.data,
        list: parsed.list,
    })
}

fn file_config(circuit_failures: u32, rpm_limit: u32) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[server]\nhost = \"127.0.0.1\"\nport = 0\n\
         [providers.p0]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1/v1\"\n\
         credential = \"env://{KEY_ENV}\"\nauth = \"bearer\"\n\
         circuit_failures = {circuit_failures}\nrpm_limit = {rpm_limit}\n\
         [models.m0]\nprovider = \"p0\"\nupstream = \"u\"\n"
    )
}

/// A real config reload keeps the item while the limit stays and ends it when
/// the limit changes; a restart starts with nothing counted.
#[test]
fn a_reload_keeps_the_counts_unless_the_limit_changed_and_a_restart_drops_them() {
    let rows = [
        ("another setting changed", file_config(2, 0), "active"),
        ("the limit changed", file_config(5, 9), "recovered"),
    ];
    with_held_clock(
        module_path!(),
        "a_reload_keeps_the_counts_unless_the_limit_changed_and_a_restart_drops_them",
        &[],
        || {
            current_thread(async {
                let _key = ScopedEnv::set(KEY_ENV, "test-key");
                let clock = HeldClock::hold();
                for (name, reloaded, state) in rows {
                    // Arrange
                    let dir = tempfile::tempdir().expect("tempdir");
                    let path = dir.path().join("config.toml");
                    let mut config =
                        routectl_router::parse_config(&file_config(5, 0)).expect("parses");
                    let _usage_dir = isolate_usage_db(&mut config);
                    let config = Arc::new(config);
                    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
                    let build = || build_router_from_config(config.clone(), secrets.clone());
                    let daemon = Daemon::over(build().await.expect("builds"));
                    let (usage, writer) = build_usage_writer(&config);
                    for _ in 0..3 {
                        clock.advance(MINUTE);
                        assert_eq!(daemon.send("m0", 1).await, 1, "{name}: premise");
                    }
                    assert_eq!(
                        listed(&daemon.attention().await),
                        active(&[FIRST_ITEM]),
                        "{name}"
                    );
                    let before = daemon.swap.load_full();

                    // Act
                    std::fs::write(&path, reloaded).expect("write");
                    Box::pin(handle_config_reload(
                        Some(&path),
                        &config,
                        secrets.clone(),
                        &daemon.swap,
                        &usage,
                        &mut never_shutdown(),
                    ))
                    .await
                    .expect("the reload applies")
                    .expect("a new config");
                    let after = daemon.attention().await;
                    let restarted = Daemon::over(build().await.expect("builds"));

                    // Assert
                    assert!(!Arc::ptr_eq(&before, &daemon.swap.load_full()), "{name}");
                    assert_eq!(listed(&after), [format!("{FIRST_ITEM} {state}")], "{name}");
                    let fresh = restarted.attention().await;
                    assert_eq!(listed(&fresh), Vec::<String>::new(), "{name}");
                    drop(usage);
                    drain_usage_writer_strict(writer).await;
                }
            });
        },
    );
}
