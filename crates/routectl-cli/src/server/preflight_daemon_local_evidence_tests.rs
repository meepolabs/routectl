// What a request a local server answered only after a repair leaves on the
// daemon's ledger and in a restarted daemon: nothing. The same exchange under a
// remote `base_url`, and on a local server that refused no field, both leave a
// row that survives the restart.
// `include!`d into the `chain` module of preflight_daemon_chain_tests.rs, whose
// provider and router fixtures it uses.

mod local_evidence {
    use super::*;

    const FORCED_REFUSAL: &str =
        "tool_choice: type \"tool\" and \"any\" are not supported for this model.";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Who {
        LocalRepaired,
        LocalUnrepaired,
        RemoteRepaired,
    }

    /// One exchange: what the request holds beside the refused field, and the
    /// one capability it teaches where it teaches.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Exchange {
        /// Served with a cache read: verified, whole or streamed.
        CacheRead,
        /// A forced web search served without a search: suspected, whole only.
        NoSearch,
        /// The forced tool choice itself is refused.
        ForcedChoiceRefused,
    }

    impl Exchange {
        const fn teaches(self) -> &'static str {
            match self {
                Self::CacheRead => "prompt_caching",
                Self::NoSearch => "web_search",
                Self::ForcedChoiceRefused => "forced_tool_choice",
            }
        }

        fn body(self, stream: bool) -> Value {
            let mut body = plain(stream);
            match self {
                Self::CacheRead => body["system"] = json!("a cached prefix"),
                Self::NoSearch => {
                    body["tools"] = json!([{"type": "web_search_20250305", "name": "web_search"}]);
                    body["tool_choice"] = json!({"type": "any"});
                }
                Self::ForcedChoiceRefused => {
                    body["tools"] = json!([{"name": "lookup", "input_schema": {"type": "object"}}]);
                    body["tool_choice"] = json!({"type": "any"});
                }
            }
            body
        }
    }

    /// A turn that teaches nothing on any lane.
    fn plain(stream: bool) -> Value {
        json!({"model": ALIAS, "max_tokens": 64, "stream": stream,
            "messages": [{"role": "user", "content": "hello"}]})
    }

    fn refusal(message: &str) -> ResponseTemplate {
        ResponseTemplate::new(400).set_body_json(json!({"type": "error",
            "error": {"type": "invalid_request_error", "message": message}}))
    }

    /// The reply to a turn with a system prompt, its cache read included.
    fn cached_reply(stream: bool) -> ResponseTemplate {
        let usage = json!({"input_tokens": 3, "output_tokens": 1,
            "cache_read_input_tokens": 40, "cache_creation_input_tokens": 0});
        let mut reply = success_body();
        reply["usage"] = usage;
        if !stream {
            return ResponseTemplate::new(200).set_body_json(reply);
        }
        reply["content"] = json!([]);
        reply["stop_reason"] = Value::Null;
        let events: String = [
            json!({"type": "message_start", "message": reply}),
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "ok"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                   "usage": {"output_tokens": 1}}),
            json!({"type": "message_stop"}),
        ]
        .iter()
        .map(|event| {
            let name = event["type"].as_str().expect("event type");
            format!("event: {name}\ndata: {event}\n\n")
        })
        .collect();
        ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")
    }

    async fn upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                if body.get("temperature").is_some() {
                    refusal("temperature: Extra inputs are not permitted")
                } else if body["tools"][0]["name"] == json!("lookup") {
                    refusal(FORCED_REFUSAL)
                } else if body.get("system").is_some() {
                    cached_reply(body["stream"] == json!(true))
                } else {
                    messages_reply(request)
                }
            })
            .mount(&server)
            .await;
        server
    }

    async fn boot(config: &Arc<Config>, who: Who, upstream: &MockServer) -> Daemon {
        let router = if who == Who::RemoteRepaired {
            router_over_upstream(config, upstream)
        } else {
            router_over(
                config,
                AnthropicApiProvider::new(provider_config(upstream.uri())),
            )
        };
        let scratch = tempfile::tempdir().expect("scratch dir");
        spawn_daemon(Arc::clone(config), scratch, router).await
    }

    /// Wait for `count` usage rows, then every capability the ledger holds for
    /// the lane, in write order. The writer is one queue, so the rows of every
    /// request before the last one counted are written by then.
    async fn capabilities_after(db_path: &std::path::Path, count: i64) -> Vec<String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            {
                let db = routectl_usage::open_readonly(db_path).expect("read-only open");
                let rows: i64 = db
                    .conn()
                    .query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0))
                    .expect("count");
                if rows >= count {
                    let mut stmt = db
                        .conn()
                        .prepare(
                            "SELECT capability FROM capability_events \
                             WHERE lane_key = ?1 ORDER BY id",
                        )
                        .expect("prepare");
                    return stmt
                        .query_map([STATE_KEY], |r| r.get(0))
                        .expect("query")
                        .collect::<std::result::Result<_, _>>()
                        .expect("rows read");
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no {count} usage rows"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn resident(daemon: &Daemon) -> Vec<String> {
        daemon
            .live_router()
            .learned_capability_snapshot()
            .into_iter()
            .map(|entry| entry.feature_key)
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_request_served_or_refused_after_a_local_repair_leaves_no_row_to_restart_from() {
        for (exchange, stream) in [
            (Exchange::CacheRead, false),
            (Exchange::CacheRead, true),
            (Exchange::NoSearch, false),
            (Exchange::ForcedChoiceRefused, false),
            (Exchange::ForcedChoiceRefused, true),
        ] {
            for who in [
                Who::LocalRepaired,
                Who::LocalUnrepaired,
                Who::RemoteRepaired,
            ] {
                // Arrange
                let name = format!("{exchange:?}, stream {stream}, {who:?}");
                let upstream = upstream().await;
                let (config, _ledger) = if who == Who::RemoteRepaired {
                    daemon_config()
                } else {
                    daemon_config_on(&upstream.uri())
                };
                let db_path = config.usage.db_path.clone();
                let daemon = boot(&config, who, &upstream).await;
                let mut body = exchange.body(stream);
                if who != Who::LocalUnrepaired {
                    body["temperature"] = json!(0.5);
                }

                // Act
                let status = post_inference(&daemon, &body).await;
                let sent = wire_bodies(&upstream).await.len();
                post_inference(&daemon, &plain(false)).await;

                // Assert
                let served = exchange != Exchange::ForcedChoiceRefused;
                assert_eq!(status.is_success(), served, "{name}");
                let repaired = who != Who::LocalUnrepaired;
                assert_eq!(sent, 1 + usize::from(repaired), "{name}: premise");
                let teaches = exchange.teaches().to_string();
                let written = capabilities_after(&db_path, 2).await;
                let held = resident(&daemon);
                daemon.shutdown().await;
                let restarted = boot(&config, who, &upstream).await;
                let replayed = resident(&restarted);
                restarted.shutdown().await;
                for (place, found) in [("ledger", written), ("memory", held), ("restart", replayed)]
                {
                    if who == Who::LocalRepaired {
                        assert_eq!(found, Vec::<String>::new(), "{name}: {place}");
                    } else {
                        assert!(found.contains(&teaches), "{name}: {place}: {found:?}");
                    }
                }
            }
        }
    }
}
