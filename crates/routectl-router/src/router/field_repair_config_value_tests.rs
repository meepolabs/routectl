// A value of the operator's `payload_extras` the provider refuses: repaired
// once, remembered when the field itself was refused, left out of later
// requests, and named once in the log. The same on every format, for a client
// of the format and of another one, whole and streamed.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing the chain seat, readers and requests.

#[cfg(all(feature = "bedrock", feature = "openai-responses"))]
mod config_value {
    use super::*;

    use routectl_core::RequestProvenance as From;
    use routectl_core::wire_check::{EditSite, IngressDialect, IngressWire};
    use routectl_providers::openai_responses::AuthKind;
    use serde_json::Value;

    use crate::wire_check_state::FieldRepairOutcome;

    const LINE: &str = "payload_extras setting refused by the provider";
    const SECRET: &str = "SECRETVAL";
    const PARALLEL: &str = "parallel_tool_calls";
    const CONVERSE_TOML: &str = "format = \"bedrock-converse\"\n\
        cloud = { name = \"aws\", region = \"us-east-1\" }\n\
        credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";

    /// One format: how it is configured, which client speaks it, and the name
    /// its learned entries are kept under.
    #[derive(Clone, Copy)]
    struct Format {
        name: &'static str,
        toml: &'static str,
        egress: Egress,
        client: From,
        lane: &'static str,
    }

    const CHAT: Format = Format {
        name: "chat",
        toml: OPENAI_COMPAT_TOML,
        egress: Egress::OpenAiCompat,
        client: From::OpenaiIngress,
        lane: "p0#acme-chat-1",
    };
    const CHAT_MANTLE: Format = Format {
        name: "chat mantle",
        toml: "format = \"openai-chat\"\n\
               cloud = { name = \"aws\", region = \"us-east-1\" }\n\
               credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        egress: Egress::OpenAiCompat,
        client: From::OpenaiIngress,
        lane: "p0#acme-chat-1",
    };
    const MESSAGES: Format = Format {
        name: "messages",
        toml: ANTHROPIC_API_TOML,
        egress: Egress::Anthropic,
        client: From::AnthropicIngress,
        lane: "p0#upstream",
    };
    const INVOKE: Format = Format {
        name: "invoke",
        toml: "format = \"bedrock-invoke\"\n\
               cloud = { name = \"aws\", region = \"us-east-1\" }\n\
               credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
        egress: Egress::Anthropic,
        client: From::AnthropicIngress,
        lane: "p0#upstream",
    };
    const RESPONSES: Format = Format {
        name: "responses",
        toml: "format = \"openai-responses\"\nbase_url = \"https://api.openai.com/v1\"\n\
               credential = \"literal:k\"\nauth = \"bearer\"\n",
        egress: Egress::OpenAiResponses(AuthKind::ApiKey),
        client: From::ResponsesIngress,
        lane: "p0#gpt-5.6-terra",
    };
    const RESPONSES_MANTLE: Format = Format {
        name: "responses mantle",
        toml: MANTLE_TOML,
        egress: Egress::OpenAiResponses(AuthKind::BedrockMantle),
        client: From::ResponsesIngress,
        lane: "p0#gpt-5.6-terra",
    };
    const MANTLE_TOML: &str = "format = \"openai-responses\"\n\
        cloud = { name = \"aws\", region = \"us-east-1\" }\n\
        credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
    const LOCAL_CHAT: &str = "format = \"openai-chat\"\nbase_url = \"http://localhost:18080/v1\"\n\
        credential = \"literal:k\"\nauth = \"bearer\"\n";

    /// Every format that sends a setting routectl does not know.
    const OPEN: [Format; 5] = [CHAT, CHAT_MANTLE, MESSAGES, INVOKE, RESPONSES];
    const PARALLEL_FORMATS: [Format; 4] = [CHAT, CHAT_MANTLE, RESPONSES, RESPONSES_MANTLE];
    const CLIENTS: [From; 3] = [
        From::AnthropicIngress,
        From::OpenaiIngress,
        From::ResponsesIngress,
    ];

    /// `from`'s request with `extras` at the top level of its own body.
    fn request(from: From, extras: &Value) -> ChatRequest {
        let mut req = req_on(ALIAS);
        req.max_tokens = Some(1024);
        req.reasoning = None;
        req.routectl_internal.anthropic_thinking_display = None;
        req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;
        req.routectl_internal.provenance = from;
        let mut client = json!({"model": ALIAS});
        if from == From::ResponsesIngress {
            client["input"] = json!([{"role": "user", "content": "hello"}]);
            client["max_output_tokens"] = json!(1024);
        } else {
            client["messages"] = json!([{"role": "user", "content": "hello"}]);
            client["max_tokens"] = json!(1024);
        }
        for (key, value) in extras.as_object().expect("an object") {
            client[key] = value.clone();
        }
        if extras.as_object().is_some_and(|extras| !extras.is_empty()) {
            req.provider_extras = Some(extras.clone());
        }
        req.routectl_internal.ingress_wire = Some(IngressWire {
            dialect: match from {
                From::AnthropicIngress => IngressDialect::Anthropic,
                From::ResponsesIngress => IngressDialect::Responses,
                _ => IngressDialect::Chat,
            },
            client_version: None,
            bytes: serde_json::to_vec(&client).expect("serialize").into(),
        });
        req
    }

    /// `from`'s request offering one tool, saying `parallel` about several
    /// calls in its own form when it says anything.
    fn tool_request(from: From, parallel: Option<bool>) -> ChatRequest {
        let extras = match parallel {
            Some(parallel) if from != From::AnthropicIngress => json!({ PARALLEL: parallel }),
            _ => json!({}),
        };
        let mut req = request(from, &extras);
        let tool = json!({"name": "lookup", "input_schema": {"type": "object"}});
        req.tools = Some(vec![routectl_core::ToolDef::Custom(
            serde_json::from_value(tool).expect("a custom tool"),
        )]);
        req.tool_choice = Some(match (from, parallel) {
            (From::AnthropicIngress, Some(parallel)) => {
                json!({"type": "any", "disable_parallel_tool_use": !parallel})
            }
            (From::AnthropicIngress, None) => json!({"type": "any"}),
            _ => json!("required"),
        });
        req
    }

    /// The refusal of the FIELD at `path`, in the words of `egress`.
    fn field_refused(egress: Egress, path: &str) -> Error {
        match egress {
            Egress::Anthropic => {
                anthropic_rejection(&format!("{path}: Extra inputs are not permitted"))
            }
            _ => openai_error(
                &format!("Unsupported parameter: '{path}' is not supported with this model."),
                path,
                "unsupported_parameter",
            ),
        }
    }

    /// A refusal naming `path` that is about the VALUE sent there.
    fn value_refused(egress: Egress, path: &str) -> Error {
        match egress {
            Egress::Anthropic => anthropic_rejection(&format!("{path}: Input should be 'auto'")),
            _ => openai_error(
                &format!("Invalid value for '{path}'."),
                path,
                "invalid_value",
            ),
        }
    }

    fn openai_error(message: &str, param: &str, code: &str) -> Error {
        let body = json!({"error": {"message": message, "param": param, "code": code,
            "type": "invalid_request_error"}});
        Error::upstream_full(
            "chain-seat",
            400,
            body.to_string(),
            None,
            Some("invalid_request_error".into()),
            Some(code.into()),
        )
    }

    /// The bedrock envelope is flat, so a refusal there is spelled again.
    fn on(format: Format, err: Error) -> Error {
        if format.name != INVOKE.name {
            return err;
        }
        let message = err
            .parsed_body()
            .and_then(|body| body.error_message().map(str::to_owned))
            .expect("a message");
        Error::upstream("chain-seat", 400, json!({"message": message}).to_string())
    }

    type Refuses = dyn Fn(&Value) -> Option<Error> + Send + Sync;

    /// A seat whose answer closes over what the case refuses.
    struct Refusing {
        inner: Arc<ChainSeat>,
        answer: Box<Refuses>,
        /// Per attempt, whether its request declares a field routectl took off.
        declared: Mutex<Vec<bool>>,
    }

    impl Refusing {
        fn new(
            format: Format,
            answer: impl Fn(&Value) -> Option<Error> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                inner: ChainSeat::new(format.egress, |_, _| None),
                answer: Box::new(move |body| answer(body).map(|err| on(format, err))),
                declared: Mutex::new(Vec::new()),
            })
        }

        fn sent_at(&self, path: &str) -> Vec<Option<Value>> {
            self.inner
                .bodies()
                .iter()
                .map(|body| at(body, path).cloned())
                .collect()
        }

        fn calls(&self) -> usize {
            self.inner.calls()
        }

        fn answered(&self, req: &ChatRequest) -> Result<()> {
            self.declared.lock().push(
                req.routectl_internal
                    .declared_edits
                    .iter()
                    .any(|edit| matches!(edit.site(), EditSite::FieldRepair | EditSite::Preflight)),
            );
            self.inner.answer(req)?;
            let bodies = self.inner.bodies();
            (self.answer)(bodies.last().expect("a body")).map_or(Ok(()), Err)
        }
    }

    fn at<'v>(body: &'v Value, path: &str) -> Option<&'v Value> {
        path.split('.').try_fold(body, |node, key| node.get(key))
    }

    #[async_trait::async_trait]
    impl Provider for Refusing {
        fn id(&self) -> &'static str {
            "chain-seat"
        }
        fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
            Ok(json!({}))
        }
        fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
            Err(Error::normalize_response("chain-seat", "unused"))
        }
        async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
            self.answered(&req).map(|()| success_response())
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            self.answered(&req).map(|()| {
                stream::iter(vec![Ok(content_chunk())]).boxed()
                    as BoxStream<'static, Result<ChatChunk>>
            })
        }
        async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
            self.answered(&req).map(|()| TokenCount {
                input_tokens: 7,
                ..Default::default()
            })
        }
    }

    /// Refuse the field at `path` whenever the body holds it.
    fn refusing_field(format: Format, path: &'static str) -> Arc<Refusing> {
        Refusing::new(format, move |body| {
            at(body, path).map(|_| field_refused(format.egress, path))
        })
    }

    /// A router over `seats`, each on its own provider entry, with
    /// `provider_extras` on the entry and `model_extras` on the model.
    fn router_over(
        toml: &str,
        global: &str,
        provider_extras: &str,
        model_extras: Option<Value>,
        seats: &[&Arc<Refusing>],
    ) -> Router {
        let mut text = format!("{ONE_ATTEMPT}{global}");
        for idx in 0..seats.len() {
            text.push_str(&format!("\n[providers.p{idx}]\n{toml}{provider_extras}"));
        }
        let mut config: Config = toml::from_str(&text).expect("valid test toml");
        config.aliases.insert(
            ALIAS.to_string(),
            AliasValue::Chain((0..seats.len()).map(|idx| format!("m{idx}")).collect()),
        );
        let mut router = Router::new(Arc::new(config)).with_wire_check_params(WIRE_CHECK_EVERY);
        router.install_resolved_models(
            seats
                .iter()
                .enumerate()
                .map(|(idx, seat)| {
                    let upstream = match seat.inner.egress {
                        Egress::Anthropic => "upstream",
                        Egress::OpenAiCompat => UNPROFILED_MODEL,
                        Egress::BedrockConverse => CONVERSE_MODEL,
                        _ => "gpt-5.6-terra",
                    };
                    let mut model = ResolvedModel::new(
                        format!("m{idx}"),
                        format!("p{idx}"),
                        Arc::clone(*seat) as Arc<dyn Provider>,
                        upstream,
                    );
                    if let Some(extras) = &model_extras {
                        model = model.with_payload_extras(extras.clone());
                    }
                    (format!("m{idx}"), Arc::new(model))
                })
                .collect(),
        );
        router.with_capability_writes_assumed_durable_for_tests()
    }

    fn router_of(format: Format, extras: &str, seat: &Arc<Refusing>) -> Router {
        let extras = format!("payload_extras = {{ {extras} }}\n");
        router_over(format.toml, "", &extras, None, &[seat])
    }

    struct Turn {
        served: bool,
        meta: crate::router::DispatchMeta,
        events: Vec<routectl_testkit::CapturedEvent>,
    }

    impl Turn {
        fn learned(&self) -> Vec<String> {
            verdicts(&self.meta)
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        }

        /// The capped lines, as (setting, action, learned).
        fn lines(&self) -> Vec<(String, String, bool)> {
            self.events
                .iter()
                .filter(|event| event.message == LINE)
                .map(|event| {
                    assert_eq!(event.level, tracing::Level::WARN);
                    let field = |name| event.field(name).expect(name).to_owned();
                    assert_eq!(field("provider"), "p0");
                    assert!(!field("model").is_empty());
                    (
                        field("setting"),
                        field("action"),
                        field("learned") == "true",
                    )
                })
                .collect()
        }

        /// How many per-request WARN lines the turn wrote about field changes.
        fn per_request_warnings(&self) -> usize {
            self.events
                .iter()
                .filter(|event| event.level == tracing::Level::WARN)
                .filter(|event| {
                    event.message == "envelope_field_repaired"
                        || event.field("event") == Some("envelope_field_preflight")
                })
                .count()
        }
    }

    /// Send `req`, then acknowledge what it learned as durably written.
    async fn turn(router: &Router, req: ChatRequest, stream: bool) -> Turn {
        let run = async {
            if stream {
                let opened = router.stream_with_options(req, RouterOptions::new()).await;
                (opened.result.is_ok(), opened.meta)
            } else {
                let done = router
                    .complete_with_options(req, RouterOptions::new())
                    .await;
                (done.result.is_ok(), done.meta)
            }
        };
        let ((served, meta), events) = routectl_testkit::with_capture(Box::pin(run)).await;
        for event in &events {
            let line = format!("{} {:?}", event.message, event.fields);
            assert!(!line.contains(SECRET), "a value reached the log: {line}");
        }
        assert!(
            !format!("{meta:?}").contains(SECRET),
            "a value reached a Debug"
        );
        acknowledge_meta(router, &meta);
        Turn {
            served,
            meta,
            events,
        }
    }

    fn line(setting: &str, action: &str, remembered: bool) -> Vec<(String, String, bool)> {
        vec![(setting.into(), action.into(), remembered)]
    }

    fn unexplained(router: &Router) -> std::collections::BTreeSet<String> {
        router
            .wire_check_snapshot()
            .findings
            .iter()
            .filter(|finding| finding.field_repair_outcome.is_none())
            .map(|finding| format!("{:?} {:?}", finding.path, finding.class))
            .collect()
    }

    /// The differences the wire check cannot explain on `router` and does not find
    /// for the same client's plain request with no config value.
    async fn new_losses(router: &Router, format: Format, client: From) -> Vec<String> {
        let seat = Refusing::new(format, |_| None);
        let plain = router_over(format.toml, "", "", None, &[&seat]);
        assert!(
            turn(&plain, request(client, &json!({})), false)
                .await
                .served
        );
        unexplained(router)
            .difference(&unexplained(&plain))
            .cloned()
            .collect()
    }

    // -----------------------------------------------------------------------
    // A refused field
    // -----------------------------------------------------------------------

    /// On every format and for every client format, whole and streamed: refused
    /// once, sent again without the field, remembered, and never sent again.
    #[tokio::test]
    async fn a_refused_config_field_is_removed_remembered_and_left_out() {
        for format in OPEN {
            for client in CLIENTS {
                if format.egress_is_responses() && client != format.client {
                    continue;
                }
                for stream in [false, true] {
                    let name = format!("{} {client:?} stream {stream}", format.name);
                    let seat = refusing_field(format, "zz_top");
                    let router = router_of(format, &format!("zz_top = \"{SECRET}\""), &seat);

                    let first = turn(&router, request(client, &json!({})), stream).await;
                    let second = turn(&router, request(client, &json!({})), stream).await;

                    assert!(first.served && second.served, "{name}");
                    assert_eq!(
                        seat.sent_at("zz_top"),
                        [Some(json!(SECRET)), None, None],
                        "{name}"
                    );
                    assert_eq!(first.learned(), [key("zz_top")], "{name}");
                    assert_eq!(first.lines(), line("zz_top", "removed", true), "{name}");
                    assert_eq!(second.lines(), [], "{name}: once");
                    assert_eq!(first.per_request_warnings(), 0, "{name}");
                    assert_eq!(second.per_request_warnings(), 0, "{name}");
                    assert!(
                        new_losses(&router, format, client).await.is_empty(),
                        "{name}"
                    );
                }
            }
        }
    }

    impl Format {
        fn egress_is_responses(self) -> bool {
            matches!(self.egress, Egress::OpenAiResponses(_))
        }
    }

    /// The client's value under the field goes with it, whether it is another
    /// one or the same, and the client's loss is reported on every request.
    #[tokio::test]
    async fn a_field_the_client_set_too_is_removed_whole_and_reported_each_time() {
        for format in OPEN {
            for client in [json!("c"), json!(SECRET)] {
                let name = format!("{} client {client}", format.name);
                let seat = refusing_field(format, "zz_top");
                let router = router_of(format, &format!("zz_top = \"{SECRET}\""), &seat);
                let req = || request(format.client, &json!({"zz_top": client, "zz_own": 1}));

                let first = turn(&router, req(), false).await;
                let second = turn(&router, req(), false).await;

                assert!(first.served && second.served, "{name}");
                assert_eq!(
                    seat.sent_at("zz_top"),
                    [Some(json!(SECRET)), None, None],
                    "{name}"
                );
                assert_eq!(seat.sent_at("zz_own"), vec![Some(json!(1)); 3], "{name}");
                assert_eq!(first.learned(), [key("zz_top")], "{name}");
                assert_eq!(first.lines(), line("zz_top", "removed", true), "{name}");
                assert_eq!(second.lines(), [], "{name}");
                assert_eq!(first.per_request_warnings(), 1, "{name}");
                assert_eq!(second.per_request_warnings(), 1, "{name}");
                assert!(
                    new_losses(&router, format, format.client).await.is_empty(),
                    "{name}"
                );
            }
        }
    }

    /// The provider entry and the model entry read alike.
    #[tokio::test]
    async fn a_value_of_the_model_entry_is_handled_as_one_of_the_provider_entry() {
        for format in OPEN {
            let seat = refusing_field(format, "zz_top");
            let extras = Some(json!({"zz_top": SECRET}));
            let router = router_over(format.toml, "", "", extras, &[&seat]);

            let first = turn(&router, request(format.client, &json!({})), false).await;
            let second = turn(&router, request(format.client, &json!({})), false).await;

            assert!(first.served && second.served, "{}", format.name);
            assert_eq!(seat.calls(), 3, "{}", format.name);
            assert_eq!(
                first.lines(),
                line("zz_top", "removed", true),
                "{}",
                format.name
            );
        }
    }

    /// Only the refused member goes; what the config and the client set beside
    /// it stays, and so does an object left empty. For a client of another
    /// format only the config's members are sent, so none is sent empty.
    #[tokio::test]
    async fn a_refused_nested_member_goes_alone() {
        let both = "zz_map = { a = \"SECRETVAL\", b = 2 }";
        let alone = "zz_map = { a = \"SECRETVAL\" }";
        for format in OPEN {
            for client in CLIENTS {
                if format.egress_is_responses() && client != format.client {
                    continue;
                }
                let own = client == format.client;
                let sibling = json!({"zz_map": {"c": 3}});
                let mut merged = json!({"b": 2});
                if own {
                    merged["c"] = json!(3);
                }
                let empty = own.then(|| json!({}));
                let clients = own.then(|| json!({"c": 3}));
                for (extras, sent, kept) in [
                    (both, json!({}), Some(json!({"b": 2}))),
                    (both, sibling.clone(), Some(merged)),
                    (alone, json!({}), empty),
                    (alone, sibling.clone(), clients),
                ] {
                    let name = format!("{} {client:?} {extras} {sent}", format.name);
                    let seat = refusing_field(format, "zz_map.a");
                    let router = router_of(format, extras, &seat);

                    let first = turn(&router, request(client, &sent), false).await;
                    let second = turn(&router, request(client, &sent), false).await;

                    assert!(first.served && second.served, "{name}");
                    assert_eq!(seat.sent_at("zz_map")[1..], [kept.clone(), kept], "{name}");
                    assert_eq!(first.learned(), [key("zz_map.a")], "{name}");
                    assert_eq!(first.lines(), line("zz_map.a", "removed", true), "{name}");
                    assert!(
                        new_losses(&router, format, client).await.is_empty(),
                        "{name}"
                    );
                }
            }
        }
    }

    /// A nested name learned from the config is not the client's: sent by a
    /// client to a target whose config does not set it, it goes out and its
    /// refusal is the client's error, as before it was learned.
    #[tokio::test]
    async fn a_clients_own_nested_field_stays_its_error_after_the_config_taught_the_name() {
        for format in OPEN {
            for taught in [false, true] {
                let name = format!("{} taught {taught}", format.name);
                let seat = refusing_field(format, "zz_map.a");
                let router = router_over(format.toml, "", "", None, &[&seat]);
                if taught {
                    crate::plant_acting_field_verdict_for_tests(
                        &router,
                        format.lane,
                        "zz_map.a",
                        1,
                    );
                }

                let done = turn(
                    &router,
                    request(format.client, &json!({"zz_map": {"a": 1}})),
                    false,
                )
                .await;

                assert!(!done.served, "{name}");
                assert_eq!(seat.sent_at("zz_map.a"), [Some(json!(1))], "{name}");
                assert!(
                    done.learned().is_empty() && done.lines().is_empty(),
                    "{name}"
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // A refused value
    // -----------------------------------------------------------------------

    /// What a refusal is about decides: the field is remembered, a value never
    /// is. Each format's two wordings, for its own client and another one.
    #[tokio::test]
    async fn a_refused_value_is_undone_on_each_request_and_never_remembered() {
        for format in [
            CHAT,
            CHAT_MANTLE,
            MESSAGES,
            INVOKE,
            RESPONSES,
            RESPONSES_MANTLE,
        ] {
            for client in CLIENTS {
                for value_alone in [true, false] {
                    let name = format!("{} {client:?} value {value_alone}", format.name);
                    let seat = Refusing::new(format, move |body| {
                        at(body, "service_tier").map(|_| {
                            if value_alone {
                                value_refused(format.egress, "service_tier")
                            } else {
                                field_refused(format.egress, "service_tier")
                            }
                        })
                    });
                    let router = router_of(format, "service_tier = \"SECRETVAL\"", &seat);

                    let first = turn(&router, request(client, &json!({})), false).await;
                    let second = turn(&router, request(client, &json!({})), false).await;

                    assert!(first.served && second.served, "{name}");
                    assert_eq!(seat.sent_at("service_tier")[1], None, "{name}");
                    let (calls, learned, action) = if value_alone {
                        (4, vec![], "undone_not_remembered")
                    } else {
                        (3, vec![key("service_tier")], "removed")
                    };
                    assert_eq!(seat.calls(), calls, "{name}");
                    assert_eq!(first.learned(), learned, "{name}");
                    assert_eq!(
                        first.lines(),
                        line("service_tier", action, !value_alone),
                        "{name}"
                    );
                    assert_eq!(second.lines(), [], "{name}: once");
                    let outcomes: Vec<_> = router
                        .wire_check_snapshot()
                        .findings
                        .iter()
                        .filter_map(|finding| finding.field_repair_outcome)
                        .collect();
                    let refusals = calls - 2;
                    assert_eq!(
                        outcomes,
                        vec![FieldRepairOutcome::Repaired; refusals],
                        "{name}"
                    );
                    assert!(
                        new_losses(&router, format, client).await.is_empty(),
                        "{name}"
                    );
                }
            }
        }
    }

    /// An undo puts the client's own value back.
    #[tokio::test]
    async fn an_undone_value_gives_way_to_the_clients() {
        for format in OPEN {
            let seat = Refusing::new(format, move |body| {
                (at(body, "zz_map.a") == Some(&json!(SECRET)))
                    .then(|| value_refused(format.egress, "zz_map.a"))
            });
            let router = router_of(format, "zz_map = { a = \"SECRETVAL\", b = 2 }", &seat);

            let done = turn(
                &router,
                request(format.client, &json!({"zz_map": {"a": "c"}})),
                false,
            )
            .await;

            assert!(done.served, "{}", format.name);
            assert_eq!(
                seat.sent_at("zz_map")[1],
                Some(json!({"a": "c", "b": 2})),
                "{}",
                format.name
            );
            assert_eq!(
                done.lines(),
                line("zz_map.a", "undone_not_remembered", false),
                "{}",
                format.name
            );
            assert!(
                new_losses(&router, format, format.client).await.is_empty(),
                "{}",
                format.name
            );
        }
    }

    /// The line for a refused value and the one for a refused field of the same
    /// setting are both written, whichever comes first.
    #[tokio::test]
    async fn a_remembered_and_an_unremembered_refusal_each_write_their_line() {
        for value_first in [true, false] {
            let seen = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&seen);
            let seat = Refusing::new(CHAT, move |body| {
                at(body, "zz_top")?;
                let is_first = count.fetch_add(1, Ordering::SeqCst) == 0;
                Some(if is_first == value_first {
                    value_refused(CHAT.egress, "zz_top")
                } else {
                    field_refused(CHAT.egress, "zz_top")
                })
            });
            let router = router_of(CHAT, "zz_top = \"SECRETVAL\"", &seat);

            let first = turn(&router, request(CHAT.client, &json!({})), false).await;
            assert!(
                router.learned_registry().expire_keyed(
                    CHAT.lane,
                    &key("zz_top"),
                    "openai-compat",
                    std::time::Instant::now(),
                ) != value_first
            );
            let second = turn(&router, request(CHAT.client, &json!({})), false).await;

            let value = line("zz_top", "undone_not_remembered", false);
            let field = line("zz_top", "removed", true);
            let expected = if value_first {
                (value, field)
            } else {
                (field, value)
            };
            assert_eq!((first.lines(), second.lines()), expected, "{value_first}");
        }
    }

    /// A key whose own name holds a dot reads like a nested one, so its refusal
    /// is undone and nothing is kept under the shared name.
    #[tokio::test]
    async fn a_key_with_a_dot_in_its_name_is_undone_and_not_remembered() {
        let seat = Refusing::new(CHAT, |body| {
            body.get("zz.a").map(|_| field_refused(CHAT.egress, "zz.a"))
        });
        let router = router_of(CHAT, "\"zz.a\" = \"SECRETVAL\"", &seat);

        for request_no in 1..=2 {
            let done = turn(&router, request(CHAT.client, &json!({})), false).await;
            assert!(done.served, "{request_no}");
            assert_eq!(seat.calls(), request_no * 2, "{request_no}");
            assert!(done.learned().is_empty(), "{request_no}");
        }
        assert!(seat.inner.bodies()[1].get("zz.a").is_none());
    }

    /// A key the capability strip owns is never kept under a field's name.
    #[tokio::test]
    async fn a_key_the_strip_owns_is_undone_and_not_remembered() {
        let seat = refusing_field(CHAT, "context_management");
        let router = router_of(CHAT, "context_management = \"SECRETVAL\"", &seat);

        let done = turn(&router, request(CHAT.client, &json!({})), false).await;

        assert!(done.served);
        assert!(done.learned().is_empty());
        assert_eq!(
            done.lines(),
            line("context_management", "undone_not_remembered", false)
        );
    }

    // -----------------------------------------------------------------------
    // Effort
    // -----------------------------------------------------------------------

    /// A refused effort level of the config is replaced by the nearest one and
    /// remembered, as a client's is, for every client format.
    #[tokio::test]
    async fn a_refused_effort_level_is_replaced_and_remembered() {
        for format in [MESSAGES, INVOKE] {
            for client in CLIENTS {
                let name = format!("{} {client:?}", format.name);
                let seat = Refusing::new(format, |body| {
                    (at(body, "output_config.effort") == Some(&json!("xhigh"))).then(|| {
                        anthropic_rejection(
                            "This model does not support effort level 'xhigh'. Supported levels: high, low, medium.",
                        )
                    })
                });
                let router = router_of(format, "output_config = { effort = \"xhigh\" }", &seat);

                let first = turn(&router, request(client, &json!({})), false).await;
                let second = turn(&router, request(client, &json!({})), false).await;

                assert!(first.served && second.served, "{name}");
                let sent = ["xhigh", "high", "high"].map(|level| Some(json!(level)));
                assert_eq!(seat.sent_at("output_config.effort"), sent, "{name}");
                assert_eq!(
                    first.learned(),
                    [key("output_config.effort.xhigh")],
                    "{name}"
                );
                assert_eq!(
                    first.lines(),
                    line("output_config.effort", "replaced", true),
                    "{name}"
                );
                assert_eq!(second.lines(), [], "{name}");
                assert_eq!(first.per_request_warnings(), 0, "{name}");
                assert_eq!(second.per_request_warnings(), 0, "{name}");
            }
        }
    }

    // -----------------------------------------------------------------------
    // parallel_tool_calls
    // -----------------------------------------------------------------------

    /// Whose request for one call is lost, at the repair and before sending:
    /// only a client's own, still standing on the wire.
    #[tokio::test]
    async fn only_a_clients_standing_request_for_one_call_counts_as_lost() {
        let rows = [
            (Some(true), Some(false), false),
            (Some(false), Some(false), true),
            (None, Some(false), true),
            (Some(false), Some(true), false),
            (Some(false), None, false),
            (Some(true), None, false),
        ];
        for format in PARALLEL_FORMATS {
            for client in CLIENTS {
                for (config, asked, lost) in rows {
                    if config.is_none() && client != format.client && format.name != CHAT.name {
                        continue;
                    }
                    let name = format!(
                        "{} {client:?} config {config:?} asked {asked:?}",
                        format.name
                    );
                    let refused = Arc::new(AtomicUsize::new(0));
                    let count = Arc::clone(&refused);
                    let seat = Refusing::new(format, move |body| {
                        at(body, PARALLEL)?;
                        (count.fetch_add(1, Ordering::SeqCst) == 0)
                            .then(|| field_refused(format.egress, PARALLEL))
                    });
                    let extras = config.map_or(String::new(), |v| format!("{PARALLEL} = {v}"));
                    let router = router_of(format, &extras, &seat);

                    let first = turn(&router, tool_request(client, asked), false).await;
                    let second = turn(&router, tool_request(client, asked), false).await;

                    assert!(first.served && second.served, "{name}");
                    let without = format.egress_is_responses().then_some(json!(true));
                    assert_eq!(
                        seat.sent_at(PARALLEL)[1..],
                        [without.clone(), without],
                        "{name}"
                    );
                    assert_eq!(first.learned(), [key(PARALLEL)], "{name}");
                    let counters = router.field_repair_counters();
                    assert_eq!(
                        (counters.repair_lossy, counters.preflight_lossy_drops),
                        (u64::from(lost), u64::from(lost)),
                        "{name}"
                    );
                    let expected = if config.is_some() {
                        line(PARALLEL, "removed", true)
                    } else {
                        vec![]
                    };
                    assert_eq!(first.lines(), expected, "{name}");
                    let warned = usize::from(asked.is_some());
                    assert_eq!(first.per_request_warnings(), warned, "{name}");
                    assert_eq!(second.per_request_warnings(), warned, "{name}");
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // The window, a restart, a forced setting, a local server, a chain
    // -----------------------------------------------------------------------

    /// After the window the setting is sent again; refused again, it is
    /// remembered again and left out of the requests after it.
    #[tokio::test]
    async fn after_the_window_a_setting_is_tried_once_and_remembered_again() {
        let cases = OPEN
            .map(|format| (format, "zz_top", "zz_top = 1"))
            .into_iter()
            .chain(OPEN.map(|format| (format, "zz_map.a", "zz_map = { a = 1 }")))
            .chain([true, false].map(|value| {
                let extras = if value {
                    "parallel_tool_calls = true"
                } else {
                    "parallel_tool_calls = false"
                };
                (CHAT, PARALLEL, extras)
            }));
        for (format, path, extras) in cases {
            let name = format!("{} {extras}", format.name);
            let seat = refusing_field(format, path);
            let router = router_of(format, extras, &seat);
            let req = || tool_request(format.client, None);
            assert!(turn(&router, req(), false).await.served, "{name}: premise");
            let kind = router.provider_kind_for_state_key(format.lane).to_string();
            assert!(
                router.learned_registry().expire_keyed(
                    format.lane,
                    &key(path),
                    &kind,
                    std::time::Instant::now(),
                ),
                "{name}: premise"
            );
            let before = seat.calls();

            let mut learned = Vec::new();
            for _ in 0..3 {
                let done = turn(&router, req(), false).await;
                assert!(done.served, "{name}");
                learned.push(done.learned().len());
            }

            let sent: Vec<bool> = seat.sent_at(path)[before..]
                .iter()
                .map(Option::is_some)
                .collect();
            assert_eq!(sent, [true, false, false, false], "{name}");
            assert_eq!(learned, [1, 0, 0], "{name}");
        }
    }

    /// A forced setting goes out on every request and each refusal of it is
    /// repaired.
    #[tokio::test]
    async fn a_forced_setting_is_always_sent_and_always_repaired() {
        for (path, extras) in [
            ("zz_top", "zz_top = 1"),
            ("zz_map.a", "zz_map = { a = 1 }"),
            (PARALLEL, "parallel_tool_calls = true"),
        ] {
            let seat = refusing_field(CHAT, path);
            let forced = format!(
                "\n[capability.overrides.p0]\nforce_supported = [\"{}\"]\n",
                key(path)
            );
            let extras = format!("payload_extras = {{ {extras} }}\n");
            let router = router_over(CHAT.toml, &forced, &extras, None, &[&seat]);

            for _ in 0..2 {
                assert!(
                    turn(&router, tool_request(CHAT.client, None), false)
                        .await
                        .served
                );
            }

            let sent: Vec<bool> = seat.sent_at(path).iter().map(Option::is_some).collect();
            assert_eq!(sent, [true, false, true, false], "{path}");
        }
    }

    /// A server on this machine repairs each refusal and remembers none.
    #[tokio::test]
    async fn a_local_server_repairs_and_remembers_nothing() {
        for (path, extras) in [
            ("zz_top", "zz_top = 1"),
            ("zz_map.a", "zz_map = { a = 1 }"),
            (PARALLEL, "parallel_tool_calls = true"),
        ] {
            let seat = refusing_field(CHAT, path);
            let extras = format!("payload_extras = {{ {extras} }}\n");
            let router = router_over(LOCAL_CHAT, "", &extras, None, &[&seat]);

            let first = turn(&router, tool_request(CHAT.client, None), false).await;
            let second = turn(&router, tool_request(CHAT.client, None), false).await;

            assert!(first.served && second.served, "{path}");
            assert_eq!(seat.calls(), 4, "{path}");
            assert!(
                first.learned().is_empty() && second.learned().is_empty(),
                "{path}"
            );
            assert_eq!(first.lines(), line(path, "removed", false), "{path}");
            assert_eq!(second.lines(), [], "{path}");
        }
    }

    /// A setting left out before sending never moves its target back.
    #[tokio::test]
    async fn a_remembered_setting_keeps_the_chain_in_order() {
        for (path, extras) in [
            ("zz_top", "zz_top = 1"),
            ("zz_map.a", "zz_map = { a = 1 }"),
            (PARALLEL, "parallel_tool_calls = true"),
        ] {
            let first = refusing_field(CHAT, path);
            let second = Refusing::new(CHAT, |_| None);
            let extras = format!("payload_extras = {{ {extras} }}\n");
            let router = router_over(CHAT.toml, "", &extras, None, &[&first, &second]);

            for _ in 0..3 {
                assert!(
                    turn(&router, tool_request(CHAT.client, None), false)
                        .await
                        .served
                );
            }

            assert_eq!((first.calls(), second.calls()), (4, 0), "{path}");
        }
    }

    /// The repair edits one attempt: a retry that fails teaches nothing, and
    /// the target after it is sent its own config's value.
    #[tokio::test]
    async fn a_failed_retry_teaches_nothing_and_the_next_target_gets_its_value() {
        let first = Refusing::new(CHAT, |body| {
            Some(
                at(body, "zz_top")
                    .map_or_else(unavailable, |_| field_refused(CHAT.egress, "zz_top")),
            )
        });
        let second = Refusing::new(CHAT, |_| None);
        let router = router_over(
            CHAT.toml,
            "",
            "payload_extras = { zz_top = 1 }\n",
            None,
            &[&first, &second],
        );

        let done = turn(&router, request(CHAT.client, &json!({})), false).await;

        assert!(done.served);
        assert_eq!(first.sent_at("zz_top"), [Some(json!(1)), None]);
        assert_eq!(second.sent_at("zz_top"), [Some(json!(1))]);
        assert!(done.learned().is_empty());
        assert_eq!(done.lines(), line("zz_top", "removed", false));
    }

    // -----------------------------------------------------------------------
    // Token counts, and an earlier repair
    // -----------------------------------------------------------------------

    /// A token count teaches what a request does: a refused field, never a
    /// refused value. The result-only count teaches nothing.
    #[tokio::test]
    async fn a_token_count_teaches_a_refused_field_and_no_refused_value() {
        for (value_alone, keeps_meta, learned) in
            [(false, true, 1), (true, true, 0), (false, false, 0)]
        {
            let name = format!("value {value_alone} meta {keeps_meta}");
            let seat = Refusing::new(MESSAGES, move |body| {
                at(body, "zz_top").map(|_| {
                    if value_alone {
                        value_refused(MESSAGES.egress, "zz_top")
                    } else {
                        field_refused(MESSAGES.egress, "zz_top")
                    }
                })
            });
            let router = router_of(MESSAGES, "zz_top = 1", &seat);
            let req = || request(MESSAGES.client, &json!({}));

            if keeps_meta {
                let (counted, events) =
                    routectl_testkit::with_capture(Box::pin(router.count_tokens_with_meta(req())))
                        .await;
                assert!(counted.result.is_ok(), "{name}");
                assert_eq!(verdicts(&counted.meta).len(), learned, "{name}");
                acknowledge_meta(&router, &counted.meta);
                let lines: Vec<_> = events
                    .iter()
                    .filter(|event| event.message == LINE)
                    .map(|event| event.field("learned").map(str::to_owned))
                    .collect();
                assert_eq!(lines, [Some((learned == 1).to_string())], "{name}");
            } else {
                assert!(router.count_tokens(req()).await.is_ok(), "{name}");
            }
            assert_eq!(seat.calls(), 2, "{name}: refused, then counted");
            assert!(turn(&router, req(), false).await.served, "{name}");

            let resent = seat.sent_at("zz_top")[2].is_some();
            assert_eq!(resent, learned == 0, "{name}: the next request");
        }
    }

    /// The refusal of a config value proves the repair made before it.
    #[tokio::test]
    async fn a_refused_config_value_proves_the_repair_before_it() {
        for value_alone in [false, true] {
            let seat = Refusing::new(CHAT, move |body| {
                if at(body, "zz_own").is_some() {
                    return Some(field_refused(CHAT.egress, "zz_own"));
                }
                at(body, "zz_top").map(|_| {
                    if value_alone {
                        value_refused(CHAT.egress, "zz_top")
                    } else {
                        field_refused(CHAT.egress, "zz_top")
                    }
                })
            });
            let router = router_of(CHAT, "zz_top = 1", &seat);

            let done = turn(&router, request(CHAT.client, &json!({"zz_own": 1})), false).await;

            assert!(done.served, "{value_alone}");
            assert_eq!(seat.calls(), 3, "{value_alone}");
            let mut learned = vec![key("zz_own")];
            learned.extend((!value_alone).then(|| key("zz_top")));
            assert_eq!(done.learned(), learned, "{value_alone}");
            assert_eq!(
                done.per_request_warnings(),
                1,
                "{value_alone}: the client's alone"
            );
        }
    }

    // -----------------------------------------------------------------------
    // A refusal that names its place only in `error.param`
    // -----------------------------------------------------------------------

    /// On Responses a refused value is named by `error.param` alone. The config's
    /// is undone to what the client set, for every client format, although the
    /// client's body and the one sent do not share their paths.
    #[tokio::test]
    async fn an_undo_puts_back_the_value_of_a_client_of_any_format() {
        for client in CLIENTS {
            let seat = Refusing::new(RESPONSES, |body| {
                (at(body, "service_tier") == Some(&json!(SECRET)))
                    .then(|| value_refused(RESPONSES.egress, "service_tier"))
            });
            let router = router_of(RESPONSES, "service_tier = \"SECRETVAL\"", &seat);

            let done = turn(
                &router,
                request(client, &json!({"service_tier": "c"})),
                false,
            )
            .await;

            assert!(done.served, "{client:?}");
            assert_eq!(
                seat.sent_at("service_tier"),
                [Some(json!(SECRET)), Some(json!("c"))],
                "{client:?}"
            );
            assert!(done.learned().is_empty(), "{client:?}");
        }
    }

    /// A client of another format may use the setting's name for something routectl
    /// reads into a field of its own; the config's value is undone all the same.
    #[tokio::test]
    async fn an_undo_does_not_read_another_formats_body_for_the_setting() {
        let seat = Refusing::new(CHAT, |body| {
            at(body, "thinking").map(|_| value_refused(CHAT.egress, "thinking"))
        });
        let router = router_of(CHAT, "thinking = \"SECRETVAL\"", &seat);
        let own = json!({"thinking": {"type": "disabled"}});
        let mut req = request(From::AnthropicIngress, &own);
        req.provider_extras = None;

        let done = turn(&router, req, false).await;

        assert!(done.served);
        assert_eq!(seat.sent_at("thinking"), [Some(json!(SECRET)), None]);
        assert_eq!(
            done.lines(),
            line("thinking", "undone_not_remembered", false)
        );
    }

    /// The same refusal of a client's own value stays its error after one call,
    /// counted as one the parser did not locate.
    #[tokio::test]
    async fn a_clients_own_refused_value_on_responses_stays_its_error() {
        for extras in ["", "zz_top = 1"] {
            let seat = Refusing::new(RESPONSES, |body| {
                at(body, "service_tier").map(|_| value_refused(RESPONSES.egress, "service_tier"))
            });
            let router = router_of(RESPONSES, extras, &seat);

            let own = json!({"service_tier": "c"});
            let done = turn(&router, request(RESPONSES.client, &own), false).await;

            assert!(!done.served, "{extras}");
            assert_eq!(seat.calls(), 1, "{extras}");
            assert!(
                done.learned().is_empty() && done.lines().is_empty(),
                "{extras}"
            );
            let counters = router.field_repair_counters();
            assert_eq!(
                (counters.field_named_no_row, counters.repair_attempted),
                (0, 0),
                "{extras}"
            );
        }
    }

    /// The refusing code beside words of the provider's own: Chat reads a refused
    /// field and learns it; Responses reads only its exact sentence, so there the
    /// value is undone and nothing is learned.
    #[tokio::test]
    async fn the_code_alone_teaches_on_chat_and_only_undoes_on_responses() {
        for (format, learned) in [(CHAT, 1), (RESPONSES, 0)] {
            let seat = Refusing::new(format, |body| {
                at(body, "service_tier")
                    .map(|_| openai_error("Not here.", "service_tier", "unsupported_parameter"))
            });
            let router = router_of(format, "service_tier = \"SECRETVAL\"", &seat);

            let done = turn(&router, request(format.client, &json!({})), false).await;

            assert!(done.served, "{}", format.name);
            assert_eq!(seat.calls(), 2, "{}", format.name);
            assert_eq!(done.learned().len(), learned, "{}", format.name);
        }
    }

    // -----------------------------------------------------------------------
    // What the line may say, and what outlives the config
    // -----------------------------------------------------------------------

    /// `learned` speaks of the request that wrote the line: one beside a request
    /// that holds the claim learned nothing itself, and neither did the second
    /// refusal of a forced setting.
    #[tokio::test]
    async fn the_line_says_only_what_its_own_request_learned() {
        let seat = refusing_field(CHAT, "zz_top");
        let router = router_of(CHAT, "zz_top = 1", &seat);
        let claim = crate::field_verdict::FieldVerdictKey::new(
            &crate::state_key::StateKey::parse(CHAT.lane).expect("a lane"),
            "zz_top",
            "openai-compat",
        )
        .expect("a key");
        let sibling = router
            .field_verdicts()
            .admit_provisional(
                &claim,
                "https://example.test/v1",
                router.registry_generation(),
                std::time::Instant::now(),
            )
            .admitted()
            .expect("the first claim");

        let beside = turn(&router, request(CHAT.client, &json!({})), false).await;
        drop(sibling);
        let after = turn(&router, request(CHAT.client, &json!({})), false).await;

        assert!(beside.served && after.served);
        assert_eq!(beside.lines(), line("zz_top", "removed", false));
        assert_eq!(after.lines(), line("zz_top", "removed", true));

        let seat = refusing_field(CHAT, "zz_top");
        let forced = format!(
            "\n[capability.overrides.p0]\nforce_supported = [\"{}\"]\n",
            key("zz_top")
        );
        let extras = "payload_extras = { zz_top = 1 }\n";
        let router = router_over(CHAT.toml, &forced, extras, None, &[&seat]);
        let first = turn(&router, request(CHAT.client, &json!({})), false).await;
        let second = turn(&router, request(CHAT.client, &json!({})), false).await;
        assert_eq!(first.lines(), line("zz_top", "removed", true));
        assert_eq!(second.lines(), line("zz_top", "removed", false));
    }

    /// A stored nested name means a removal only while the config sets it. After
    /// that it neither moves a client's request to another target nor shows as
    /// something routectl acts on.
    #[tokio::test]
    async fn a_nested_name_the_config_dropped_moves_no_request() {
        let setting = json!({"zz_map": {"a": 1}});
        for (extras, model, class) in [
            (
                "payload_extras = { zz_map = { a = 1 } }\n",
                None,
                Some("envelope"),
            ),
            ("", Some(UNPROFILED_MODEL), Some("envelope")),
            ("", Some("another-model"), None),
            ("", None, None),
        ] {
            let first = Refusing::new(CHAT, |_| None);
            let second = Refusing::new(CHAT, |_| None);
            let models = model.map_or(String::new(), |upstream| {
                format!(
                    "\n[models.m0]\nprovider = \"p0\"\nupstream = \"{upstream}\"\n\
                     payload_extras = {{ zz_map = {{ a = 1 }} }}\n"
                )
            });
            let on_model = (model == Some(UNPROFILED_MODEL)).then(|| setting.clone());
            let router = router_over(CHAT.toml, &models, extras, on_model, &[&first, &second]);
            crate::plant_acting_field_verdict_for_tests(&router, CHAT.lane, "zz_map.a", 1);

            let own = json!({"zz_map": {"a": 2}});
            let done = turn(&router, request(CHAT.client, &own), false).await;

            assert!(done.served, "{extras} {model:?}");
            assert_eq!(
                (first.calls(), second.calls()),
                (1, 0),
                "{extras} {model:?}"
            );
            let sent = class.is_none().then(|| json!(2));
            assert_eq!(first.sent_at("zz_map.a"), [sent], "{extras} {model:?}");
            let rows = router.field_verdict_status();
            assert_eq!(rows[0].transform_class, class, "{extras} {model:?}");
            assert_eq!(
                rows[0].blocked_reason.is_none(),
                class.is_some(),
                "{extras} {model:?}"
            );
        }
    }

    /// Replacing a level changes the request at hand, never the config: forced,
    /// the config's level goes out again on the next request.
    #[tokio::test]
    async fn a_replaced_effort_leaves_the_configs_own_level() {
        for client in CLIENTS {
            let seat = Refusing::new(MESSAGES, |body| {
                (at(body, "output_config.effort") == Some(&json!("xhigh"))).then(xhigh_refused)
            });
            let forced = format!(
                "\n[capability.overrides.p0]\nforce_supported = [\"{}\"]\n",
                key("output_config.effort.xhigh")
            );
            let extras = "payload_extras = { output_config = { effort = \"xhigh\" } }\n";
            let router = router_over(MESSAGES.toml, &forced, extras, None, &[&seat]);

            for _ in 0..2 {
                assert!(
                    turn(&router, request(client, &json!({})), false)
                        .await
                        .served
                );
            }

            let sent = ["xhigh", "high", "xhigh", "high"].map(|level| Some(json!(level)));
            assert_eq!(seat.sent_at("output_config.effort"), sent, "{client:?}");
        }
    }

    /// Responses always sends `parallel_tool_calls`, so a provider that refuses
    /// the field itself gets it again after a removal, whoever set it.
    #[tokio::test]
    async fn responses_sends_the_parallel_default_again_whoever_set_the_value() {
        for (config, own) in [
            ("", Some(true)),
            ("parallel_tool_calls = true", None),
            ("parallel_tool_calls = true", Some(false)),
        ] {
            let seat = refusing_field(RESPONSES, PARALLEL);
            let router = router_of(RESPONSES, config, &seat);

            let done = turn(&router, tool_request(RESPONSES.client, own), false).await;

            assert!(!done.served, "{config}");
            assert_eq!(
                seat.sent_at(PARALLEL),
                vec![Some(json!(true)); 2],
                "{config} {own:?}"
            );
            assert!(done.learned().is_empty(), "{config} {own:?}");
        }
    }

    /// The config's value over the client's is named at DEBUG by the merge, once
    /// per request, whatever becomes of the field afterwards.
    #[tokio::test]
    async fn the_replacement_of_a_clients_choice_stays_visible() {
        let seat = Refusing::new(CHAT, {
            let calls = AtomicUsize::new(0);
            move |body| {
                at(body, PARALLEL)?;
                (calls.fetch_add(1, Ordering::SeqCst) > 0)
                    .then(|| field_refused(CHAT.egress, PARALLEL))
            }
        });
        let router = router_of(CHAT, "parallel_tool_calls = true", &seat);
        for (state, calls) in [("served at once", 1), ("repaired", 3), ("left out", 4)] {
            let done = turn(&router, tool_request(CHAT.client, Some(false)), false).await;

            assert!(done.served, "{state}");
            assert_eq!(seat.calls(), calls, "{state}: premise");
            let named = done
                .events
                .iter()
                .filter(|event| event.message == "payload_extras: leaf collision; provider wins")
                .filter(|event| event.field("key") == Some(PARALLEL))
                .filter(|event| event.level == tracing::Level::DEBUG)
                .count();
            assert_eq!(named, 1, "{state}");
        }
    }

    /// The refusal of a config value never costs the client its web search,
    /// though the words are ones nothing recognizes.
    #[tokio::test]
    async fn a_refused_config_value_leaves_an_offered_search_in_place() {
        let seat = Refusing::new(RESPONSES, |body| {
            at(body, "service_tier").map(|_| value_refused(RESPONSES.egress, "service_tier"))
        });
        let router = router_of(RESPONSES, "service_tier = \"SECRETVAL\"", &seat);
        let mut req = tool_request(RESPONSES.client, None);
        req.tool_choice = None;
        req.tools
            .as_mut()
            .expect("tools")
            .push(routectl_core::ToolDef::Other(json!({"type": "web_search"})));

        let done = turn(&router, req, false).await;

        assert!(done.served);
        let tools: Vec<_> = seat
            .inner
            .bodies()
            .iter()
            .map(|body| body["tools"].as_array().map(Vec::len))
            .collect();
        assert_eq!(tools, [Some(2), Some(2)]);
        assert_eq!(seat.sent_at("service_tier")[1], None);
    }

    /// A name that fits two settings is laid to neither.
    #[tokio::test]
    async fn a_refusal_that_fits_two_settings_changes_neither() {
        let seat = Refusing::new(CHAT, |_| Some(field_refused(CHAT.egress, "zz.a")));
        let router = router_of(CHAT, "\"zz.a\" = 1, zz = { a = 2 }", &seat);

        let done = turn(&router, request(CHAT.client, &json!({})), false).await;

        assert!(!done.served);
        assert_eq!(seat.calls(), 1);
        assert!(done.lines().is_empty());
    }

    /// An error that is not about the request's fields undoes nothing, whatever
    /// `error.param` says.
    #[tokio::test]
    async fn an_error_of_another_kind_undoes_no_config_value() {
        for (code, calls) in [("context_length_exceeded", 1), ("invalid_value", 2)] {
            let seat = Refusing::new(RESPONSES, move |body| {
                at(body, "service_tier").map(|_| openai_error("No.", "service_tier", code))
            });
            let router = router_of(RESPONSES, "service_tier = \"SECRETVAL\"", &seat);

            turn(&router, request(RESPONSES.client, &json!({})), false).await;

            assert_eq!(seat.calls(), calls, "{code}");
        }
    }

    /// A setting that already lost a member is still the config's when the rest
    /// of it is refused.
    #[tokio::test]
    async fn what_is_left_of_a_setting_is_still_the_configs() {
        let seat = Refusing::new(CHAT, |body| {
            let name = ["zz_map.a", "zz_map"]
                .into_iter()
                .find(|name| at(body, name).is_some())?;
            Some(field_refused(CHAT.egress, name))
        });
        let router = router_of(CHAT, "zz_map = { a = 1, b = 2 }", &seat);

        let done = turn(&router, request(CHAT.client, &json!({})), false).await;

        assert!(done.served);
        assert_eq!(
            seat.sent_at("zz_map"),
            [Some(json!({"a": 1, "b": 2})), Some(json!({"b": 2})), None]
        );
        assert_eq!(done.learned(), [key("zz_map.a"), key("zz_map")]);
    }

    /// A canonical field never goes out from `payload_extras`, so the refusal of
    /// the client's own is no refusal of the config's, equal values or not.
    #[tokio::test]
    async fn a_field_the_config_cannot_set_stays_the_clients() {
        let seat = refusing_field(CHAT, "seed");
        let router = router_of(CHAT, "seed = 7", &seat);
        let mut req = request(CHAT.client, &json!({}));
        req.seed = Some(7);

        let done = turn(&router, req, false).await;

        assert!(!done.served);
        assert_eq!(seat.sent_at("seed"), [Some(json!(7))]);
        assert!(done.lines().is_empty());
    }

    /// A field a client of another format sent never reaches this one's body, so
    /// a learned refusal of it changes nothing there and reports nothing.
    #[tokio::test]
    async fn a_learned_refusal_reads_only_what_the_request_sends() {
        for client in CLIENTS {
            let seat = Refusing::new(CHAT, |_| None);
            let router = router_of(CHAT, "zz_top = 1", &seat);
            crate::plant_acting_field_verdict_for_tests(&router, CHAT.lane, "zz_own", 1);

            let done = turn(&router, request(client, &json!({"zz_own": 2})), false).await;

            assert!(done.served, "{client:?}");
            assert_eq!(seat.sent_at("zz_own"), [None], "{client:?}");
            let changed = usize::from(client == CHAT.client);
            assert_eq!(done.per_request_warnings(), changed, "{client:?}");
        }
    }

    /// A removal is declared to the wire check only where the client's body and
    /// the one sent share their paths, at the repair and before sending.
    #[tokio::test]
    async fn a_removal_is_declared_only_for_a_client_of_the_format() {
        for client in CLIENTS {
            let seat = refusing_field(CHAT, "zz_top");
            let router = router_of(CHAT, "zz_top = 1", &seat);

            for _ in 0..2 {
                let done = turn(&router, request(client, &json!({})), false).await;
                assert!(done.served, "{client:?}");
            }

            let shares_paths = client == CHAT.client;
            assert_eq!(
                *seat.declared.lock(),
                [false, shares_paths, shares_paths],
                "{client:?}"
            );
        }
    }

    /// A client of another format states its effort in a form of its own; where
    /// the config set the level too, the change is reported on each request.
    #[tokio::test]
    async fn a_replaced_level_over_a_clients_own_is_reported_each_time() {
        let seat = Refusing::new(MESSAGES, |body| {
            (at(body, "output_config.effort") == Some(&json!("xhigh"))).then(xhigh_refused)
        });
        let router = router_of(MESSAGES, "output_config = { effort = \"xhigh\" }", &seat);

        for request_no in 1..=2 {
            let mut req = request(From::OpenaiIngress, &json!({}));
            req.reasoning = Some(ReasoningConfig {
                effort: Some("low".into()),
                ..Default::default()
            });
            let done = turn(&router, req, false).await;

            assert!(done.served, "{request_no}");
            assert_eq!(done.per_request_warnings(), 1, "{request_no}");
        }
        let sent = ["xhigh", "high", "high"].map(|level| Some(json!(level)));
        assert_eq!(seat.sent_at("output_config.effort"), sent);
    }

    /// Converse leaves the config's `output_config` out, so a level refused there
    /// is the client's, though the config names the same one.
    #[tokio::test]
    async fn a_level_the_body_does_not_take_from_the_config_is_the_clients() {
        let converse = Format {
            name: "converse",
            toml: CONVERSE_TOML,
            egress: Egress::BedrockConverse,
            client: From::AnthropicIngress,
            lane: "p0#us.anthropic.zz-effort",
        };
        const EFFORT: &str = "additionalModelRequestFields.output_config.effort";
        let seat = Refusing::new(converse, |body| {
            (at(body, EFFORT) == Some(&json!("xhigh"))).then(|| {
                let message = "This model does not support effort level 'xhigh'. Supported levels: high, low, medium.";
                Error::upstream("chain-seat", 400, json!({"message": message}).to_string())
            })
        });
        let router = router_of(converse, "output_config = { effort = \"xhigh\" }", &seat);
        let mut req = request(From::OpenaiIngress, &json!({}));
        req.reasoning = Some(ReasoningConfig {
            effort: Some("xhigh".into()),
            ..Default::default()
        });

        for request_no in 1..=2 {
            let done = turn(&router, req.clone(), false).await;

            assert!(done.served, "{request_no}");
            assert_eq!(done.lines(), [], "{request_no}");
            assert_eq!(done.per_request_warnings(), 1, "{request_no}");
        }
        let sent = ["xhigh", "high", "high"].map(|level| Some(json!(level)));
        assert_eq!(seat.sent_at(EFFORT), sent);
    }

    /// Converse carries the setting in a bag of its own, which this reading does
    /// not enter: the refusal is the client's error, as a client's own field is.
    #[tokio::test]
    async fn a_refused_config_field_on_converse_stays_an_error() {
        let converse = Format {
            name: "converse",
            toml: CONVERSE_TOML,
            egress: Egress::BedrockConverse,
            client: From::AnthropicIngress,
            lane: "p0#us.anthropic.zz-effort",
        };
        let seat = Refusing::new(converse, |body| {
            at(body, "additionalModelRequestFields.zz_top").map(|_| {
                Error::upstream(
                    "chain-seat",
                    400,
                    json!({"message": "zz_top: Extra inputs are not permitted"}).to_string(),
                )
            })
        });
        let router = router_of(converse, "zz_top = 1", &seat);

        let done = turn(&router, request(converse.client, &json!({})), false).await;

        assert!(!done.served);
        assert_eq!(seat.calls(), 1);
        assert!(done.learned().is_empty() && done.lines().is_empty());
    }
}
