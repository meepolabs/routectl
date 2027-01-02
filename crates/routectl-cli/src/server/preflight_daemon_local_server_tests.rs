// A provider entry whose `base_url` is a server on this machine: a refused
// field is repaired for the request at hand, and neither the next request nor
// a restarted daemon knows of it. The remote rows send the same requests to
// the same kind of mock under a remote `base_url`, which is what the
// attribution reads, and do learn.
// `include!`d into the `one_call` module of preflight_daemon_one_call_tests.rs,
// whose lanes, clients and readers it uses.

mod local_server {
    use super::*;

    const REMOTE: &str = "https://chat.example.test/v1";

    /// Where the provider entry says the server is.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Place {
        Ip,
        Localhost,
        Remote,
    }

    impl Place {
        /// The entry's `base_url`, and the one its provider dials.
        fn urls(self, origin: &MockServer) -> (String, String) {
            let port = origin.address().port();
            let ip = format!("http://127.0.0.1:{port}/v1");
            let name = format!("http://localhost:{port}/v1");
            match self {
                Self::Ip => (ip.clone(), ip),
                Self::Localhost => (name.clone(), name),
                Self::Remote => (REMOTE.to_string(), ip),
            }
        }
    }

    /// The refusal of `field`, worded as the public reports quote it.
    fn refusal_of(field: &str) -> ResponseTemplate {
        ResponseTemplate::new(400).set_body_json(json!({"error": {
            "message": format!(
                "Unsupported parameter: '{field}' is not supported with this model."
            ),
            "type": "invalid_request_error",
            "param": field,
            "code": "unsupported_parameter",
        }}))
    }

    /// An origin refusing `field` when `refuses` holds for its value.
    async fn refusing(field: &'static str, refuses: Refuses) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                if refuses(body.get(field)) {
                    refusal_of(field)
                } else if body["stream"] == json!(true) {
                    streamed_chat_success()
                } else {
                    Lane::Chat.success()
                }
            })
            .mount(&server)
            .await;
        server
    }

    /// A daemon config over one entry per `(place, origin)`, tried in order,
    /// with its ledger in the returned directory.
    fn chain_of(seats: &[(Place, &MockServer)]) -> (Arc<Config>, tempfile::TempDir) {
        let (config, dir) = config_of(Lane::Chat, "");
        let mut config = Arc::try_unwrap(config).expect("one owner");
        let template = config.providers[SEAT].clone();
        let mut chain = Vec::new();
        for (idx, (place, origin)) in seats.iter().enumerate() {
            let (entry, model) = (format!("p{idx}"), format!("local-model-{idx}"));
            config.providers.insert(
                entry.clone(),
                template.clone().with_base_url(place.urls(origin).0),
            );
            config
                .models
                .insert(model.clone(), ModelEntry::new(entry, UPSTREAM));
            chain.push(model);
        }
        config
            .aliases
            .insert(MODEL_ALIAS.to_string(), AliasValue::Chain(chain));
        (Arc::new(config), dir)
    }

    async fn boot_places(config: &Arc<Config>, seats: &[(Place, &MockServer)]) -> Daemon {
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(
            seats
                .iter()
                .enumerate()
                .map(|(idx, (place, origin))| {
                    let model = format!("local-model-{idx}");
                    let provider = OpenAiCompatProvider::new(OpenAiCompatConfig::new(
                        format!("p{idx}"),
                        place.urls(origin).1,
                        "k",
                    ));
                    let resolved = ResolvedModel::new(
                        model.clone(),
                        format!("p{idx}"),
                        Arc::new(provider) as Arc<dyn Provider>,
                        UPSTREAM.to_string(),
                    );
                    (model, Arc::new(resolved))
                })
                .collect(),
        );
        let scratch = tempfile::tempdir().expect("scratch dir");
        spawn_daemon(Arc::clone(config), scratch, router).await
    }

    /// Every field verdict row on the ledger, whatever its lane and field.
    fn all_field_rows(db_path: &std::path::Path) -> Vec<String> {
        let db = routectl_usage::open_readonly(db_path).expect("read-only open");
        let mut stmt = db
            .conn()
            .prepare("SELECT capability FROM capability_events WHERE capability LIKE ?1")
            .expect("prepare");
        stmt.query_map([format!("{}{}%", "fie", "ld:")], |r| r.get(0))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows read")
    }

    /// `field_repairs` of each usage row, oldest first, once `count` rows are
    /// written. A request's capability rows are queued before its usage row,
    /// so whatever these requests learned is on the ledger by then.
    async fn repairs_recorded(db_path: &std::path::Path, count: usize) -> Vec<i64> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let rows: Vec<i64> = {
                let db = routectl_usage::open_readonly(db_path).expect("read-only open");
                let mut stmt = db
                    .conn()
                    .prepare("SELECT field_repairs FROM requests ORDER BY rowid")
                    .expect("prepare");
                stmt.query_map([], |r| r.get(0))
                    .expect("query")
                    .collect::<std::result::Result<_, _>>()
                    .expect("rows read")
            };
            if rows.len() >= count {
                return rows;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{} of {count} usage rows reached the ledger",
                rows.len(),
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn holds_field_verdict(daemon: &Daemon) -> bool {
        let prefix = format!("{}{}", "fie", "ld:");
        daemon
            .live_router()
            .learned_capability_snapshot()
            .iter()
            .any(|entry| entry.feature_key.starts_with(&prefix))
    }

    /// A Chat request holding both fields these tests have refused.
    fn request(stream: bool) -> Value {
        let mut body = Client::Chat.body(Some(false));
        body["temperature"] = json!(0.5);
        body["stream"] = json!(stream);
        body
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_local_server_is_repaired_on_every_request_and_a_restart_knows_nothing() {
        for field in [KEY, "temperature"] {
            for place in [Place::Ip, Place::Localhost, Place::Remote] {
                for stream in [false, true] {
                    // Arrange
                    let name = format!("{field}, {place:?}, stream {stream}");
                    let origin = refusing(field, ANY_VALUE).await;
                    let seats = [(place, &origin)];
                    let (config, _ledger) = chain_of(&seats);
                    let db_path = config.usage.db_path.clone();
                    let daemon = boot_places(&config, &seats).await;
                    let body = request(stream);
                    let local = place != Place::Remote;

                    // Act and assert: the first request is repaired.
                    let (status, first) = turn(&daemon, &origin, Client::Chat, &body).await;
                    assert_eq!(status, 200, "{name}: {first:?}");
                    assert_eq!(first[0].get(field), body.get(field), "{name}: premise");
                    let mut repaired = first[0].clone();
                    repaired.as_object_mut().expect("an object").remove(field);
                    let twice = vec![first[0].clone(), repaired.clone()];
                    assert_eq!(first, twice, "{name}: one retry without the field");

                    // The next one meets the refusal again only on a local server.
                    let recorded = repairs_recorded(&db_path, 1).await;
                    assert_eq!(recorded, [1], "{name}: the usage row counts the repair");
                    if !local {
                        let deadline = std::time::Instant::now()
                            + routectl_usage::test_support::WRITER_HANG_LIMIT;
                        while all_field_rows(&db_path).is_empty()
                            || daemon.confirmations().in_flight() > 0
                        {
                            assert!(std::time::Instant::now() < deadline, "{name}: no row");
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }
                    let (status, second) = turn(&daemon, &origin, Client::Chat, &body).await;
                    let expected = if local {
                        twice.clone()
                    } else {
                        vec![repaired.clone()]
                    };
                    assert_eq!((status, second), (200, expected.clone()), "{name}: next");
                    let recorded = repairs_recorded(&db_path, 2).await;
                    assert_eq!(recorded, [1, i64::from(local)], "{name}");
                    assert_eq!(holds_field_verdict(&daemon), !local, "{name}: in memory");
                    assert_eq!(
                        all_field_rows(&db_path).len(),
                        usize::from(!local),
                        "{name}: on the ledger",
                    );
                    daemon.shutdown().await;

                    // Nor does a restart over the same ledger know of it. The
                    // request is streamed, which never retests a verdict.
                    let restarted = boot_places(&config, &seats).await;
                    assert_eq!(holds_field_verdict(&restarted), !local, "{name}: restart");
                    let (status, after) =
                        turn(&restarted, &origin, Client::Chat, &request(true)).await;
                    assert_eq!((status, after.len()), (200, expected.len()), "{name}");
                    assert_eq!(after[0].get(field).is_some(), local, "{name}: restart");
                    repairs_recorded(&db_path, 3).await;
                    assert_eq!(
                        all_field_rows(&db_path).len(),
                        usize::from(!local),
                        "{name}: still",
                    );
                    restarted.shutdown().await;
                }
            }
        }
    }

    /// The local target of a chain keeps its place: it serves each request
    /// after its own retry, ahead of a remote target that would accept the
    /// field.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_repaired_local_server_keeps_serving_first_in_its_chain() {
        for client in CLIENTS {
            let local = refusing(KEY, ANY_VALUE).await;
            let remote = refusing(KEY, NOTHING).await;
            let seats = [(Place::Localhost, &local), (Place::Remote, &remote)];
            let (config, _ledger) = chain_of(&seats);
            let daemon = boot_places(&config, &seats).await;

            for request in 1..=4 {
                let (status, sent) = turn(&daemon, &local, client, &client.body(Some(false))).await;

                assert_eq!((status, sent.len()), (200, 2), "{client:?}: {request}");
                assert_eq!(sent[0][KEY], json!(false), "{client:?}: {request}");
                assert_eq!(sent[1], without_setting(&sent[0]), "{client:?}");
            }
            assert_eq!(wire_bodies(&remote).await.len(), 0, "{client:?}");
            assert!(!holds_field_verdict(&daemon), "{client:?}");
            daemon.shutdown().await;
        }
    }

    /// A local server that refuses the repaired request too is retried once.
    /// Alone, its refusal reaches the client; in a chain, the next target is
    /// sent the field as the client asked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_local_server_that_refuses_again_is_retried_once_and_then_passed_over() {
        for stream in [false, true] {
            let local = refusing(KEY, |_| true).await;
            let remote = refusing(KEY, NOTHING).await;
            let alone = [(Place::Ip, &local)];
            let chained = [(Place::Ip, &local), (Place::Remote, &remote)];
            for (name, seats, expected) in [
                ("alone", alone.as_slice(), 400),
                ("chained", chained.as_slice(), 200),
            ] {
                let name = format!("{name}, stream {stream}");
                let (config, _ledger) = chain_of(seats);
                let daemon = boot_places(&config, seats).await;

                let (status, sent) = turn(&daemon, &local, Client::Chat, &request(stream)).await;

                assert_eq!((status, sent.len()), (expected, 2), "{name}");
                assert_eq!(sent[1], without_setting(&sent[0]), "{name}");
                assert!(!holds_field_verdict(&daemon), "{name}");
                daemon.shutdown().await;
            }
            let passed_on = wire_bodies(&remote).await;
            assert_eq!(passed_on.len(), 1, "stream {stream}");
            assert_eq!(passed_on[0][KEY], json!(false), "stream {stream}");
        }
    }
}
