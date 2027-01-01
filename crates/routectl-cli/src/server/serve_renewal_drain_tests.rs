//! A stop while a stored login is renewed: the drain waits for the new token,
//! within the one deadline it gives open requests.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use axum::extract::Path;
use futures::stream::BoxStream;
use routectl_auth::RefreshOutcome;
use routectl_auth::oauth::testing::{ScriptedRefresh, ScriptedRefreshFlow, TokenEndpoint};
use routectl_auth::oauth::token_scope::per_request;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Provider, TokenCount};
use routectl_router::{
    ModelEntry, ProviderEntry, ResolvedModel, TEST_RECHECK_KWARG, TEST_RECHECK_PATH,
    plant_acting_field_verdict_for_tests,
};
use routectl_testkit::with_capture;
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};

use super::*;

const LOGIN: &str = "test-loopback#work";
const HOUR: u64 = 3600;
/// Due for renewal, and still good for a request.
const DUE: u64 = 240;

/// Gives this answer after this long.
#[derive(Debug)]
struct Endpoint(ScriptedRefresh, Duration);

#[async_trait::async_trait]
impl TokenEndpoint for Endpoint {
    async fn answer(&self, _: &str) -> ScriptedRefresh {
        tokio::time::sleep(self.1).await;
        self.0.clone()
    }
}

struct Rig {
    store: OAuthStore,
    flow: Arc<ScriptedRefreshFlow>,
    creds: PathBuf,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new(call_secs: u64) -> Self {
        Self::with(DUE, ScriptedRefresh::Mint("minted".into()), call_secs).await
    }

    /// The login has `left` seconds to go.
    async fn with(left: u64, answer: ScriptedRefresh, call_secs: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let creds = dir.path().join("credentials.json");
        let expires_at = routectl_auth::oauth::unix_now() + left;
        let doc = json!({"schema_version": 1, "providers": {LOGIN: {
            "access_token": "stored", "refresh_token": "rt-stored", "token_type": "Bearer",
            "expires_at_unix": expires_at, "obtained_at_unix": expires_at - HOUR,
            "scopes": [], "account": {"email": null, "account_id": null}
        }}});
        std::fs::write(&creds, doc.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let endpoint = Arc::new(Endpoint(answer, Duration::from_secs(call_secs)));
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint));
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
            .await
            .unwrap();
        store.keep_running();
        Self {
            store,
            flow,
            creds,
            _dir: dir,
        }
    }

    async fn request(&self) -> String {
        let login = SecretRef::parse(&format!("oauth://{LOGIN}")).unwrap();
        per_request(self.store.get(&login)).await.unwrap()
    }

    /// A client whose request needs the renewal, gone after a second.
    async fn client_that_leaves(&self) {
        let left = tokio::time::timeout(Duration::from_secs(1), self.request()).await;
        assert!(left.is_err(), "premise: the renewal still runs");
    }

    /// The seconds from the signal to the end of the drain. A request that was
    /// open at the signal ends `open_for` seconds after it.
    async fn drain(&self, open_for: Option<u64>) -> u64 {
        let open = open_for.map(|open_for| (open_for, false));
        self.drain_requests(open.into_iter().collect()).await
    }

    /// [`Self::drain`] with every request of `open`: how long after the signal it
    /// goes on, and whether it needs the stored login then.
    async fn drain_requests(&self, open: Vec<(u64, bool)>) -> u64 {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (signal, stopped) = tokio::sync::oneshot::channel::<()>();
        let are_open = Arc::new(Barrier::new(open.len() + 1));
        let (requests, has_entered) = (open.clone(), are_open.clone());
        let login = SecretRef::parse(&format!("oauth://{LOGIN}")).unwrap();
        let store = self.store.clone();
        let now = routectl_auth::oauth::unix_now();
        let walk = axum::routing::get(move |Path(number): Path<usize>| async move {
            let (goes_on_after, needs_login) = requests[number];
            has_entered.wait().await;
            tokio::time::sleep(Duration::from_secs(goes_on_after)).await;
            if needs_login {
                store.set_cooldown_clock_for_tests(now + goes_on_after);
                let _ = per_request(store.get(&login)).await;
            }
        });
        let app = AxumRouter::new().route("/{number}", walk);
        let drain = serve_with_bounded_drain(listener, app, Some(&self.store), async {
            let _ = stopped.await;
        });
        let stop = async {
            for number in 0..open.len() {
                tokio::spawn(reqwest::get(format!("http://{address}/{number}")));
            }
            are_open.wait().await;
            let now = tokio::time::Instant::now();
            signal.send(()).unwrap();
            now
        };
        let (drained, started) = tokio::join!(drain, stop);
        drained.unwrap();
        started.elapsed().as_secs()
    }

    fn stored(&self) -> String {
        let doc: Value = serde_json::from_slice(&std::fs::read(&self.creds).unwrap()).unwrap();
        let token = &doc["providers"][LOGIN]["access_token"];
        token.as_str().unwrap().into()
    }
}

/// The client that needed the renewal left a second after the token call began.
#[tokio::test(start_paused = true)]
async fn a_stop_waits_for_a_renewal_that_its_client_left_within_the_deadline_of_the_drain() {
    let deadline = DRAIN_DEADLINE.as_secs();
    for (open_for, call, waits, stored, lines) in [
        (None, 13, 12, "minted", 0),
        (Some(15), 19, 18, "minted", 0),
        (Some(18), 5, 18, "minted", 0),
        (Some(60), 5, deadline, "minted", 0),
        (Some(60), 60, deadline, "stored", 1),
        (None, 60, deadline, "stored", 1),
    ] {
        // Arrange
        let case = format!("a request open for {open_for:?}, a call of {call}");
        let rig = Rig::new(call).await;
        rig.client_that_leaves().await;

        // Act
        let (waited, events) = with_capture(Box::pin(rig.drain(open_for))).await;

        // Assert
        assert_eq!(waited, waits, "{case}");
        assert_eq!(rig.stored(), stored, "{case}");
        assert_eq!(rig.flow.post_count(), 1, "{case}");
        let told: Vec<_> = events
            .iter()
            .filter(|event| event.message.starts_with("stopping while a stored login"))
            .collect();
        assert_eq!(told.len(), lines, "{case}: {events:?}");
        for line in told {
            assert_eq!(line.level, tracing::Level::WARN);
            assert_eq!(line.field("logins"), Some(LOGIN));
        }
        assert!(!format!("{events:?}").contains("rt-stored"), "{case}");
    }
}

/// Open requests that come to a login that is due during the stop, on an
/// endpoint that takes `call` seconds. The process lives on after the deadline of
/// the drain, and so do the requests it gave up.
#[tokio::test(start_paused = true)]
async fn an_open_request_starts_a_renewal_until_the_deadline_of_the_drain_and_none_after() {
    const LATER_STEPS: Duration = Duration::from_secs(5);
    const FAILS: ScriptedRefresh = ScriptedRefresh::Transient;
    const REFUSES: ScriptedRefresh = ScriptedRefresh::RefreshExpired;
    const END: u64 = DRAIN_DEADLINE.as_secs();
    let mints = ScriptedRefresh::Mint("minted".into());
    let mut mismatches = Vec::new();
    for (needed_after, left, answer, call, expected) in [
        (vec![END - 2], DUE, &mints, 1, (1, END - 1, "minted", 0)),
        (vec![END - 1], DUE, &mints, 3, (1, END, "minted", 1)),
        (vec![END - 1], DUE, &mints, 60, (1, END, "stored", 1)),
        (vec![END + 1], DUE, &mints, 1, (0, END, "stored", 0)),
        (vec![END + 1], 0, &mints, 1, (0, END, "stored", 0)),
        (vec![END + 1], DUE, &FAILS, 0, (0, END, "stored", 0)),
        (vec![END + 1], 0, &REFUSES, 0, (0, END, "stored", 0)),
        (
            vec![END + 1, END + 3],
            DUE,
            &mints,
            60,
            (0, END, "stored", 0),
        ),
        (vec![10, END + 1], DUE, &mints, 1, (1, END, "minted", 0)),
        (vec![10, END + 1], DUE, &mints, 60, (1, END, "stored", 1)),
        (vec![10, END + 1], DUE, &FAILS, 0, (1, END, "stored", 0)),
        (vec![10, 17], 0, &FAILS, 0, (2, 17, "stored", 0)),
    ] {
        // Arrange
        let case = format!("needed after {needed_after:?}, {left} s left, {answer:?} in {call} s");
        let rig = Rig::with(left, answer.clone(), call).await;
        let open = needed_after.iter().map(|after| (*after, true)).collect();

        // Act
        let stop = async {
            let waited = rig.drain_requests(open).await;
            tokio::time::sleep(LATER_STEPS).await;
            waited
        };
        let (waited, events) = with_capture(Box::pin(stop)).await;

        // Assert
        let named = events.iter().filter(|event| {
            event.message.starts_with("stopping while a stored login")
                && event.field("logins") == Some(LOGIN)
        });
        let stored = rig.stored();
        let found = (
            rig.flow.post_count(),
            waited,
            stored.as_str(),
            named.count(),
        );
        if found != expected {
            mismatches.push(format!("{case}: {found:?}, expected {expected:?}"));
        }
    }
    assert!(mismatches.is_empty(), "\n{}", mismatches.join("\n"));
}

#[tokio::test(start_paused = true)]
async fn a_stop_with_no_renewal_under_way_does_not_wait() {
    let rig = Rig::new(0).await;
    assert_eq!(rig.request().await, "minted", "premise");

    assert_eq!(rig.drain(None).await, 0);
}

/// The stop begins with the signal and not when the last request has ended.
#[tokio::test]
async fn the_background_check_starts_no_renewal_while_a_request_is_still_open() {
    // Arrange
    let rig = Rig::new(0).await;
    let (entered, go_on) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (has_entered, may_end) = (entered.clone(), go_on.clone());
    let open = axum::routing::get(move || async move {
        has_entered.notify_one();
        may_end.notified().await;
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (signal, stopped) = tokio::sync::oneshot::channel::<()>();
    let app = AxumRouter::new().route("/", open);
    let store = Some(&rig.store);
    let drain = serve_with_bounded_drain(listener, app, store, async {
        let _ = stopped.await;
    });

    // Act
    let check = async {
        let client = tokio::spawn(reqwest::get(format!("http://{address}/")));
        entered.notified().await;
        signal.send(()).unwrap();
        while tokio::net::TcpStream::connect(address).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let checked = rig
            .store
            .refresh_if_due("test-loopback", Some("work"))
            .await;
        go_on.notify_one();
        client.await.unwrap().unwrap();
        checked
    };
    let (drained, checked) = tokio::join!(drain, check);

    // Assert
    drained.unwrap();
    assert_eq!(checked, RefreshOutcome::HeldBack);
    assert_eq!(rig.stored(), "stored");
}

/// Counts tokens with the stored login, as a provider on one does.
struct Counter(OAuthStore);

#[async_trait::async_trait]
impl Provider for Counter {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse::default())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("p1", 500, "unused"))
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        let login = SecretRef::parse(&format!("oauth://{LOGIN}")).unwrap();
        self.0.get(&login).await?;
        Ok(TokenCount {
            input_tokens: 5,
            extras: serde_json::Map::new(),
        })
    }
}

/// A background probe of a model runs for no client request, so it is held
/// back like the background check; a client's own count is not.
#[tokio::test]
async fn a_background_probe_starts_no_renewal_during_the_stop_and_a_client_s_count_does() {
    for (stops, by_the_probe) in [(false, 1), (true, 0)] {
        // Arrange
        const MODEL: &str = "claude-sonnet-4-5";
        let rig = Rig::new(0).await;
        let config = Config {
            providers: BTreeMap::from([(
                "p1".to_string(),
                ProviderEntry::anthropic_api("env://UNUSED_KEY"),
            )]),
            models: BTreeMap::from([("m".to_string(), ModelEntry::new("p1", MODEL))]),
            ..Config::default()
        };
        let mut router = Router::new(Arc::new(config)).with_synthetic_field_rows_for_tests();
        let provider: Arc<dyn Provider> = Arc::new(Counter(rig.store.clone()));
        let model = ResolvedModel::new("m", "p1", provider, MODEL);
        router.install_resolved_models(BTreeMap::from([("m".to_string(), Arc::new(model))]));
        let request = ChatRequest {
            model: "m".into(),
            chat_template_kwargs: Some(json!({TEST_RECHECK_KWARG: "summarized"})),
            ..ChatRequest::default()
        };
        let lane = format!("p1#{MODEL}");
        plant_acting_field_verdict_for_tests(&router, &lane, TEST_RECHECK_PATH, 0);
        router.complete(request.clone()).await.unwrap();
        if stops {
            rig.store.begin_stop();
        }

        // Act
        let probes = router.run_probe_pass().await;
        let after_the_probe = rig.flow.post_count();
        router.count_tokens(request).await.unwrap();

        // Assert
        assert_eq!(probes.free_validators_run, 1, "premise: stops {stops}");
        assert_eq!(after_the_probe, by_the_probe, "stops: {stops}");
        assert_eq!(rig.flow.post_count(), 1, "stops: {stops}");
    }
}
