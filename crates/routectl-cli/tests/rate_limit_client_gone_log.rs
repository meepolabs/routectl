//! A client that closes its connection while a later chain entry still holds
//! the request leaves the earlier entry's 429 in the log as one WARN that
//! carries the request id, through the real server and the production sink.
//! Its own integration binary so the callsites are first registered under
//! this subscriber.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use routectl_cli::log_sink::{self, Clock};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tracing_subscriber::EnvFilter;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

mod common;

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("buffer lock").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    /// The lines written inside the span of request `id`, which renders the
    /// id as its last field.
    fn lines_of_request(&self, id: &str) -> Vec<String> {
        let field = format!(" request_id={id}}}");
        String::from_utf8_lossy(&self.0.lock().expect("buffer lock"))
            .lines()
            .filter(|line| line.contains(&field))
            .map(str::to_owned)
            .collect()
    }
}

/// Announces the request, then does not answer it.
struct Holds(Arc<Notify>);

impl Respond for Holds {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        self.0.notify_one();
        ResponseTemplate::new(200).set_delay(Duration::from_mins(5))
    }
}

/// When the client closes its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leaves {
    BeforeTheHead,
    /// After the early stream head, which goes out while the walk still runs.
    AfterTheHead,
}

async fn serve(first: &str, second: &str) -> String {
    let entry =
        |base: &str| ProviderEntry::anthropic_api(common::file_ref("k")).with_base_url(base);
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config.providers.insert("p1".into(), entry(first));
    config.providers.insert("p2".into(), entry(second));
    config
        .models
        .insert("m1".into(), ModelEntry::new("p1", "u1"));
    config
        .models
        .insert("m2".into(), ModelEntry::new("p2", "u2"));
    config.aliases.insert(
        "a".into(),
        AliasValue::Chain(vec!["m1".into(), "m2".into()]),
    );
    let config = common::isolate_usage_db(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        routectl_cli::server::serve_on_listener(config, listener, None)
            .await
            .expect("server");
    });
    common::readiness::await_health(&base).await;
    base
}

#[tokio::test]
async fn a_client_that_leaves_mid_walk_leaves_one_warn_with_its_request_id() {
    let buffer = Buffer::default();
    let sink = buffer.clone();
    let _log = tracing::subscriber::set_default(log_sink::subscriber(
        EnvFilter::new("info"),
        move || sink.clone(),
        false,
        Clock::Off,
    ));
    let first = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({
            "type": "error",
            "error": {"type": "rate_limit_error", "message": "slow down"}
        })))
        .mount(&first)
        .await;
    let held = Arc::new(Notify::new());
    let second = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(Holds(Arc::clone(&held)))
        .mount(&second)
        .await;
    let base = serve(&first.uri(), &second.uri()).await;
    let rows = [
        ("gone-complete", false, Leaves::BeforeTheHead),
        ("gone-before-head", true, Leaves::BeforeTheHead),
        ("gone-after-head", true, Leaves::AfterTheHead),
    ];
    for (id, stream, leaves) in rows {
        let send = reqwest::Client::new()
            .post(format!("{base}/v1/messages"))
            .header("anthropic-version", "2023-06-01")
            .header("x-request-id", id)
            .json(&json!({
                "model": "a", "max_tokens": 64, "stream": stream,
                "messages": [{"role": "user", "content": "q"}]
            }))
            .send();

        // Act: the client goes away once the second entry has the request.
        match leaves {
            Leaves::BeforeTheHead => tokio::time::timeout(WAIT, async {
                tokio::select! {
                    answered = send => panic!("{id}: answered {answered:?}"),
                    () = held.notified() => {}
                }
            })
            .await
            .expect("the second entry gets the request"),
            Leaves::AfterTheHead => {
                let head = tokio::time::timeout(WAIT, send).await.expect("a head");
                assert_eq!(head.expect("response").status(), 200, "{id}");
                held.notified().await;
            }
        }

        let own = || buffer.lines_of_request(id);
        let refused = || -> Vec<String> {
            own()
                .into_iter()
                .filter(|line| line.contains(" status=429 "))
                .collect()
        };
        tokio::time::timeout(WAIT, async {
            while refused().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{id}: no line for the 429 in {:#?}", own()));
        let refused = refused();
        assert_eq!(refused.len(), 1, "{id}: {refused:#?}");
        assert!(refused[0].contains("WARN"), "{id}: {refused:?}");
        assert!(refused[0].contains("model=m1"), "{id}: {refused:?}");
        assert!(refused[0].contains("refused_ms_ago="), "{id}: {refused:?}");
        assert!(
            own().iter().all(|line| !line.contains("fallback to next")),
            "{id}: {:#?}",
            own()
        );
    }
}
