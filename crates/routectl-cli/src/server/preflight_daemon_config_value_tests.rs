// A `payload_extras` setting the provider refuses, over a real ledger: left out
// after the refusal and after a restart, and sent again once an operator purges
// the learned entry.
// `include!`d into the `one_call` module of preflight_daemon_one_call_tests.rs,
// whose lanes, clients and readers it uses.

mod config_value {
    use super::*;

    /// An origin refusing every body that holds `path`, a dotted name.
    async fn refusing(path: &'static str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                if held(&body, path) {
                    return ResponseTemplate::new(400).set_body_json(json!({"error": {
                        "message": format!("Unsupported parameter: '{path}' is not supported with this model."),
                        "type": "invalid_request_error", "param": path,
                        "code": "unsupported_parameter",
                    }}));
                }
                Lane::Chat.success()
            })
            .mount(&server)
            .await;
        server
    }

    fn held(body: &Value, path: &str) -> bool {
        path.split('.')
            .try_fold(body, |node, key| node.get(key))
            .is_some()
    }

    pub(super) async fn await_row(daemon: &Daemon, db_path: &std::path::Path) {
        let deadline = std::time::Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
        loop {
            let rows: i64 = routectl_usage::open_readonly(db_path)
                .expect("read-only open")
                .conn()
                .query_row("SELECT count(*) FROM capability_events", [], |row| {
                    row.get(0)
                })
                .expect("a count");
            if rows > 0 && daemon.confirmations().in_flight() == 0 {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "no ledger row");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_setting_stays_out_after_a_restart_and_returns_after_a_purge() {
        for (path, extras) in [
            ("zz_top", "zz_top = 1"),
            ("zz_map.a", "zz_map = { a = 1, b = 2 }"),
            ("zz-Odd_9", "zz-Odd_9 = 1"),
        ] {
            // Arrange
            let origin = refusing(path).await;
            let provider = format!("payload_extras = {{ {extras} }}\n");
            let (config, _ledger) = config_of(Lane::Chat, &provider);
            let body = Client::Messages.body(None);
            let sent = |bodies: Vec<Value>| -> Vec<bool> {
                bodies.iter().map(|body| held(body, path)).collect()
            };

            // Act / Assert
            let daemon = boot(&config, Lane::Chat, &origin).await;
            let (status, first) = turn(&daemon, &origin, Client::Messages, &body).await;
            assert_eq!((status, sent(first)), (200, vec![true, false]), "{path}");
            await_row(&daemon, &config.usage.db_path).await;
            daemon.shutdown().await;

            let daemon = boot(&config, Lane::Chat, &origin).await;
            let (status, next) = turn(&daemon, &origin, Client::Messages, &body).await;
            assert_eq!(
                (status, sent(next)),
                (200, vec![false]),
                "{path}: restarted"
            );

            let purged: Value = reqwest::Client::new()
                .post(format!("{}/control/capability/purge", daemon.base_url))
                .json(&json!({
                    "state_key": lane_key(),
                    "capability_key": format!("{}{}{path}", "fie", "ld:"),
                }))
                .send()
                .await
                .expect("the daemon answers")
                .json()
                .await
                .expect("a JSON answer");
            assert_eq!(purged["purged"], json!(true), "{path}: {purged}");
            let (status, again) = turn(&daemon, &origin, Client::Messages, &body).await;
            assert_eq!(
                (status, sent(again)),
                (200, vec![true, false]),
                "{path}: purged"
            );
            daemon.shutdown().await;
        }
    }
}
