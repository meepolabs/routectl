// The `max_tokens` ceiling over real HTTP on both sides: the daemon's
// Anthropic ingress in front, a real anthropic-api egress behind it talking
// to a mock upstream that answers with the committed capture.
// `include!`d into preflight_daemon_tests.rs; the fixtures and imports live
// there, and this fragment's own imports stay inside its module.

mod ceiling {
    use super::*;

    use routectl_providers::anthropic_api::{
        AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
    };
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MAX_TOKENS_PATH: &str = "max_tokens";
    /// The value the committed capture was refused for.
    const SENT: u64 = 1_000_000;
    /// The limit the committed capture names.
    const NAMED_LIMIT: u64 = 128_000;

    /// The committed anthropic-api capture of a model refusing a `max_tokens`
    /// above its own limit: its status and verbatim body.
    fn captured_rejection() -> ResponseTemplate {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(
            "../routectl-router/tests/fixtures/rejections/anthropic-api/\
             max-tokens-above-model-limit-messages.json",
        );
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture reads"))
                .expect("fixture parses");
        let status = u16::try_from(fixture["status"].as_u64().expect("fixture status"))
            .expect("an HTTP status");
        let body = fixture["body"].as_str().expect("fixture body").to_string();
        ResponseTemplate::new(status).set_body_raw(body, "application/json")
    }

    /// A mock upstream that refuses the body the capture was refused for and
    /// serves everything else.
    async fn capped_upstream() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_partial_json(json!({"max_tokens": SENT})))
            .respond_with(captured_rejection())
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(messages_reply)
            .mount(&server)
            .await;
        server
    }

    /// A Router over `config` whose `p0` is a real anthropic-api provider.
    ///
    /// The config entry keeps its remote https base URL, which is what the
    /// attributability gate reads; the provider dials the Anthropic host on
    /// the mock's port and resolves that host to the mock, so only the address
    /// the egress connects to is substituted.
    fn router_over_upstream(config: &Arc<Config>, upstream: &MockServer) -> Router {
        let addr = *upstream.address();
        let cfg = AnthropicApiConfig {
            id: "p0".into(),
            auth: Arc::new(routectl_core::StaticToken::new("ceiling-key")),
            base_url: format!("http://api.anthropic.com:{}", addr.port()),
            anthropic_version: "2023-06-01".into(),
            auth_kind: AuthKind::ApiKey,
            header_extras: Vec::new(),
            user_agent: None,
            forward_client_headers: Vec::new(),
            context_management: false,
            session_id: None,
            cloak: CloakConfig::default(),
            use_forwarded_bearer: false,
            client_identity: false,
            mantle: None,
        };
        let provider = AnthropicApiProvider::new(cfg).with_host_resolved_to_for_tests(addr);
        let mut router = Router::new(Arc::clone(config));
        let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
        models.insert(
            NICKNAME.to_string(),
            Arc::new(ResolvedModel::new(
                NICKNAME.to_string(),
                "p0".to_string(),
                Arc::new(provider) as Arc<dyn Provider>,
                "claude-sonnet-4-5".to_string(),
            )),
        );
        router.install_resolved_models(models);
        router
    }

    /// A client turn asking for the limit the capture was refused for.
    fn oversized_body(streamed: bool) -> Value {
        with_conversation(json!({
            "model": ALIAS,
            "max_tokens": SENT,
            "stream": streamed,
        }))
    }

    /// How many ledger rows the daemon wrote for the ceiling verdict.
    fn ceiling_ledger_rows(db_path: &std::path::Path) -> usize {
        let key = format!("{}{MAX_TOKENS_PATH}", format_args!("{}{}", "fie", "ld:"));
        let db = routectl_usage::open_readonly(db_path).expect("read-only open");
        let mut stmt = db
            .conn()
            .prepare(
                "SELECT COUNT(*) FROM capability_events WHERE lane_key = ?1 AND capability = ?2",
            )
            .expect("prepare");
        let count: i64 = stmt
            .query_row([STATE_KEY, key.as_str()], |r| r.get(0))
            .expect("count");
        usize::try_from(count).expect("a non-negative count")
    }

    /// Wait until the committed verdict's row is on the daemon's ledger and its
    /// confirmation advancement has finished, so the next request reads the
    /// acknowledged state rather than racing it.
    async fn await_acknowledged_verdict(daemon: &Daemon, db_path: &std::path::Path) {
        let deadline = std::time::Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
        while ceiling_ledger_rows(db_path) == 0 || daemon.confirmations().in_flight() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the committed verdict's row never reached the ledger",
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A client limit the model refuses is retried at the limit the refusal
    /// names, the retry's success commits that ceiling, and the NEXT request
    /// over HTTP leaves already at the ceiling. Every body after the first is
    /// the first with only its limit lowered.
    ///
    /// Mutation checks: drop the Messages ceiling arm from the rejection parser
    /// -> red (the captured 400 names no ceiling, so it reaches the client);
    /// empty the messages in the ceiling arm of the pre-flight transform -> red
    /// (the second turn's body).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_client_limit_is_clamped_and_the_next_turn_preflights_the_ceiling() {
        for streamed in [false, true] {
            // Arrange
            let upstream = capped_upstream().await;
            let (config, dir) = daemon_config();
            let db_path = config.usage.db_path.clone();
            let router = router_over_upstream(&config, &upstream);
            let daemon = spawn_daemon(config, dir, router).await;
            let body = oversized_body(streamed);

            // Act: the first turn draws the rejection and the clamped retry.
            let first = post_inference(&daemon, &body).await;

            // Assert
            assert_eq!(first, reqwest::StatusCode::OK, "the clamped retry served");
            let bodies = wire_bodies(&upstream).await;
            let refused = bodies[0].clone();
            assert_eq!(refused["max_tokens"], json!(SENT), "sent as asked");
            assert_eq!(refused["messages"], conversation_turns(), "premise");
            let mut clamped = refused.clone();
            clamped["max_tokens"] = json!(NAMED_LIMIT);
            assert_eq!(
                bodies,
                [refused.clone(), clamped.clone()],
                "streamed={streamed}: one refused attempt, one retry at the named limit",
            );
            await_acknowledged_verdict(&daemon, &db_path).await;

            // Act: the second turn, same body.
            let second = post_inference(&daemon, &body).await;

            // Assert
            assert_eq!(second, reqwest::StatusCode::OK);
            assert_eq!(
                wire_bodies(&upstream).await,
                [refused, clamped.clone(), clamped],
                "streamed={streamed}: the second turn went out once, already at the ceiling",
            );
            let counters = daemon.live_router().field_repair_counters();
            assert_eq!(counters.repair_succeeded, 1, "only the first turn repaired");
            assert_eq!(counters.preflight_actions, 1, "the second turn preflighted");
            assert_eq!(
                counters.repair_lossy, 1,
                "lowering a client's own limit is lossy",
            );
            daemon.shutdown().await;
        }
    }
}
