// A client's choice of one tool call per reply, refused by the provider, over
// real HTTP on both sides: the daemon's three ingresses in front, a real Chat
// or Responses egress behind it talking to a mock origin. Each config entry
// keeps a remote base URL, which is what attribution reads; only the address
// the egress dials is the mock. Every assertion about what was sent reads the
// bodies the origin recorded.
// `include!`d into preflight_daemon_tests.rs; the fixtures and imports live
// there, and this fragment's own imports stay inside its module.

mod one_call {
    use super::*;

    use routectl_providers::bedrock::auth::ResolvedCreds;
    use routectl_providers::mantle::MantleAuth;
    use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const SEAT: &str = "p0";
    const MODEL_ALIAS: &str = "one-call-alias";
    const MODEL_NAME: &str = "one-call-model";
    const UPSTREAM: &str = "acme-chat-1";
    const REGION: &str = "us-west-2";
    const KEY: &str = "parallel_tool_calls";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Client {
        Messages,
        Responses,
        Chat,
    }

    const CLIENTS: [Client; 3] = [Client::Messages, Client::Responses, Client::Chat];

    impl Client {
        const fn ingress(self) -> &'static str {
            match self {
                Self::Messages => "/v1/messages",
                Self::Responses => "/v1/responses",
                Self::Chat => "/v1/chat/completions",
            }
        }

        /// This client's request offering two tools, saying `parallel` about
        /// several calls in its own format when it says anything.
        fn body(self, parallel: Option<bool>) -> Value {
            let schema = json!({"type": "object", "properties": {"q": {"type": "string"}}});
            let names = ["lookup", "store"];
            let mut body = match self {
                Self::Messages => json!({"model": MODEL_ALIAS, "max_tokens": 64,
                    "messages": [{"role": "user", "content": "hi"}],
                    "tools": names.map(|n| json!({"name": n, "input_schema": schema})),
                    "tool_choice": {"type": "any"}}),
                Self::Chat => json!({"model": MODEL_ALIAS, "max_tokens": 64,
                    "messages": [{"role": "user", "content": "hi"}],
                    "tools": names.map(|n| json!({"type": "function",
                        "function": {"name": n, "parameters": schema}})),
                    "tool_choice": "required"}),
                Self::Responses => json!({"model": MODEL_ALIAS, "input": "hi",
                    "tools": names.map(|n| json!({"type": "function", "name": n,
                        "parameters": schema})),
                    "tool_choice": "required"}),
            };
            match (self, parallel) {
                (_, None) => {}
                (Self::Messages, Some(parallel)) => {
                    body["tool_choice"]["disable_parallel_tool_use"] = json!(!parallel);
                }
                (Self::Responses | Self::Chat, Some(parallel)) => body[KEY] = json!(parallel),
            }
            body
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Lane {
        Chat,
        ChatMantle,
        Responses,
        ResponsesMantle,
    }

    impl Lane {
        const fn is_mantle(self) -> bool {
            matches!(self, Self::ChatMantle | Self::ResponsesMantle)
        }

        const fn speaks_chat(self) -> bool {
            matches!(self, Self::Chat | Self::ChatMantle)
        }

        const fn kind(self) -> &'static str {
            if self.speaks_chat() {
                "openai-compat"
            } else {
                "openai-responses"
            }
        }

        fn entry_toml(self) -> String {
            let format = if self.speaks_chat() {
                "openai-chat"
            } else {
                "openai-responses"
            };
            let key_ref = crate::test_secret::file_ref("one-call-key");
            let place = if self.is_mantle() {
                format!("cloud = {{ name = \"aws\", region = \"{REGION}\" }}")
            } else {
                "base_url = \"https://chat.example.test/v1\"".to_string()
            };
            format!(
                "[providers.{SEAT}]\nformat = \"{format}\"\n{place}\n\
                 credential = \"{key_ref}\"\nauth = \"bearer\"\n"
            )
        }

        fn provider(self, origin: &MockServer) -> Arc<dyn Provider> {
            let base = format!("{}/v1", origin.uri());
            let mantle = self.is_mantle().then(|| MantleAuth {
                region: REGION.into(),
                creds: ResolvedCreds::Bearer {
                    key: "one-call-key".into(),
                },
            });
            if self.speaks_chat() {
                return Arc::new(OpenAiCompatProvider::new(OpenAiCompatConfig {
                    mantle,
                    ..OpenAiCompatConfig::new(SEAT, base, "k")
                }));
            }
            let mut cfg = OpenAiResponsesConfig::new_with_auth(
                SEAT,
                Arc::new(routectl_core::StaticToken::new("k".to_string())),
            );
            cfg.base_url = base;
            cfg.persist_cookie_jar = false;
            cfg.auth_kind = if self.is_mantle() {
                AuthKind::BedrockMantle
            } else {
                AuthKind::ApiKey
            };
            cfg.mantle = mantle;
            Arc::new(OpenAiResponsesProvider::new(cfg))
        }

        fn success(self) -> ResponseTemplate {
            if self.speaks_chat() {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                    "model": UPSTREAM, "system_fingerprint": null,
                    "choices": [{"index": 0, "finish_reason": "stop",
                                 "message": {"role": "assistant", "content": "ok"}}],
                    "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
                }));
            }
            let done = json!({
                "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
                "status": "completed", "model": UPSTREAM,
                "output": [{"type": "message", "id": "m1", "role": "assistant",
                            "status": "completed",
                            "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
                "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
            });
            let mut created = done.clone();
            created["status"] = json!("in_progress");
            created["output"] = json!([]);
            let events: String = [
                json!({"type": "response.created", "response": created}),
                json!({"type": "response.output_item.added", "output_index": 0,
                       "item": {"type": "message", "id": "m1", "role": "assistant",
                                "status": "in_progress", "content": []}}),
                json!({"type": "response.output_text.delta", "output_index": 0,
                       "content_index": 0, "delta": "ok"}),
                json!({"type": "response.completed", "response": done}),
            ]
            .iter()
            .map(|data| {
                let event = data["type"].as_str().expect("an event type");
                format!("event: {event}\ndata: {data}\n\n")
            })
            .collect();
            ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")
        }
    }

    /// Whether the origin refuses a body holding this setting.
    type Refuses = fn(Option<&Value>) -> bool;

    const ANY_VALUE: Refuses = |setting| setting.is_some();
    const ONE_CALL_ONLY: Refuses = |setting| setting == Some(&json!(false));
    const NOTHING: Refuses = |_| false;

    /// The one row a lane of `kind` persists for the setting.
    fn learned_row(kind: &str) -> Row {
        let token = |s: &str| s.to_string();
        (
            token("broken"),
            token("f1"),
            token("self-identifying"),
            None,
            token(kind),
        )
    }

    /// The refusal three public reports quote for this setting.
    fn quoted_refusal() -> ResponseTemplate {
        ResponseTemplate::new(400).set_body_json(json!({"error": {
            "message": "Unsupported parameter: 'parallel_tool_calls' is not supported with this model.",
            "type": "invalid_request_error",
            "param": KEY,
            "code": "unsupported_parameter",
        }}))
    }

    fn streamed_chat_success() -> ResponseTemplate {
        let chunk = |delta: Value, finish: Value| {
            json!({"id": "c1", "object": "chat.completion.chunk", "created": 1_700_000_000_i64,
                "model": UPSTREAM,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
        };
        let events = format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            chunk(json!({"role": "assistant", "content": "ok"}), Value::Null),
            chunk(json!({}), json!("stop")),
        );
        ResponseTemplate::new(200).set_body_raw(events, "text/event-stream")
    }

    async fn origin(lane: Lane, refuses: Refuses, refusal: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).expect("a JSON body");
                if refuses(body.get(KEY)) {
                    refusal.clone()
                } else if lane.speaks_chat() && body["stream"] == json!(true) {
                    streamed_chat_success()
                } else {
                    lane.success()
                }
            })
            .mount(&server)
            .await;
        server
    }

    /// A config whose one entry is `lane`'s, with its ledger in the returned
    /// directory, which outlives every daemon booted over it.
    fn config_of(lane: Lane, extra_toml: &str) -> (Arc<Config>, tempfile::TempDir) {
        let mut config: Config =
            toml::from_str(&format!("{}{extra_toml}", lane.entry_toml())).expect("test toml");
        config
            .models
            .insert(MODEL_NAME.to_string(), ModelEntry::new(SEAT, UPSTREAM));
        for alias in [MODEL_ALIAS, "default"] {
            config.aliases.insert(
                alias.to_string(),
                AliasValue::Single(MODEL_NAME.to_string()),
            );
        }
        let dir = tempfile::tempdir().expect("usage tempdir");
        config.usage.db_path = dir.path().join("usage.db");
        (Arc::new(config), dir)
    }

    async fn boot(config: &Arc<Config>, lane: Lane, origin: &MockServer) -> Daemon {
        boot_chain(config, &[(MODEL_NAME, SEAT, lane, origin)]).await
    }

    /// A daemon serving each `(model, entry, lane, origin)` of `seats`.
    async fn boot_chain(config: &Arc<Config>, seats: &[(&str, &str, Lane, &MockServer)]) -> Daemon {
        let mut router = Router::new(Arc::clone(config));
        router.install_resolved_models(
            seats
                .iter()
                .map(|(model, entry, lane, origin)| {
                    let mut resolved = ResolvedModel::new(
                        (*model).to_string(),
                        (*entry).to_string(),
                        lane.provider(origin),
                        UPSTREAM.to_string(),
                    );
                    if let Some(extras) = &config.models[*model].payload_extras {
                        resolved = resolved.with_payload_extras(extras.clone());
                    }
                    ((*model).to_string(), Arc::new(resolved))
                })
                .collect(),
        );
        let scratch = tempfile::tempdir().expect("scratch dir");
        spawn_daemon(Arc::clone(config), scratch, router).await
    }

    /// Post `body` as `client` and return the client's status with every body
    /// the origin received for it.
    async fn turn(
        daemon: &Daemon,
        origin: &MockServer,
        client: Client,
        body: &Value,
    ) -> (u16, Vec<Value>) {
        daemon.assert_alive();
        let before = wire_bodies(origin).await.len();
        let response = reqwest::Client::new()
            .post(format!("{}{}", daemon.base_url, client.ingress()))
            .header("anthropic-version", "2023-06-01")
            .json(body)
            .send()
            .await
            .expect("the daemon answers");
        let status = response.status().as_u16();
        response.bytes().await.expect("the reply completes");
        (status, wire_bodies(origin).await.split_off(before))
    }

    fn setting_key() -> String {
        format!("{}{}{KEY}", "fie", "ld:")
    }

    fn lane_key() -> String {
        format!("{SEAT}#{UPSTREAM}")
    }

    /// Verdict, phase, tier, value, provider kind of every ledger row on the
    /// setting, in write order.
    type Row = (String, String, String, Option<String>, String);

    fn ledger_rows(db_path: &std::path::Path) -> Vec<Row> {
        let db = routectl_usage::open_readonly(db_path).expect("read-only open");
        let mut stmt = db
            .conn()
            .prepare(
                "SELECT verdict, phase, tier, upstream_token, provider_kind \
                 FROM capability_events WHERE lane_key = ?1 AND capability = ?2 ORDER BY id",
            )
            .expect("prepare");
        stmt.query_map([lane_key(), setting_key()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .expect("query")
        .collect::<std::result::Result<_, _>>()
        .expect("rows read")
    }

    async fn await_learned(daemon: &Daemon, db_path: &std::path::Path) {
        let deadline = std::time::Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
        while ledger_rows(db_path).is_empty() || daemon.confirmations().in_flight() > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "the committed verdict's row never reached the ledger",
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// `body` without the setting, everything else as it was.
    fn without_setting(body: &Value) -> Value {
        let mut body = body.clone();
        body.as_object_mut().expect("an object").remove(KEY);
        body
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_refused_one_call_setting_is_dropped_learned_and_stays_dropped_after_a_restart() {
        for client in CLIENTS {
            // Arrange
            let origin = origin(Lane::Chat, ANY_VALUE, quoted_refusal()).await;
            let (config, _ledger) = config_of(Lane::Chat, "");
            let db_path = config.usage.db_path.clone();
            let daemon = boot(&config, Lane::Chat, &origin).await;
            let body = client.body(Some(false));

            // Act
            let (status, first) = turn(&daemon, &origin, client, &body).await;

            // Assert
            assert_eq!(status, 200, "{client:?}: the retry serves: {first:?}");
            assert_eq!(first[0][KEY], json!(false), "{client:?}: premise: sent");
            assert_eq!(first[0]["tools"].as_array().map(Vec::len), Some(2));
            assert_eq!(first[0]["tool_choice"], json!("required"), "{client:?}");
            let repaired = without_setting(&first[0]);
            assert_eq!(first.len(), 2, "{client:?}: one refusal, one retry");
            assert_eq!(first[1], repaired, "{client:?}: only the setting is gone");
            await_learned(&daemon, &db_path).await;
            let (status, second) = turn(&daemon, &origin, client, &body).await;
            assert_eq!(
                (status, second),
                (200, vec![repaired.clone()]),
                "{client:?}"
            );
            daemon.shutdown().await;

            let restarted = boot(&config, Lane::Chat, &origin).await;
            let (status, retest) = turn(&restarted, &origin, client, &body).await;
            assert_eq!(
                (status, retest),
                (200, vec![first[0].clone(), repaired.clone()]),
                "{client:?}: a restart retests the refusal once, on one request",
            );
            let (status, next) = turn(&restarted, &origin, client, &body).await;
            assert_eq!((status, next), (200, vec![repaired]), "{client:?}: restart");
            restarted.shutdown().await;
        }
    }

    const SECOND_SEAT: &str = "p1";
    const SECOND_MODEL: &str = "second-model";

    /// [`config_of`] with a second entry of the same lane behind the first.
    fn chain_config(lane: Lane) -> (Arc<Config>, tempfile::TempDir) {
        let (config, dir) = config_of(lane, "");
        let mut config = Arc::try_unwrap(config).expect("one owner");
        let entry = config.providers[SEAT].clone();
        config.providers.insert(SECOND_SEAT.to_string(), entry);
        config.models.insert(
            SECOND_MODEL.to_string(),
            ModelEntry::new(SECOND_SEAT, UPSTREAM),
        );
        config.aliases.insert(
            MODEL_ALIAS.to_string(),
            AliasValue::Chain(vec![MODEL_NAME.to_string(), SECOND_MODEL.to_string()]),
        );
        (Arc::new(config), dir)
    }

    /// The first target of a chain learns the refusal, then keeps serving,
    /// without the setting, ahead of a second target that accepts it, for
    /// every client in `clients`, in this process and after a restart.
    async fn learned_refusal_keeps_the_order(lane: Lane, learner: Client, clients: &[Client]) {
        let name = format!("{lane:?}, learned from {learner:?}");
        let refusing = origin(lane, ONE_CALL_ONLY, quoted_refusal()).await;
        let accepting = origin(lane, NOTHING, quoted_refusal()).await;
        let seats = [
            (MODEL_NAME, SEAT, lane, &refusing),
            (SECOND_MODEL, SECOND_SEAT, lane, &accepting),
        ];
        let (config, _ledger) = chain_config(lane);
        let db_path = config.usage.db_path.clone();
        let mut daemon = boot_chain(&config, &seats).await;
        let (status, sent) = turn(&daemon, &refusing, learner, &learner.body(Some(false))).await;
        assert_eq!((status, sent.len()), (200, 2), "{name}: premise: repaired");
        await_learned(&daemon, &db_path).await;

        for process in ["learned", "restarted"] {
            if process == "restarted" && lane == Lane::Chat {
                let body = learner.body(Some(false));
                let (status, sent) = turn(&daemon, &refusing, learner, &body).await;
                assert_eq!((status, sent.len()), (200, 2), "{name}: the one retest");
            }
            for client in clients {
                let body = client.body(Some(false));
                let (status, sent) = turn(&daemon, &refusing, *client, &body).await;
                assert_eq!(
                    (status, sent.len()),
                    (200, 1),
                    "{name}: {process} {client:?}"
                );
                assert_ne!(sent[0].get(KEY), Some(&json!(false)), "{name}: {client:?}");
            }
            assert_eq!(wire_bodies(&accepting).await.len(), 0, "{name}: {process}");
            daemon.shutdown().await;
            daemon = boot_chain(&config, &seats).await;
        }
        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_same_format_clients_learned_refusal_keeps_the_chain_order_on_every_lane() {
        for (lane, client) in [
            (Lane::Chat, Client::Chat),
            (Lane::ChatMantle, Client::Chat),
            (Lane::Responses, Client::Responses),
            (Lane::ResponsesMantle, Client::Responses),
        ] {
            learned_refusal_keeps_the_order(lane, client, &[client]).await;
        }
    }

    /// One ledger row serves every client format on a direct Chat lane,
    /// whichever of them drew the refusal. The row a Chat client's own field
    /// writes is the one builds without this repair wrote too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_learned_refusal_serves_every_client_format_first_in_the_chain() {
        for learner in CLIENTS {
            learned_refusal_keeps_the_order(Lane::Chat, learner, &CLIENTS).await;
        }
    }

    /// The refusals that name the setting in prose alone, over the wire: the
    /// flat body and the enveloped one, on both statuses a refusal is read on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_quoted_prose_refusals_are_repaired_and_a_mere_mention_is_returned() {
        let flat = "feature 'parallel_tool_calls=false' is not currently supported";
        let prose = "unprocessable entity: parallel_tool_calls is not supported";
        let mention = "tools must be set when parallel_tool_calls is";
        for (text, repaired) in [(flat, true), (prose, true), (mention, false)] {
            for body in [
                json!({ "message": text }),
                json!({"error": {"message": text}}),
            ] {
                for status in [400, 422] {
                    let name = format!("{status} {body}");
                    let refusal = ResponseTemplate::new(status).set_body_json(&body);
                    let origin = origin(Lane::Chat, ANY_VALUE, refusal).await;
                    let (config, _ledger) = config_of(Lane::Chat, "");
                    let daemon = boot(&config, Lane::Chat, &origin).await;
                    let client = Client::Messages;

                    let (got, sent) =
                        turn(&daemon, &origin, client, &client.body(Some(false))).await;

                    let first = sent[0].clone();
                    assert_eq!(first[KEY], json!(false), "{name}: premise");
                    if repaired {
                        assert_eq!(got, 200, "{name}");
                        assert_eq!(sent, [first.clone(), without_setting(&first)], "{name}");
                    } else {
                        assert_eq!((got, sent.len()), (status, 1), "{name}");
                    }
                    daemon.shutdown().await;
                }
            }
        }
    }

    /// Errors that point at the setting without refusing it.
    fn pointing_errors() -> [(&'static str, Value); 3] {
        let error = |message: &str, code: Option<&str>| {
            json!({"error": {"message": message, "type": "invalid_request_error",
                "param": KEY, "code": code}})
        };
        [
            ("bare param", error("Invalid request.", None)),
            (
                "another code",
                error("Invalid request.", Some("invalid_value")),
            ),
            (
                "about the value",
                error("parallel_tool_calls must be a boolean", None),
            ),
        ]
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_error_that_only_points_at_the_setting_is_returned_after_one_call() {
        let mut requests = CLIENTS.map(|client| (client, false)).to_vec();
        requests.push((Client::Chat, true));
        for (error_name, error) in pointing_errors() {
            for (client, parallel) in requests.clone() {
                let name = format!("{error_name}, {client:?} {parallel}");
                let refusal = ResponseTemplate::new(400).set_body_json(&error);
                let origin = origin(Lane::Chat, ANY_VALUE, refusal).await;
                let (config, _ledger) = config_of(Lane::Chat, "");
                let daemon = boot(&config, Lane::Chat, &origin).await;

                let (status, sent) =
                    turn(&daemon, &origin, client, &client.body(Some(parallel))).await;

                assert_eq!((status, sent.len()), (400, 1), "{name}");
                assert_eq!(sent[0][KEY], json!(parallel), "{name}: premise");
                let counters = daemon.live_router().field_repair_counters();
                assert_eq!(
                    (counters.repair_attempted, counters.repair_lossy),
                    (0, 0),
                    "{name}",
                );
                assert_eq!(counters.field_named_no_row, 1, "{name}: still located");
                daemon.shutdown().await;
                assert!(ledger_rows(&config.usage.db_path).is_empty(), "{name}");
            }
        }
    }

    /// Such an error on a due retest settles nothing: the client gets it, the
    /// refusal stays learned, and the next request goes out without the field.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_retest_answered_by_an_error_that_only_points_at_the_setting_settles_nothing() {
        for client in CLIENTS {
            for (error_name, error) in pointing_errors() {
                let name = format!("{error_name}, {client:?}");
                let (config, _ledger) = config_of(Lane::Chat, "");
                learn_then_stop(&config, client).await;
                let refusal = ResponseTemplate::new(400).set_body_json(&error);
                let origin = origin(Lane::Chat, ANY_VALUE, refusal).await;
                let restarted = boot(&config, Lane::Chat, &origin).await;
                let body = client.body(Some(false));

                let (status, sent) = turn(&restarted, &origin, client, &body).await;

                assert_eq!((status, sent.len()), (400, 1), "{name}: the retest");
                assert_eq!(sent[0][KEY], json!(false), "{name}: premise");
                let counters = restarted.live_router().field_repair_counters();
                assert_eq!(
                    (counters.repair_lossy, counters.preflight_lossy_drops),
                    (0, 0),
                    "{name}",
                );
                let (status, next) = turn(&restarted, &origin, client, &body).await;
                assert_eq!((status, next.len()), (200, 1), "{name}: next");
                assert_eq!(next[0].get(KEY), None, "{name}: next");
                restarted.shutdown().await;
                assert_eq!(
                    ledger_rows(&config.usage.db_path),
                    [learned_row("openai-compat")],
                    "{name}: neither confirmed nor cleared",
                );
            }
        }
    }

    /// An operator's value of any kind replaces the client's choice at either
    /// level and is sent as written; none takes the field off the body.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn payload_extras_send_the_setting_as_written_and_never_remove_it() {
        for (lane, level) in [
            (Lane::Chat, "provider"),
            (Lane::Chat, "model"),
            (Lane::Responses, "provider"),
        ] {
            for literal in ["true", "false", "\"\"", "\"null\"", "0", "[]", "{}"] {
                let extras = format!("{{ {KEY} = {literal} }}");
                let provider = if level == "provider" {
                    format!("payload_extras = {extras}\n")
                } else {
                    String::new()
                };
                let (config, _ledger) = config_of(lane, &provider);
                let mut config = Arc::try_unwrap(config).expect("one owner");
                if level == "model" {
                    let model: ModelEntry = toml::from_str(&format!(
                        "provider = \"{SEAT}\"\nupstream = \"{UPSTREAM}\"\n\
                         payload_extras = {extras}\n"
                    ))
                    .expect("a model entry");
                    config.models.insert(MODEL_NAME.to_string(), model);
                }
                let config = Arc::new(config);
                let origin = origin(lane, NOTHING, quoted_refusal()).await;
                let daemon = boot(&config, lane, &origin).await;
                for client in CLIENTS {
                    let name = format!("{lane:?} {level} {literal}, {client:?}");

                    let (status, sent) =
                        turn(&daemon, &origin, client, &client.body(Some(false))).await;

                    assert_eq!((status, sent.len()), (200, 1), "{name}");
                    let written: Value = serde_json::from_str(literal).expect("a JSON literal");
                    assert_eq!(sent[0].get(KEY), Some(&written), "{name}");
                }
                daemon.shutdown().await;
            }
        }
        let null = format!("payload_extras = {{ {KEY} = null }}");
        assert!(
            toml::from_str::<toml::Value>(&null).is_err(),
            "the config format has no null to try",
        );
    }

    /// Learn the refusal on a direct Chat lane from `client` and stop that
    /// daemon, leaving its row on the ledger `config` names.
    async fn learn_then_stop(config: &Arc<Config>, client: Client) {
        let origin = origin(Lane::Chat, ANY_VALUE, quoted_refusal()).await;
        let daemon = boot(config, Lane::Chat, &origin).await;
        let (status, sent) = turn(&daemon, &origin, client, &client.body(Some(false))).await;
        assert_eq!((status, sent.len()), (200, 2), "{client:?}: premise");
        await_learned(&daemon, &config.usage.db_path).await;
        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_streamed_request_after_a_restart_leaves_the_field_out_from_the_first() {
        for client in CLIENTS {
            let (config, _ledger) = config_of(Lane::Chat, "");
            learn_then_stop(&config, client).await;
            let origin = origin(Lane::Chat, ANY_VALUE, quoted_refusal()).await;
            let restarted = boot(&config, Lane::Chat, &origin).await;
            let mut body = client.body(Some(false));
            body["stream"] = json!(true);

            for request in ["first", "second"] {
                let (status, sent) = turn(&restarted, &origin, client, &body).await;

                assert_eq!((status, sent.len()), (200, 1), "{client:?}: {request}");
                assert_eq!(sent[0]["stream"], json!(true), "{client:?}: premise");
                assert_eq!(sent[0].get(KEY), None, "{client:?}: {request}");
            }
            restarted.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_restart_retest_counts_one_loss_and_an_accepted_one_forgets_the_refusal() {
        for client in CLIENTS {
            let body = client.body(Some(false));
            let (config, _ledger) = config_of(Lane::Chat, "");
            learn_then_stop(&config, client).await;

            let refusing = origin(Lane::Chat, ANY_VALUE, quoted_refusal()).await;
            let restarted = boot(&config, Lane::Chat, &refusing).await;
            let (status, sent) = turn(&restarted, &refusing, client, &body).await;
            assert_eq!((status, sent.len()), (200, 2), "{client:?}: refused again");
            let counters = restarted.live_router().field_repair_counters();
            assert_eq!(
                (counters.repair_lossy, counters.preflight_lossy_drops),
                (1, 0),
                "{client:?}: one loss on the retested target",
            );
            restarted.shutdown().await;

            let accepting = origin(Lane::Chat, NOTHING, quoted_refusal()).await;
            let restarted = boot(&config, Lane::Chat, &accepting).await;
            for request in ["retest", "next"] {
                let (status, sent) = turn(&restarted, &accepting, client, &body).await;
                assert_eq!((status, sent.len()), (200, 1), "{client:?}: {request}");
                assert_eq!(sent[0][KEY], json!(false), "{client:?}: {request}");
            }
            let resident = restarted.live_router().learned_capability_snapshot();
            assert!(
                resident
                    .iter()
                    .all(|entry| entry.feature_key != setting_key()),
                "{client:?}: the accepted field cleared the refusal",
            );
            restarted.shutdown().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_provider_that_accepts_the_setting_keeps_receiving_it() {
        let origin = origin(Lane::Chat, NOTHING, quoted_refusal()).await;
        let (config, _ledger) = config_of(Lane::Chat, "");
        let daemon = boot(&config, Lane::Chat, &origin).await;
        for client in CLIENTS.into_iter().chain(CLIENTS) {
            let (status, sent) = turn(&daemon, &origin, client, &client.body(Some(false))).await;

            assert_eq!((status, sent.len()), (200, 1), "{client:?}");
            assert_eq!(sent[0][KEY], json!(false), "{client:?}");
        }
        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_chat_clients_own_refused_field_is_dropped_and_persisted_as_one_valueless_row() {
        let origin = origin(Lane::Chat, ANY_VALUE, quoted_refusal()).await;
        let (config, _ledger) = config_of(Lane::Chat, "");
        let db_path = config.usage.db_path.clone();
        let daemon = boot(&config, Lane::Chat, &origin).await;
        for value in [false, true] {
            let body = Client::Chat.body(Some(value));

            let (status, sent) = turn(&daemon, &origin, Client::Chat, &body).await;

            assert_eq!(status, 200, "{value}");
            let last = sent.last().expect("a body was sent");
            assert_eq!(last.get(KEY), None, "{value}");
            await_learned(&daemon, &db_path).await;
        }
        daemon.shutdown().await;
        assert_eq!(ledger_rows(&db_path), [learned_row("openai-compat")]);
    }

    /// The lanes this repair leaves alone. A client of the lane's own format
    /// has its member dropped and learned as any unmodeled member is; the
    /// Responses egress then writes its `true` default. A choice carried over
    /// from another format is refused back to the client.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn mantle_and_responses_lanes_learn_only_a_same_format_clients_own_member() {
        for lane in [Lane::ChatMantle, Lane::Responses, Lane::ResponsesMantle] {
            for client in CLIENTS {
                // Arrange
                let same_format = match client {
                    Client::Messages => false,
                    Client::Chat => lane.speaks_chat(),
                    Client::Responses => !lane.speaks_chat(),
                };
                let origin = origin(lane, ONE_CALL_ONLY, quoted_refusal()).await;
                let (config, _ledger) = config_of(lane, "");
                let db_path = config.usage.db_path.clone();
                let daemon = boot(&config, lane, &origin).await;
                let body = client.body(Some(false));
                let name = format!("{client:?} -> {lane:?}");

                // Act
                let (status, first) = turn(&daemon, &origin, client, &body).await;

                // Assert
                assert_eq!(first[0][KEY], json!(false), "{name}: premise: sent");
                if !same_format {
                    assert_eq!((status, first.len()), (400, 1), "{name}: returned");
                    daemon.shutdown().await;
                    assert_eq!(ledger_rows(&db_path), [], "{name}: nothing learned");
                    continue;
                }
                let mut repaired = without_setting(&first[0]);
                if !lane.speaks_chat() {
                    repaired[KEY] = json!(true);
                }
                assert_eq!(status, 200, "{name}");
                assert_eq!(first[1..], [repaired.clone()], "{name}: one retry");
                await_learned(&daemon, &db_path).await;
                assert_eq!(losses(&daemon), (1, 0), "{name}: lost at the repair");
                daemon.shutdown().await;
                assert_eq!(ledger_rows(&db_path), [learned_row(lane.kind())], "{name}");
                let restarted = boot(&config, lane, &origin).await;
                let (status, next) = turn(&restarted, &origin, client, &body).await;
                assert_eq!((status, next), (200, vec![repaired]), "{name}: restart");
                assert_eq!(losses(&restarted), (0, 1), "{name}: lost before sending");
                restarted.shutdown().await;
            }
        }
    }

    /// The one-call choices `daemon` lost at a repair, and before sending.
    fn losses(daemon: &Daemon) -> (u64, u64) {
        let counters = daemon.live_router().field_repair_counters();
        (counters.repair_lossy, counters.preflight_lossy_drops)
    }

    include!("preflight_daemon_config_value_tests.rs");
    include!("preflight_daemon_input_member_tests.rs");
    include!("preflight_daemon_restricted_tests.rs");

    include!("preflight_daemon_local_server_tests.rs");

    include!("preflight_daemon_low_limit_tests.rs");

    include!("preflight_daemon_temperature_range_tests.rs");
}
