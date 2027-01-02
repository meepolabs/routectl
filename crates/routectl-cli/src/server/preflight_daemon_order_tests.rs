// A two-target chain whose first target refused one setting, over real HTTP on
// both sides: which target serves the requests after the refusal and what it is
// sent, whole, streamed and as a token count, in the process that learned it
// and in one restarted from the same ledger.
// `include!`d into preflight_daemon_chain_tests.rs, inside its `chain` module;
// the fixtures and imports live there.

mod order {
    use super::*;

    const SECOND: &str = "second";

    /// One refused setting: the client's members, the refusal it draws, what
    /// the first target is sent instead, and whether the setting is retested
    /// on the first whole request after a restart.
    #[derive(Clone, Copy)]
    struct Setting {
        path: &'static str,
        params: fn() -> Value,
        refused: fn(&Value) -> bool,
        refusal: fn() -> ResponseTemplate,
        repaired: fn(&mut Value),
        retested: bool,
    }

    const SETTINGS: [Setting; 4] = [
        Setting {
            path: "temperature",
            params: || json!({"temperature": 0.5}),
            refused: |body| body.get("temperature").is_some(),
            refusal: || {
                ResponseTemplate::new(400).set_body_json(json!({"type": "error", "error": {
                    "type": "invalid_request_error",
                    "message": "temperature: Extra inputs are not permitted",
                }}))
            },
            repaired: |body| {
                body.as_object_mut()
                    .expect("an object")
                    .remove("temperature");
            },
            retested: true,
        },
        Setting {
            path: MAX_TOKENS_PATH,
            params: || json!({"max_tokens": SENT}),
            refused: |body| body["max_tokens"] == json!(SENT),
            refusal: || captured("max-tokens-above-model-limit-messages.json"),
            repaired: |body| body["max_tokens"] = json!(NAMED_LIMIT),
            retested: false,
        },
        Setting {
            path: "output_config.effort.xhigh",
            params: || json!({"thinking": {"type": "adaptive"}, "output_config": {"effort": "xhigh"}}),
            refused: |body| body["output_config"]["effort"] == json!("xhigh"),
            refusal: || captured("effort-xhigh-unsupported-opus-4-5.json"),
            repaired: |body| body["output_config"]["effort"] = json!("high"),
            retested: false,
        },
        Setting {
            path: DISABLED_PATH,
            params: || json!({"thinking": {"type": "disabled"}}),
            refused: |body| body["thinking"]["type"] == json!("disabled"),
            refusal: || captured("thinking-type-disabled-unsupported.json"),
            repaired: |body| {
                body["thinking"] = json!({"type": "adaptive"});
                body["output_config"] = json!({"effort": "low"});
            },
            retested: false,
        },
    ];

    impl Setting {
        fn body(&self, stream: bool) -> Value {
            let mut body = json!({"model": ALIAS, "max_tokens": 4096, "stream": stream});
            for (key, value) in (self.params)().as_object().expect("an object") {
                body[key] = value.clone();
            }
            with_conversation(body)
        }

        /// `sent` with this setting repaired.
        fn repaired(&self, sent: &Value) -> Value {
            let mut body = sent.clone();
            (self.repaired)(&mut body);
            body
        }
    }

    /// An upstream refusing what `setting` names, and answering every other
    /// request with `otherwise`.
    async fn upstream(
        setting: Option<Setting>,
        otherwise: fn(&wiremock::Request) -> ResponseTemplate,
    ) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                match setting {
                    Some(setting) if (setting.refused)(&body) => (setting.refusal)(),
                    _ => otherwise(request),
                }
            })
            .mount(&server)
            .await;
        server
    }

    fn reply(request: &wiremock::Request) -> ResponseTemplate {
        if request.url.path().ends_with("/count_tokens") {
            return ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 7}));
        }
        messages_reply(request)
    }

    /// Two entries of one kind on one alias, with the ledger in the returned
    /// directory, which outlives every daemon booted over it.
    fn pair_config() -> (Arc<Config>, tempfile::TempDir) {
        let (config, dir) = daemon_config();
        let mut config = Arc::try_unwrap(config).expect("one owner");
        config.retry.max_attempts = 1;
        let entry = config.providers["p0"].clone();
        config.providers.insert("p1".to_string(), entry);
        config
            .models
            .insert(SECOND.to_string(), ModelEntry::new("p1", "claude-opus-4-5"));
        config.aliases.insert(
            ALIAS.to_string(),
            AliasValue::Chain(vec![NICKNAME.to_string(), SECOND.to_string()]),
        );
        (Arc::new(config), dir)
    }

    async fn boot(config: &Arc<Config>, first: &MockServer, second: &MockServer) -> Daemon {
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(
            [
                (NICKNAME, "p0", "claude-sonnet-4-5", first),
                (SECOND, "p1", "claude-opus-4-5", second),
            ]
            .map(|(nickname, entry, model, upstream)| {
                let addr = *upstream.address();
                let mut cfg = provider_config(format!("http://api.anthropic.com:{}", addr.port()));
                cfg.id = entry.into();
                let provider = AnthropicApiProvider::new(cfg).with_host_resolved_to_for_tests(addr);
                (
                    nickname.to_string(),
                    Arc::new(ResolvedModel::new(
                        nickname,
                        entry,
                        Arc::new(provider) as Arc<dyn Provider>,
                        model,
                    )),
                )
            })
            .into(),
        );
        let scratch = tempfile::tempdir().expect("scratch dir");
        spawn_daemon(Arc::clone(config), scratch, router).await
    }

    /// Post `body` and return what `upstream` was sent for it.
    async fn turn(daemon: &Daemon, upstream: &MockServer, body: &Value) -> Vec<Value> {
        let before = wire_bodies(upstream).await.len();
        assert_eq!(post_inference(daemon, body).await, reqwest::StatusCode::OK);
        wire_bodies(upstream).await.split_off(before)
    }

    /// Count `setting`'s request and return what `upstream` was sent for it.
    async fn count(daemon: &Daemon, upstream: &MockServer, setting: &Setting) -> Vec<Value> {
        let before = wire_bodies(upstream).await.len();
        let mut body = setting.body(false);
        body.as_object_mut().expect("an object").remove("stream");
        let answer = reqwest::Client::new()
            .post(format!("{}/v1/messages/count_tokens", daemon.base_url))
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await
            .expect("the daemon answers");
        assert_eq!(answer.status(), reqwest::StatusCode::OK);
        wire_bodies(upstream).await.split_off(before)
    }

    async fn await_learned(daemon: &Daemon, db_path: &std::path::Path, path: &str) {
        let deadline = std::time::Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
        while ledger_rows(db_path, path) == 0 || daemon.confirmations().in_flight() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "{path}: the verdict's row never reached the ledger",
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The first target refuses a setting once and serves every later request,
    /// repaired before sending, on every surface; the second is never called.
    /// The rows that process wrote give a restarted one the same order.
    ///
    /// Mutation check: never keep a target in the router's
    /// `preflight_answers_every_refusal` -> red (the second target serves).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_setting_stays_on_the_first_target_repaired_across_a_restart() {
        for setting in SETTINGS {
            // Arrange
            let path = setting.path;
            let first = upstream(Some(setting), reply).await;
            let second = upstream(None, reply).await;
            let (config, _ledger) = pair_config();
            let db_path = config.usage.db_path.clone();
            let mut daemon = boot(&config, &first, &second).await;
            let learning = turn(&daemon, &first, &setting.body(false)).await;
            assert_eq!(learning.len(), 2, "{path}: premise: refused, then repaired");
            let sent = learning[0].clone();
            let repaired = setting.repaired(&sent);
            assert_eq!(learning[1], repaired, "{path}: premise");
            await_learned(&daemon, &db_path, path).await;

            for process in ["learned", "restarted"] {
                // Act
                let streamed = turn(&daemon, &first, &setting.body(true)).await;
                let counted = count(&daemon, &first, &setting).await;
                let whole = turn(&daemon, &first, &setting.body(false)).await;

                // Assert
                let mut expected = repaired.clone();
                expected["stream"] = json!(true);
                assert_eq!(streamed, [expected], "{path} {process}: streamed");
                assert_eq!(counted.len(), 1, "{path} {process}: counted");
                assert!(!(setting.refused)(&counted[0]), "{path} {process}: counted");
                let expected = if process == "restarted" && setting.retested {
                    vec![sent.clone(), repaired.clone()]
                } else {
                    vec![repaired.clone()]
                };
                assert_eq!(whole, expected, "{path} {process}: whole");
                assert!(wire_bodies(&second).await.is_empty(), "{path} {process}");
                daemon.shutdown().await;
                daemon = boot(&config, &first, &second).await;
            }
            daemon.shutdown().await;
        }
    }

    /// A first target that then fails for another reason hands the second the
    /// client's own request, with the setting.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_first_target_hands_the_second_the_setting_the_client_sent() {
        for setting in SETTINGS {
            // Arrange
            let path = setting.path;
            let first = upstream(Some(setting), reply).await;
            let second = upstream(None, reply).await;
            let (config, _ledger) = pair_config();
            let daemon = boot(&config, &first, &second).await;
            turn(&daemon, &first, &setting.body(false)).await;
            await_learned(&daemon, &config.usage.db_path, path).await;
            daemon.shutdown().await;
            let down = upstream(None, |_| ResponseTemplate::new(503)).await;
            let daemon = boot(&config, &down, &second).await;

            for stream in [true, false] {
                // Act
                let body = setting.body(stream);
                let tried = wire_bodies(&down).await.len();
                let served = turn(&daemon, &second, &body).await;

                // Assert
                let tried = wire_bodies(&down).await.split_off(tried);
                assert_eq!((tried.len(), served.len()), (1, 1), "{path} {stream}");
                if stream {
                    assert!(!(setting.refused)(&tried[0]), "{path}: repaired");
                }
                for member in (setting.params)().as_object().expect("an object").keys() {
                    assert_eq!(served[0][member], body[member], "{path} {stream}: {member}");
                }
            }
            daemon.shutdown().await;
        }
    }
}
