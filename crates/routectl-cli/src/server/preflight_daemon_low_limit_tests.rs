// An output limit below the provider's minimum, over real HTTP on both sides:
// each ingress in front, a real Chat or Responses egress behind it. A restart
// between the turns shows that nothing was kept.
// `include!`d into the `one_call` module of
// preflight_daemon_one_call_tests.rs, whose lanes and daemon helpers it uses.

mod low_limit {
    use super::*;

    const MINIMUM: u64 = 16;
    const MODERN_UPSTREAM: &str = "gpt-5.6-terra";
    const NAMES: [&str; 3] = ["max_tokens", "max_completion_tokens", "max_output_tokens"];

    fn limit_of(body: &Value) -> (&'static str, u64) {
        NAMES
            .into_iter()
            .find_map(|name| Some((name, body.get(name)?.as_u64()?)))
            .expect("a limit")
    }

    /// An origin that refuses a limit below [`MINIMUM`] as public reports quote
    /// it, under the name the body used, and serves the rest.
    async fn origin_with_minimum(lane: Lane) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                let (name, sent) = limit_of(&body);
                if sent < MINIMUM {
                    return ResponseTemplate::new(400).set_body_json(json!({"error": {
                        "message": format!(
                            "Invalid '{name}': integer below minimum value. Expected a value \
                             >= {MINIMUM}, but got {sent} instead."
                        ),
                        "type": "invalid_request_error",
                        "param": name,
                        "code": "integer_below_min_value",
                    }}));
                }
                if lane.speaks_chat() && body["stream"] == json!(true) {
                    streamed_chat_success()
                } else {
                    lane.success()
                }
            })
            .mount(&server)
            .await;
        server
    }

    async fn boot_on(
        config: &Arc<Config>,
        lane: Lane,
        upstream: &str,
        origin: &MockServer,
    ) -> Daemon {
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(BTreeMap::from([(
            MODEL_NAME.to_string(),
            Arc::new(ResolvedModel::new(
                MODEL_NAME.to_string(),
                SEAT.to_string(),
                lane.provider(origin),
                upstream.to_string(),
            )),
        )]));
        let scratch = tempfile::tempdir().expect("scratch dir");
        spawn_daemon(Arc::clone(config), scratch, router).await
    }

    /// The lane of every ledger row, in write order. The boundary row a boot
    /// writes names no lane.
    fn ledger_lanes(db_path: &std::path::Path) -> Vec<String> {
        let db = routectl_usage::open_readonly(db_path).expect("read-only open");
        let mut stmt = db
            .conn()
            .prepare("SELECT lane_key FROM capability_events ORDER BY id")
            .expect("prepare");
        stmt.query_map([], |row| row.get(0))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows read")
    }

    /// A client's one-token limit is answered at the provider's minimum,
    /// whole and streamed, under whichever name the client used and the lane
    /// sends, and goes out as one token again on the next turn and after a
    /// restart.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_one_token_request_is_answered_at_the_minimum_on_every_turn() {
        // (lane, upstream, client, the client's name, the sent name)
        let rows = [
            (Lane::Chat, UPSTREAM, Client::Chat, NAMES[0], NAMES[0]),
            (Lane::Chat, UPSTREAM, Client::Chat, NAMES[1], NAMES[0]),
            (
                Lane::Chat,
                MODERN_UPSTREAM,
                Client::Chat,
                NAMES[0],
                NAMES[1],
            ),
            (
                Lane::Chat,
                MODERN_UPSTREAM,
                Client::Chat,
                NAMES[1],
                NAMES[1],
            ),
            (Lane::Chat, UPSTREAM, Client::Messages, NAMES[0], NAMES[0]),
            (
                Lane::Responses,
                UPSTREAM,
                Client::Responses,
                NAMES[2],
                NAMES[2],
            ),
            (
                Lane::Responses,
                UPSTREAM,
                Client::Messages,
                NAMES[0],
                NAMES[2],
            ),
        ];
        for (lane, upstream, client, client_name, sent_name) in rows {
            let name = format!("{lane:?} {upstream} {client:?} {client_name}");
            let origin = origin_with_minimum(lane).await;
            let (config, dir) = config_of(lane, "");
            let mut body = client.body(None);
            body.as_object_mut()
                .expect("an object")
                .remove("max_tokens");
            body[client_name] = json!(1);
            for boot in ["first", "restarted"] {
                let daemon = boot_on(&config, lane, upstream, &origin).await;
                for streamed in [false, true] {
                    body["stream"] = json!(streamed);

                    let (status, sent) = turn(&daemon, &origin, client, &body).await;

                    assert_eq!(status, 200, "{name} {boot} {streamed}");
                    assert_eq!(
                        sent.iter().map(limit_of).collect::<Vec<_>>(),
                        [(sent_name, 1), (sent_name, MINIMUM)],
                        "{name} {boot} {streamed}",
                    );
                }
                daemon.shutdown().await;
            }
            assert_eq!(
                ledger_lanes(&config.usage.db_path),
                [""],
                "{name}: the first boot's boundary row alone",
            );
            drop(dir);
        }
    }
}
