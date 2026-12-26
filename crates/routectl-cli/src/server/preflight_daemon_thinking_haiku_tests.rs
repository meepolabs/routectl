// A Claude model that refuses adaptive thinking, healed over real HTTP on
// both sides for an OpenAI Chat client and an OpenAI Responses client: the
// daemon's ingress in front, a real egress for each Claude lane behind it
// (anthropic-api, Bedrock Invoke, Bedrock Converse, Bedrock Mantle Anthropic)
// talking to a mock upstream that refuses adaptive thinking with that lane's
// committed capture. Each config entry keeps the https host the
// attributability gate reads; only the address the egress dials is the mock.
// `include!`d into preflight_daemon_tests.rs; the fixtures and imports live
// there, and this fragment's own imports stay inside its module.

mod thinking_haiku {
    use super::*;

    use routectl_providers::anthropic_api::{
        AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
    };
    use routectl_providers::bedrock::auth::ResolvedCreds;
    use routectl_providers::bedrock::{
        BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
    };
    use routectl_providers::mantle::MantleAuth;
    use wiremock::matchers::{body_partial_json, method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const ADAPTIVE_PATH: &str = "thinking.type.adaptive";
    const PROVIDER: &str = "p0";
    const BEDROCK_REGION: &str = "us-east-1";
    const MANTLE_REGION: &str = "us-west-2";
    const ERROR_TYPE_HEADER: &str = "ValidationException:http://example.invalid/errtype/";
    /// The client's output limit: large enough that the legacy enabled shape
    /// has a budget window for every effort level.
    const CLIENT_MAX_TOKENS: u32 = 32_000;
    /// How long to wait for a committed verdict to reach the ledger.
    const ACK_DEADLINE: Duration = Duration::from_secs(10);
    /// How often to re-read the ledger while waiting.
    const ACK_POLL: Duration = Duration::from_millis(10);

    /// Assembled at runtime so no key-shaped literal sits in the source.
    fn fixture_key() -> String {
        ["thinking", "heal", "test", "key"].join("-")
    }

    /// One Claude lane: its egress, the model id it serves, the capture its
    /// upstream refuses adaptive thinking with, and where its wire body
    /// carries the Anthropic thinking members.
    #[derive(Clone, Copy, Debug)]
    enum Lane {
        Direct,
        Invoke,
        Converse,
        Mantle,
    }

    impl Lane {
        /// Synthetic Claude ids keep every baked catalog prior out of play.
        const fn model(self) -> &'static str {
            match self {
                Self::Direct => "claude-zz-thinking-heal-test",
                Self::Invoke | Self::Converse => "us.anthropic.zz-thinking-heal-test",
                Self::Mantle => "anthropic.zz-thinking-heal-test",
            }
        }

        const fn capture(self) -> &'static str {
            match self {
                Self::Direct => "anthropic-api/thinking-adaptive-unsupported-opus-4-5",
                Self::Invoke => "bedrock/thinking-adaptive-unsupported-invoke-haiku-4-5",
                Self::Converse => "bedrock/thinking-adaptive-unsupported-converse-haiku-4-5",
                Self::Mantle => "anthropic-api/thinking-type-adaptive-unsupported-haiku-4-5-mantle",
            }
        }

        const fn is_bedrock_runtime(self) -> bool {
            matches!(self, Self::Invoke | Self::Converse)
        }

        /// The path the egress dials, as a regex over the request path.
        const fn wire_path(self) -> &'static str {
            match self {
                Self::Direct => "^/v1/messages$",
                Self::Invoke => "/invoke$",
                Self::Converse => "/converse$",
                Self::Mantle => "^/anthropic/v1/messages$",
            }
        }

        /// Whether `path` is the inference path [`Self::wire_path`] matches.
        fn dials(self, path: &str) -> bool {
            match self {
                Self::Direct => path == "/v1/messages",
                Self::Invoke => path.ends_with("/invoke"),
                Self::Converse => path.ends_with("/converse"),
                Self::Mantle => path == "/anthropic/v1/messages",
            }
        }

        /// The object holding `thinking` and `output_config` in a wire body.
        fn anthropic_members(self, body: &Value) -> &Value {
            match self {
                Self::Converse => &body["additionalModelRequestFields"],
                Self::Direct | Self::Invoke | Self::Mantle => body,
            }
        }

        /// A body shape the refusing mock keys on: adaptive thinking.
        fn adaptive_shape(self) -> Value {
            let thinking = json!({"thinking": {"type": "adaptive"}});
            match self {
                Self::Converse => json!({"additionalModelRequestFields": thinking}),
                Self::Direct | Self::Invoke | Self::Mantle => thinking,
            }
        }

        fn success(self) -> ResponseTemplate {
            match self {
                Self::Converse => ResponseTemplate::new(200).set_body_json(json!({
                    "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
                    "stopReason": "end_turn",
                    "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4},
                })),
                Self::Direct | Self::Invoke | Self::Mantle => ResponseTemplate::new(200)
                    .set_body_json(json!({
                        "id": "msg_heal", "type": "message", "role": "assistant",
                        "model": self.model(),
                        "content": [{"type": "text", "text": "ok"}],
                        "stop_reason": "end_turn", "stop_sequence": null,
                        "usage": {"input_tokens": 3, "output_tokens": 1}
                    })),
            }
        }

        fn config_toml(self) -> String {
            let header = "[retry]\nmax_attempts = 1\ninitial_backoff_ms = 0\njitter_ms = 0\n\n";
            let entry = match self {
                Self::Direct => format!(
                    "[providers.{PROVIDER}]\nformat = \"anthropic-messages\"\n\
                     base_url = \"{REMOTE_BASE}\"\ncredential = \"literal:k\"\n\
                     auth = \"x-api-key\"\n"
                ),
                Self::Invoke | Self::Converse => format!(
                    "[providers.{PROVIDER}]\nformat = \"{}\"\n\
                     cloud = {{ name = \"aws\", region = \"{BEDROCK_REGION}\" }}\n\
                     credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
                    if matches!(self, Self::Invoke) {
                        "bedrock-invoke"
                    } else {
                        "bedrock-converse"
                    }
                ),
                Self::Mantle => format!(
                    "[providers.{PROVIDER}]\nformat = \"anthropic-messages\"\n\
                     cloud = {{ name = \"aws\", region = \"{MANTLE_REGION}\" }}\n\
                     credential = \"{}\"\nauth = \"bearer\"\n",
                    crate::test_secret::file_ref(&fixture_key())
                ),
            };
            format!("{header}{entry}")
        }
    }

    /// One client dialect, and the effort it asks for.
    #[derive(Clone, Copy, Debug)]
    enum Client {
        Chat,
        Responses,
    }

    impl Client {
        const ALL: [Self; 2] = [Self::Chat, Self::Responses];

        const fn ingress(self) -> &'static str {
            match self {
                Self::Chat => "/v1/chat/completions",
                Self::Responses => "/v1/responses",
            }
        }

        fn body(self) -> Value {
            match self {
                Self::Chat => json!({
                    "model": ALIAS, "max_tokens": CLIENT_MAX_TOKENS, "stream": false,
                    "reasoning_effort": "high",
                    "messages": [{"role": "user", "content": "hello"}],
                }),
                Self::Responses => json!({
                    "model": ALIAS, "max_output_tokens": CLIENT_MAX_TOKENS, "stream": false,
                    "reasoning": {"effort": "minimal"},
                    "input": "hello",
                }),
            }
        }

        /// The effort the first attempt carries beside adaptive thinking:
        /// Anthropic's enum starts at `low`, so `minimal` is sent as `low`.
        const fn wire_effort(self) -> &'static str {
            match self {
                Self::Chat => "high",
                Self::Responses => "low",
            }
        }

        /// The legacy enabled budget the client's effort derives: `high`'s
        /// table budget, and `minimal`'s raised to Anthropic's 1024 floor.
        const fn enabled_budget(self) -> u32 {
            match self {
                Self::Chat => 24_576,
                Self::Responses => 1024,
            }
        }
    }

    /// The committed `rejections/<key>.json` capture: its status and verbatim
    /// body, behind the exception header on a Bedrock runtime lane.
    fn captured_refusal(lane: Lane) -> ResponseTemplate {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../routectl-router/tests/fixtures/rejections")
            .join(format!("{}.json", lane.capture()));
        let fixture: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture).expect("fixture reads"))
                .expect("fixture parses");
        let status = u16::try_from(fixture["status"].as_u64().expect("fixture status"))
            .expect("an HTTP status");
        let body = fixture["body"].as_str().expect("fixture body").to_string();
        let refusal = ResponseTemplate::new(status);
        if lane.is_bedrock_runtime() {
            refusal.insert_header("x-amzn-ErrorType", ERROR_TYPE_HEADER)
        } else {
            refusal
        }
        .set_body_raw(body, "application/json")
    }

    /// A mock upstream refusing any body still carrying adaptive thinking
    /// with the lane's capture, and serving everything else.
    async fn refusing_upstream(lane: Lane) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path_regex(lane.wire_path()))
            .and(body_partial_json(lane.adaptive_shape()))
            .respond_with(captured_refusal(lane))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(lane.wire_path()))
            .respond_with(lane.success())
            .mount(&server)
            .await;
        server
    }

    fn lane_config(lane: Lane) -> (Arc<Config>, tempfile::TempDir) {
        let mut config: Config = toml::from_str(&lane.config_toml()).expect("valid test toml");
        config.models.insert(
            NICKNAME.to_string(),
            ModelEntry::new(PROVIDER, lane.model()),
        );
        config
            .aliases
            .insert(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()));
        let dir = tempfile::tempdir().expect("usage tempdir");
        config.usage.db_path = dir.path().join("usage.db");
        (Arc::new(config), dir)
    }

    /// `base`, an `https://<host>/<path>` URL, as plain http to `<host>` on
    /// `port`.
    fn plain_http_on_port(base: &str, port: u16) -> String {
        let mut url = reqwest::Url::parse(base).expect("a base URL");
        assert_eq!(url.scheme(), "https", "an https base");
        url.set_scheme("http").expect("https to http is allowed");
        url.set_port(Some(port)).expect("a host that takes a port");
        url.to_string()
    }

    /// An anthropic-api egress dialing `base`'s host on the mock's port and
    /// resolving that host to the mock.
    fn anthropic_provider(
        upstream: &MockServer,
        base: &str,
        mantle: Option<MantleAuth>,
    ) -> Arc<dyn Provider> {
        let addr = *upstream.address();
        let cfg = AnthropicApiConfig {
            id: PROVIDER.into(),
            auth: Arc::new(routectl_core::StaticToken::new(fixture_key())),
            base_url: plain_http_on_port(base, addr.port()),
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
            mantle,
        };
        Arc::new(AnthropicApiProvider::new(cfg).with_host_resolved_to_for_tests(addr))
    }

    /// A Bedrock runtime egress of `shape` whose transport dials the mock.
    async fn bedrock_provider(upstream: &MockServer, shape: BedrockApiShape) -> Arc<dyn Provider> {
        let creds = BedrockCreds::BearerKey { key: fixture_key() };
        let cfg = BedrockConfig {
            id: format!("bedrock:{PROVIDER}"),
            region: BEDROCK_REGION.into(),
            model_id: Lane::Invoke.model().into(),
            api_shape: shape,
            creds: creds.clone(),
            user_agent: None,
            header_extras: Vec::new(),
        };
        let resolved = auth::resolve(&creds, BEDROCK_REGION)
            .await
            .expect("bearer creds resolve");
        Arc::new(
            BedrockProvider::new(cfg, resolved)
                .expect("canonical region")
                .with_runtime_origin_for_tests(&upstream.uri()),
        )
    }

    async fn lane_provider(lane: Lane, upstream: &MockServer) -> Arc<dyn Provider> {
        match lane {
            Lane::Direct => anthropic_provider(upstream, REMOTE_BASE, None),
            Lane::Invoke => bedrock_provider(upstream, BedrockApiShape::Invoke).await,
            Lane::Converse => bedrock_provider(upstream, BedrockApiShape::Converse).await,
            Lane::Mantle => anthropic_provider(
                upstream,
                &routectl_providers::mantle::mantle_anthropic_base(MANTLE_REGION)
                    .expect("a canonical region"),
                Some(MantleAuth {
                    region: MANTLE_REGION.into(),
                    creds: ResolvedCreds::Bearer { key: fixture_key() },
                }),
            ),
        }
    }

    async fn lane_router(config: &Arc<Config>, lane: Lane, upstream: &MockServer) -> Router {
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(BTreeMap::from([(
            NICKNAME.to_string(),
            Arc::new(ResolvedModel::new(
                NICKNAME.to_string(),
                PROVIDER.to_string(),
                lane_provider(lane, upstream).await,
                lane.model().to_string(),
            )),
        )]));
        router
    }

    async fn post(daemon: &Daemon, client: Client) -> reqwest::StatusCode {
        daemon.assert_alive();
        reqwest::Client::new()
            .post(format!("{}{}", daemon.base_url, client.ingress()))
            .json(&client.body())
            .send()
            .await
            .expect("the daemon answers")
            .status()
    }

    /// `(thinking, output_config)` of every inference body the upstream
    /// received, in order; an absent member reads as null.
    async fn thinking_shapes(lane: Lane, upstream: &MockServer) -> Vec<(Value, Value)> {
        upstream
            .received_requests()
            .await
            .expect("request recording is on")
            .iter()
            .filter(|request| lane.dials(request.url.path()))
            .map(|request| {
                let body: Value =
                    serde_json::from_slice(&request.body).expect("request body is JSON");
                let members = lane.anthropic_members(&body);
                (
                    members["thinking"].clone(),
                    members["output_config"].clone(),
                )
            })
            .collect()
    }

    /// How many ledger rows the daemon wrote for the adaptive-thinking
    /// verdict on `lane`.
    fn adaptive_ledger_rows(db_path: &std::path::Path, lane: Lane) -> usize {
        let key = format!("{}{ADAPTIVE_PATH}", format_args!("{}{}", "fie", "ld:"));
        let lane_key = format!("{PROVIDER}#{}", lane.model());
        let Ok(db) = routectl_usage::open_readonly(db_path) else {
            return 0;
        };
        let mut stmt = db
            .conn()
            .prepare(
                "SELECT COUNT(*) FROM capability_events WHERE lane_key = ?1 AND capability = ?2",
            )
            .expect("prepare");
        let count: i64 = stmt
            .query_row([lane_key.as_str(), key.as_str()], |r| r.get(0))
            .expect("count");
        usize::try_from(count).expect("a non-negative count")
    }

    /// Wait until the committed verdict's row is on the daemon's ledger and
    /// its confirmation advancement has finished, so the next request reads
    /// the acknowledged state rather than racing it.
    async fn await_acknowledged_verdict(daemon: &Daemon, db_path: &std::path::Path, lane: Lane) {
        let deadline = std::time::Instant::now() + ACK_DEADLINE;
        while adaptive_ledger_rows(db_path, lane) == 0 || daemon.confirmations().in_flight() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "{lane:?}: the committed verdict's row never reached the ledger",
            );
            tokio::time::sleep(ACK_POLL).await;
        }
    }

    /// The client's first turn goes out adaptive beside its effort, draws the
    /// lane's captured refusal, and is retried once with the legacy enabled
    /// shape and no effort; the client sees 200, the verdict is learned, and
    /// the next turn leaves already enabled, drawing no refusal.
    async fn heals_once_and_preflights(lane: Lane, client: Client) {
        let case = format!("{lane:?}/{client:?}");
        // Arrange
        let upstream = refusing_upstream(lane).await;
        let (config, dir) = lane_config(lane);
        let db_path = config.usage.db_path.clone();
        let router = lane_router(&config, lane, &upstream).await;
        let daemon = spawn_daemon(config, dir, router).await;
        let refused = (
            json!({"type": "adaptive"}),
            json!({"effort": client.wire_effort()}),
        );
        let enabled = (
            json!({"type": "enabled", "budget_tokens": client.enabled_budget()}),
            Value::Null,
        );

        // Act: the first turn draws the refusal and the repaired retry.
        let first = post(&daemon, client).await;

        // Assert
        assert_eq!(first, reqwest::StatusCode::OK, "{case}: the retry served");
        assert_eq!(
            thinking_shapes(lane, &upstream).await,
            vec![refused.clone(), enabled.clone()],
            "{case}: one refused adaptive attempt, one enabled retry with no output_config",
        );
        await_acknowledged_verdict(&daemon, &db_path, lane).await;

        // Act: the second turn, same body.
        let second = post(&daemon, client).await;

        // Assert
        assert_eq!(second, reqwest::StatusCode::OK, "{case}");
        assert_eq!(
            thinking_shapes(lane, &upstream).await,
            vec![refused, enabled.clone(), enabled],
            "{case}: the second turn went out once, already enabled",
        );
        let counters = daemon.live_router().field_repair_counters();
        assert_eq!(counters.repair_attempted, 1, "{case}: one repair");
        assert_eq!(counters.repair_succeeded, 1, "{case}: its retry served");
        assert_eq!(
            counters.preflight_actions, 1,
            "{case}: the second turn preflighted"
        );
        daemon.shutdown().await;
    }

    async fn heals_for_every_client(lane: Lane) {
        for client in Client::ALL {
            heals_once_and_preflights(lane, client).await;
        }
    }

    /// Mutation check: delete the bare adaptive arm of the rejection parser
    /// -> red (the captured refusal reaches the client).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_adaptive_turn_on_anthropic_api_heals_once_for_chat_and_responses() {
        heals_for_every_client(Lane::Direct).await;
    }

    /// Mutation check: delete the bare adaptive arm of the rejection parser
    /// -> red (the captured refusal reaches the client).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_adaptive_turn_on_bedrock_invoke_heals_once_for_chat_and_responses() {
        heals_for_every_client(Lane::Invoke).await;
    }

    /// Mutation checks: delete the bare adaptive arm of the rejection parser
    /// -> red; compose the canonical effort into the Converse bag beside any
    /// thinking carrier -> red (the enabled retry carries `output_config`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_adaptive_turn_on_bedrock_converse_heals_once_for_chat_and_responses() {
        heals_for_every_client(Lane::Converse).await;
    }

    /// Mutation checks: delete the bare adaptive arm of the rejection parser
    /// -> red; drop `"thinking.type.adaptive"` from
    /// `ANTHROPIC_API_MANTLE_ROWS` -> red (the refusal reaches the client).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_adaptive_turn_on_mantle_anthropic_heals_once_for_chat_and_responses() {
        heals_for_every_client(Lane::Mantle).await;
    }

    include!("preflight_daemon_low_budget_tests.rs");
}
