// A temperature outside the provider's range, over real HTTP on both sides: a
// Chat and a Messages client in front, a real Chat egress behind them. A
// restart between the turns shows that nothing was kept.
// `include!`d into the `one_call` module of
// preflight_daemon_one_call_tests.rs, whose lanes and daemon helpers it uses.

mod temperature_range {
    use super::*;

    const HIGHEST: f64 = 1.8;

    #[derive(Clone, Copy, Debug)]
    enum Form {
        Range,
        AtMost,
    }

    /// An origin that refuses a temperature above [`HIGHEST`] in `form`, in the
    /// envelope that form was captured in, and serves the rest.
    async fn origin_with_range(form: Form) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                let sent = &body["temperature"];
                if sent.as_f64().is_some_and(|sent| sent > HIGHEST) {
                    let error = match form {
                        Form::Range => json!({
                            "code": "invalid_request_error",
                            "message": format!(
                                "Invalid temperature value, the valid range of temperature is \
                                 [0, {HIGHEST}] (request_id: 00000000-0000-0000-0000-000000000000)"
                            ),
                            "param": null,
                            "type": "invalid_request_error",
                        }),
                        Form::AtMost => json!({
                            "code": 400,
                            "message": format!(
                                "Expected temperature to be at most {HIGHEST}, received {sent}"
                            ),
                            "metadata": {"provider_name": null},
                        }),
                    };
                    return ResponseTemplate::new(400).set_body_json(json!({"error": error}));
                }
                if body["stream"] == json!(true) {
                    streamed_chat_success()
                } else {
                    Lane::Chat.success()
                }
            })
            .mount(&server)
            .await;
        server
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

    /// Every turn sends the client's temperature first and is answered at the
    /// highest allowed one, after a restart too, and the ledger holds no
    /// lane's row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_temperature_above_the_range_is_answered_at_the_bound_on_every_turn() {
        for (form, client) in [
            (Form::Range, Client::Chat),
            (Form::AtMost, Client::Chat),
            (Form::Range, Client::Messages),
        ] {
            let origin = origin_with_range(form).await;
            let (config, dir) = config_of(Lane::Chat, "");
            let mut body = client.body(None);
            body["temperature"] = json!(5);
            for boot_name in ["first", "restarted"] {
                let daemon = boot(&config, Lane::Chat, &origin).await;
                for streamed in [false, true] {
                    let name = format!("{form:?} {client:?} {boot_name} {streamed}");
                    body["stream"] = json!(streamed);

                    let (status, sent) = turn(&daemon, &origin, client, &body).await;

                    assert_eq!(status, 200, "{name}");
                    let sent: Vec<_> = sent
                        .iter()
                        .map(|body| body["temperature"].to_string())
                        .collect();
                    assert_eq!(sent, ["5.0", "1.8"], "{name}");
                }
                daemon.shutdown().await;
            }
            assert_eq!(
                ledger_lanes(&config.usage.db_path),
                [""],
                "{form:?} {client:?}: the first boot's boundary row alone",
            );
            drop(dir);
        }
    }

    /// A Chat provider counts no tokens, so no count carries a temperature.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_token_count_on_a_chat_provider_sends_nothing() {
        let origin = origin_with_range(Form::Range).await;
        let (config, dir) = config_of(Lane::Chat, "");
        let daemon = boot(&config, Lane::Chat, &origin).await;

        reqwest::Client::new()
            .post(format!("{}/v1/messages/count_tokens", daemon.base_url))
            .json(&json!({"model": MODEL_ALIAS, "temperature": 5,
                "messages": [{"role": "user", "content": "hello"}]}))
            .send()
            .await
            .expect("the daemon answers");

        assert!(wire_bodies(&origin).await.is_empty());
        daemon.shutdown().await;
        drop(dir);
    }
}
