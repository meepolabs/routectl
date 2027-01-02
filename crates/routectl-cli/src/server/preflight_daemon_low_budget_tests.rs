// A thinking budget below the provider's minimum, over real HTTP on both
// sides: a Messages client in front, a real Messages, Invoke or Converse egress
// behind it, whole, streamed and counted. A restart between the turns shows
// that nothing was kept.
// `include!`d into the `thinking_haiku` module of
// preflight_daemon_thinking_haiku_tests.rs, whose lanes and egresses it uses.

mod low_budget {
    use super::*;

    use base64::Engine as _;
    use wiremock::Request;

    const MINIMUM: u64 = 1024;
    const CLIENT_BUDGET: u64 = 200;

    #[derive(Clone, Copy, Debug)]
    enum Turn {
        Whole,
        Stream,
        Count,
    }

    /// The Anthropic members of the model request inside `request`, a count's
    /// included.
    fn sent_members(lane: Lane, request: &Request) -> Value {
        let mut body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
        if let Some(encoded) = body.pointer("/input/invokeModel/body") {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded.as_str().expect("base64 text"))
                .expect("base64");
            body = serde_json::from_slice(&bytes).expect("a JSON body");
        } else if let Some(converse) = body.pointer("/input/converse") {
            body = converse.clone();
        }
        lane.anthropic_members(&body).clone()
    }

    fn refusal(lane: Lane) -> ResponseTemplate {
        let message = format!(
            "thinking.enabled.budget_tokens: Input should be greater than or equal to {MINIMUM}"
        );
        let refusal = ResponseTemplate::new(400);
        if lane.is_bedrock_runtime() {
            return refusal
                .insert_header("x-amzn-ErrorType", ERROR_TYPE_HEADER)
                .set_body_json(json!({ "message": message }));
        }
        refusal.set_body_json(json!({
            "type": "error",
            "error": {"type": "invalid_request_error", "message": message},
        }))
    }

    fn streamed_reply() -> ResponseTemplate {
        let events: String = [
            json!({"type": "message_start", "message": {
                "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": "ok"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                "usage": {"output_tokens": 1}}),
            json!({"type": "message_stop"}),
        ]
        .iter()
        .map(|event| {
            let kind = event["type"].as_str().expect("a type");
            format!("event: {kind}\ndata: {event}\n\n")
        })
        .collect();
        ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")
    }

    async fn origin(lane: Lane) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let budget = &sent_members(lane, request)["thinking"]["budget_tokens"];
                if budget.as_u64().is_some_and(|sent| sent < MINIMUM) {
                    return refusal(lane);
                }
                let path = request.url.path();
                if path.ends_with("/count_tokens") || path.ends_with("/count-tokens") {
                    return ResponseTemplate::new(200)
                        .set_body_json(json!({"input_tokens": 7, "inputTokens": 7}));
                }
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                if body["stream"] == json!(true) {
                    streamed_reply()
                } else {
                    lane.success()
                }
            })
            .mount(&server)
            .await;
        server
    }

    /// Post one turn and return the status and the thinking object of each
    /// call it made.
    async fn turn(
        daemon: &Daemon,
        lane: Lane,
        origin: &MockServer,
        turn: Turn,
    ) -> (u16, Vec<Value>) {
        let before = origin.received_requests().await.expect("recording").len();
        let mut body = json!({
            "model": ALIAS,
            "messages": [{"role": "user", "content": "hello"}],
            "thinking": {"type": "enabled", "budget_tokens": CLIENT_BUDGET},
        });
        let path = if matches!(turn, Turn::Count) {
            "/v1/messages/count_tokens"
        } else {
            body["max_tokens"] = json!(4096);
            body["stream"] = json!(matches!(turn, Turn::Stream));
            "/v1/messages"
        };
        daemon.assert_alive();
        let reply = reqwest::Client::new()
            .post(format!("{}{path}", daemon.base_url))
            .json(&body)
            .send()
            .await
            .expect("the daemon answers");
        let status = reply.status().as_u16();
        reply.bytes().await.expect("the reply completes");
        let sent = origin.received_requests().await.expect("recording")[before..]
            .iter()
            .map(|request| sent_members(lane, request)["thinking"].clone())
            .collect();
        (status, sent)
    }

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

    /// Every turn sends the client's budget first and is answered at the
    /// minimum, after a restart too, and the ledger holds no lane's row. The
    /// Bedrock streams have their own framing and are covered in the router.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_low_budget_is_answered_at_the_minimum_on_every_turn() {
        let rows: [(Lane, &[Turn]); 3] = [
            (Lane::Direct, &[Turn::Whole, Turn::Stream, Turn::Count]),
            (Lane::Invoke, &[Turn::Whole, Turn::Count]),
            (Lane::Converse, &[Turn::Whole, Turn::Count]),
        ];
        let thinking = |budget| json!({"type": "enabled", "budget_tokens": budget});
        for (lane, turns) in rows {
            let origin = origin(lane).await;
            let (config, dir) = lane_config(lane);
            for boot in ["first", "restarted"] {
                let router = lane_router(&config, lane, &origin).await;
                let scratch = tempfile::tempdir().expect("scratch dir");
                let daemon = spawn_daemon(Arc::clone(&config), scratch, router).await;
                for kind in turns {
                    let (status, sent) = turn(&daemon, lane, &origin, *kind).await;

                    assert_eq!(status, 200, "{lane:?} {kind:?} {boot}");
                    assert_eq!(
                        sent,
                        [thinking(CLIENT_BUDGET), thinking(MINIMUM)],
                        "{lane:?} {kind:?} {boot}"
                    );
                }
                daemon.shutdown().await;
            }
            assert_eq!(
                ledger_lanes(&config.usage.db_path),
                [""],
                "{lane:?}: the first boot's boundary row alone"
            );
            drop(dir);
        }
    }
}

mod low_limit_counts {
    use super::*;

    /// A token count refused for its output limit is sent once: the count
    /// Converse takes carries no limit, and Invoke, whose count does, is no
    /// lane the refusal is read on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_count_refused_for_its_output_limit_is_not_sent_again() {
        for lane in [Lane::Converse, Lane::Invoke] {
            let origin = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(400)
                        .insert_header("x-amzn-ErrorType", ERROR_TYPE_HEADER)
                        .set_body_json(json!({"message":
                            "The model returned the following errors: Invalid \
                             'max_output_tokens': integer below minimum value. Expected a value \
                             >= 16, but got 1 instead."})),
                )
                .mount(&origin)
                .await;
            let (config, dir) = lane_config(lane);
            let router = lane_router(&config, lane, &origin).await;
            let daemon = spawn_daemon(config, dir, router).await;

            let status = reqwest::Client::new()
                .post(format!("{}/v1/messages/count_tokens", daemon.base_url))
                .json(&json!({
                    "model": ALIAS, "max_tokens": 1,
                    "messages": [{"role": "user", "content": "hello"}],
                }))
                .send()
                .await
                .expect("the daemon answers")
                .status();

            assert!(!status.is_success(), "{lane:?}: {status}");
            let calls = origin.received_requests().await.expect("recording");
            assert_eq!(calls.len(), 1, "{lane:?}");
            assert!(calls[0].url.path().ends_with("/count-tokens"), "{lane:?}");
            let counters = daemon.live_router().field_repair_counters();
            assert_eq!(counters.repair_attempted, 0, "{lane:?}");
            daemon.shutdown().await;
        }
    }
}
