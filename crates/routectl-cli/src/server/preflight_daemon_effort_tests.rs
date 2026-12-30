// A refused effort level learned and pre-flighted over real HTTP on both
// sides: the daemon's Anthropic ingress in front, a real anthropic-api egress
// behind it talking to a mock upstream that answers `xhigh` with the
// committed `Supported levels` capture.
// `include!`d into preflight_daemon_tests.rs; the fixtures and imports live
// there, and this fragment's own imports stay inside its module.

mod effort {
    use super::*;

    use routectl_providers::anthropic_api::{
        AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
    };
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const XHIGH_PATH: &str = "output_config.effort.xhigh";

    /// The committed anthropic-api capture of a model whose levels stop at
    /// `high` refusing `xhigh`.
    const CAPTURED: &str = "effort-xhigh-unsupported-opus-4-5";
    /// The same model's refusal of `xhigh` sent with thinking omitted.
    const CAPTURED_THINKING_OMITTED: &str = "effort-xhigh-unsupported-thinking-absent-opus-4-5";

    /// The committed anthropic-api capture `case`: its status and verbatim
    /// body.
    fn captured_rejection(case: &str) -> ResponseTemplate {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../routectl-router/tests/fixtures/rejections/anthropic-api")
            .join(format!("{case}.json"));
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture reads"))
                .expect("fixture parses");
        let status = u16::try_from(fixture["status"].as_u64().expect("fixture status"))
            .expect("an HTTP status");
        let body = fixture["body"].as_str().expect("fixture body").to_string();
        ResponseTemplate::new(status).set_body_raw(body, "application/json")
    }

    /// A mock upstream that refuses any body sending `xhigh` with the
    /// captured rejection `case` and serves everything else.
    async fn high_ceiling_upstream(case: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .and(body_partial_json(
                json!({"output_config": {"effort": "xhigh"}}),
            ))
            .respond_with(captured_rejection(case))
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
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(BTreeMap::from([resolved(
            upstream,
            (NICKNAME, "p0", "claude-sonnet-4-5"),
        )]));
        router
    }

    /// The model `nickname`, a real anthropic-api provider `entry` serving
    /// `model` and dialing `upstream`.
    fn resolved(
        upstream: &MockServer,
        (nickname, entry, model): (&str, &str, &str),
    ) -> (String, Arc<ResolvedModel>) {
        let addr = *upstream.address();
        let cfg = AnthropicApiConfig {
            id: entry.into(),
            auth: Arc::new(routectl_core::StaticToken::new("effort-key")),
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
        (
            nickname.to_string(),
            Arc::new(ResolvedModel::new(
                nickname.to_string(),
                entry.to_string(),
                Arc::new(provider) as Arc<dyn Provider>,
                model.to_string(),
            )),
        )
    }

    /// The shape a Claude Code turn sends at its highest effort: adaptive
    /// thinking beside `xhigh`.
    fn xhigh_body(streamed: bool) -> Value {
        with_conversation(json!({
            "model": ALIAS,
            "max_tokens": 64,
            "stream": streamed,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "xhigh"},
        }))
    }

    fn field_prefix() -> String {
        format!("{}{}", "fie", "ld:")
    }

    /// The persisted value of every ledger row the daemon wrote for the
    /// `xhigh` verdict, in write order.
    fn xhigh_ledger_values(db_path: &std::path::Path) -> Vec<Option<String>> {
        let key = format!("{}{XHIGH_PATH}", field_prefix());
        let db = routectl_usage::open_readonly(db_path).expect("read-only open");
        let mut stmt = db
            .conn()
            .prepare(
                "SELECT upstream_token FROM capability_events \
                 WHERE lane_key = ?1 AND capability = ?2 ORDER BY id",
            )
            .expect("prepare");
        stmt.query_map([STATE_KEY, key.as_str()], |r| r.get(0))
            .expect("query")
            .collect::<std::result::Result<_, _>>()
            .expect("rows read")
    }

    /// Wait until the committed verdict's row is on the daemon's ledger and its
    /// confirmation advancement has finished, so the next request reads the
    /// acknowledged state rather than racing it.
    async fn await_acknowledged_verdict(daemon: &Daemon, db_path: &std::path::Path) {
        let deadline = std::time::Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
        while xhigh_ledger_values(db_path).is_empty() || daemon.confirmations().in_flight() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the committed verdict's row never reached the ledger",
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Every resident effort key in the daemon's live learned registry.
    fn resident_effort_keys(daemon: &Daemon) -> Vec<String> {
        let effort_prefix = format!("{}output_config.effort.", field_prefix());
        daemon
            .live_router()
            .learned_capability_snapshot()
            .into_iter()
            .filter(|entry| entry.state_key == STATE_KEY)
            .map(|entry| entry.feature_key)
            .filter(|key| key.starts_with(&effort_prefix))
            .collect()
    }

    /// An adaptive turn's refused `xhigh` is retried at `high`, the level the
    /// refusal's list names nearest below it, and the success is learned as
    /// `xhigh -> high`; the NEXT turn over HTTP leaves already at `high` and
    /// draws no refusal. Every body after the first is the first with only its
    /// level changed.
    ///
    /// Mutation checks: make the ranked arm of the pre-flight transform answer
    /// no stored value -> red (the second turn goes out at `xhigh` and is
    /// refused again); empty the messages in the rewrite arm of the pre-flight
    /// transform -> red (the second turn's body).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_effort_level_is_learned_and_the_next_turn_preflights_the_listed_level() {
        for streamed in [false, true] {
            // Arrange
            let upstream = high_ceiling_upstream(CAPTURED).await;
            let (config, dir) = daemon_config();
            let db_path = config.usage.db_path.clone();
            let router = router_over_upstream(&config, &upstream);
            let daemon = spawn_daemon(config, dir, router).await;
            let body = xhigh_body(streamed);

            // Act: the first turn draws the rejection and the repaired retry.
            let first = post_inference(&daemon, &body).await;

            // Assert
            assert_eq!(first, reqwest::StatusCode::OK, "the repaired retry served");
            let bodies = wire_bodies(&upstream).await;
            let refused = bodies[0].clone();
            assert_eq!(refused["thinking"], json!({"type": "adaptive"}), "premise");
            assert_eq!(refused["messages"], conversation_turns(), "premise");
            let mut lowered = refused.clone();
            lowered["output_config"]["effort"] = json!("high");
            assert_eq!(
                bodies,
                [refused.clone(), lowered.clone()],
                "streamed={streamed}: one refused attempt, one retry at the listed level",
            );
            await_acknowledged_verdict(&daemon, &db_path).await;
            assert_eq!(
                xhigh_ledger_values(&db_path),
                vec![Some("shape:high".to_string())],
                "one ledger row carrying the learned level",
            );

            // Act: the second turn, same body.
            let second = post_inference(&daemon, &body).await;

            // Assert
            assert_eq!(second, reqwest::StatusCode::OK);
            assert_eq!(
                wire_bodies(&upstream).await,
                [refused, lowered.clone(), lowered],
                "streamed={streamed}: the second turn went out once, already at the \
                 learned level",
            );
            let counters = daemon.live_router().field_repair_counters();
            assert_eq!(counters.repair_attempted, 1, "only the first turn repaired");
            assert_eq!(counters.repair_succeeded, 1, "and its retry served");
            assert_eq!(counters.verdicts_learned, 1, "one verdict committed");
            assert_eq!(counters.preflight_actions, 1, "the second turn preflighted");
            assert_eq!(
                resident_effort_keys(&daemon),
                vec![format!("{}{XHIGH_PATH}", field_prefix())],
                "the learned registry holds the refused level's key alone",
            );
            daemon.shutdown().await;
        }
    }

    /// The lane that learns, a second upstream model on the same provider
    /// entry, and the same upstream model on a second entry.
    const LANES: [(&str, &str, &str); 3] = [
        (NICKNAME, "p0", "claude-sonnet-4-5"),
        ("other-model", "p0", "claude-opus-4-5"),
        ("other-entry", "p1", "claude-sonnet-4-5"),
    ];

    /// [`daemon_config`] serving every lane of [`LANES`], each beyond the
    /// first requested by its nickname.
    fn three_lane_config() -> (Arc<Config>, tempfile::TempDir) {
        let (config, dir) = daemon_config();
        let mut config = Arc::try_unwrap(config).expect("one owner");
        let entry = config.providers["p0"].clone();
        config.providers.insert("p1".to_string(), entry);
        for (nickname, entry, model) in &LANES[1..] {
            config
                .models
                .insert((*nickname).to_string(), ModelEntry::new(*entry, *model));
        }
        (Arc::new(config), dir)
    }

    /// A daemon over `config` and a mock upstream of its own, so the bodies
    /// recorded are this process's alone. The ledger's directory stays with
    /// the caller, so it outlives the daemon.
    async fn boot(config: &Arc<Config>) -> (Daemon, MockServer) {
        let upstream = high_ceiling_upstream(CAPTURED_THINKING_OMITTED).await;
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(LANES.map(|lane| resolved(&upstream, lane)).into());
        let scratch = tempfile::tempdir().expect("scratch dir");
        let daemon = spawn_daemon(Arc::clone(config), scratch, router).await;
        (daemon, upstream)
    }

    /// Post an `xhigh` turn that omits thinking to `model` and return the
    /// effort of each body it sent upstream.
    async fn levels_sent(daemon: &Daemon, upstream: &MockServer, model: &str) -> Vec<String> {
        let before = wire_bodies(upstream).await.len();
        let mut body = xhigh_body(false);
        body["model"] = json!(model);
        body.as_object_mut().expect("an object").remove("thinking");

        assert_eq!(post_inference(daemon, &body).await, reqwest::StatusCode::OK);

        let bodies = wire_bodies(upstream).await.split_off(before);
        assert!(
            bodies.iter().all(|body| body.get("thinking").is_none()),
            "premise: no thinking reached the wire",
        );
        bodies
            .iter()
            .map(|body| {
                body["output_config"]["effort"]
                    .as_str()
                    .expect("a level")
                    .to_string()
            })
            .collect()
    }

    /// A turn that omits thinking and is refused `xhigh` in so many words
    /// teaches its lane: the next turn leaves at `high`, in this process and
    /// in one restarted from the same ledger. Another upstream model on the
    /// same entry, and the same model on another entry, still send `xhigh`
    /// after the restart.
    ///
    /// Mutation check: learn no absent-thinking step -> red (the second turn
    /// is refused again and no row reaches the ledger).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_level_refused_with_thinking_omitted_stays_learned_across_a_restart_on_its_lane() {
        let (config, _ledger) = three_lane_config();
        let db_path = config.usage.db_path.clone();
        let (daemon, upstream) = boot(&config).await;

        let first = levels_sent(&daemon, &upstream, ALIAS).await;

        assert_eq!(first, ["xhigh", "high"], "refused, then repaired");
        await_acknowledged_verdict(&daemon, &db_path).await;
        assert_eq!(levels_sent(&daemon, &upstream, ALIAS).await, ["high"]);
        daemon.shutdown().await;

        let (restarted, upstream) = boot(&config).await;

        assert_eq!(
            resident_effort_keys(&restarted),
            vec![format!("{}{XHIGH_PATH}", field_prefix())],
            "replayed from the ledger",
        );
        assert_eq!(levels_sent(&restarted, &upstream, ALIAS).await, ["high"]);
        for (nickname, _, _) in &LANES[1..] {
            assert_eq!(
                levels_sent(&restarted, &upstream, nickname).await,
                ["xhigh", "high"],
                "{nickname}: nothing learned elsewhere applies",
            );
        }
        restarted.shutdown().await;
    }
}
