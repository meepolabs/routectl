// The refusal of `inference_geo` over real HTTP on both sides.
// `include!`d into the `thinking_disabled` module of
// preflight_daemon_thinking_disabled_tests.rs, whose egress and ledger helpers
// it shares.

const REGION: &str = "inference_geo";

fn region_refusal() -> ResponseTemplate {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../routectl-router/tests/fixtures/rejections/anthropic-api/inference-geo-unsupported-organization.json"
    ))
    .expect("fixture parses");
    let body = fixture["body"].as_str().expect("fixture body").to_string();
    ResponseTemplate::new(400).set_body_raw(body, "application/json")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_global_region_is_left_out_and_a_chosen_region_ends_in_the_refusal() {
    for stream in [false, true] {
        let upstream = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(|request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("JSON");
                if body.get(REGION).is_some() {
                    region_refusal()
                } else {
                    messages_reply(request)
                }
            })
            .mount(&upstream)
            .await;
        let (config, dir) = daemon_config();
        let db_path = config.usage.db_path.clone();
        let router = router_over_upstream(&config, &upstream);
        let config_dir = tempfile::tempdir().expect("config tempdir");
        let config_path = write_config_file(config_dir.path());
        let hooks = crate::handlers::status::test_hooks::StatusTestHooks::default();
        let daemon = spawn_daemon_full(config, dir, router, hooks, Some(config_path)).await;
        let ask = |region: &str| {
            json!({"model": ALIAS, "max_tokens": 64, "stream": stream, REGION: region,
                "messages": [{"role": "user", "content": "hello"}]})
        };

        let first = post_inference(&daemon, &ask("global")).await;
        await_acknowledged_verdict(&daemon, &db_path, REGION).await;
        let second = post_inference(&daemon, &ask("global")).await;
        let chosen = post_inference(&daemon, &ask("us")).await;

        assert_eq!(
            (first.as_u16(), second.as_u16()),
            (200, 200),
            "stream {stream}"
        );
        assert_eq!(chosen.as_u16(), 400, "stream {stream}");
        let sent: Vec<Option<Value>> = wire_bodies(&upstream)
            .await
            .iter()
            .map(|body| body.get(REGION).cloned())
            .collect();
        assert_eq!(
            sent,
            [Some(json!("global")), None, None, Some(json!("us"))],
            "stream {stream}"
        );
        for page in ["/status/health", "/status/doctor"] {
            let panel = get_status(&daemon, page).await;
            let shown = available_data(&panel).to_string();
            assert!(
                shown.contains(REGION),
                "{page} shows the remembered refusal"
            );
        }
        daemon.shutdown().await;
    }
}
