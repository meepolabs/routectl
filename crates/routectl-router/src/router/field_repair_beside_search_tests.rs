// A refused output limit and a refused web search in one request: each is
// repaired on the same target from one shared allowance, the limit is learned
// once the upstream accepts it or refuses another carried field, and the
// search only once a request without it is served.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

mod beside_search {
    use super::*;

    use crate::wire_check_state::FieldRepairOutcome;
    use routectl_core::ToolDef;
    use routectl_core::capability::{RECHECK_REFUSED, WEB_SEARCH};
    use routectl_core::wire_check::{IngressDialect, IngressWire};

    const LANE: &str = "p0#upstream";
    const CLIENT: u32 = 100_000;
    const LEARNED: u32 = 32_000;
    const LOWER: u32 = 16_000;
    const BUDGET_MINIMUM: u32 = 1_024;
    const LOW_BUDGET: u32 = 200;
    const OTHER_ENDPOINT: &str = "format = \"anthropic-messages\"\n\
        base_url = \"https://other.example.test\"\n\
        credential = \"literal:k\"\nauth = \"x-api-key\"\n";
    #[cfg(feature = "bedrock")]
    const INVOKE: &str = "format = \"bedrock-invoke\"\n\
        cloud = { name = \"aws\", region = \"us-east-1\" }\n\
        credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";

    // -------------------------------------------------------------------
    // The upstream
    // -------------------------------------------------------------------

    /// A lane and one way its upstream words the refusal of a search tool.
    #[derive(Clone, Copy, Debug)]
    enum Form {
        MessagesProse,
        #[cfg(feature = "bedrock")]
        InvokeTemplate,
        #[cfg(feature = "bedrock")]
        InvokeProse,
        /// The one form that names a path, by a template that only suggests
        /// the field.
        #[cfg(feature = "bedrock")]
        InvokeIndexed,
    }

    const FORMS: &[Form] = &[
        Form::MessagesProse,
        #[cfg(feature = "bedrock")]
        Form::InvokeTemplate,
        #[cfg(feature = "bedrock")]
        Form::InvokeProse,
        #[cfg(feature = "bedrock")]
        Form::InvokeIndexed,
    ];

    impl Form {
        const fn toml(self) -> &'static str {
            match self {
                Self::MessagesProse => ANTHROPIC_API_TOML,
                #[cfg(feature = "bedrock")]
                Self::InvokeTemplate | Self::InvokeProse | Self::InvokeIndexed => INVOKE,
            }
        }

        /// A 400 saying `message`, in the lane's envelope.
        fn refusal(self, message: &str) -> Error {
            match self {
                Self::MessagesProse => anthropic_rejection(message),
                #[cfg(feature = "bedrock")]
                Self::InvokeTemplate | Self::InvokeProse | Self::InvokeIndexed => {
                    Error::upstream_full(
                        "chain-seat",
                        400,
                        json!({ "message": message }).to_string(),
                        None,
                        Some("ValidationException".to_string()),
                        None,
                    )
                }
            }
        }

        const fn search_message(self) -> &'static str {
            const PROSE: &str = "'upstream' does not support tool types: web_search_20250305. \
                Did you mean one of bash_20250124, custom?";
            match self {
                Self::MessagesProse => PROSE,
                #[cfg(feature = "bedrock")]
                Self::InvokeProse => PROSE,
                #[cfg(feature = "bedrock")]
                Self::InvokeTemplate => {
                    "tool type 'web_search_20250305' is not supported for this model"
                }
                #[cfg(feature = "bedrock")]
                Self::InvokeIndexed => {
                    "tools.1: Input tag 'web_search_20250305' found using 'type' does not match \
                     any of the expected tags: 'bash_20250124', 'custom'"
                }
            }
        }

        /// Where the wire check says the search refusal points.
        const fn search_path(self) -> &'static str {
            match self {
                Self::MessagesProse => "",
                #[cfg(feature = "bedrock")]
                Self::InvokeTemplate | Self::InvokeProse => "",
                #[cfg(feature = "bedrock")]
                Self::InvokeIndexed => "/tools/1",
            }
        }
    }

    fn limit_message(sent: u32, limit: u32) -> String {
        format!(
            "max_tokens: {sent} > {limit}, which is the maximum allowed number of output tokens \
             for claude-haiku-5-5"
        )
    }

    /// What answers a body whose limit and tools the model takes.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum End {
        Serve,
        Unavailable,
        /// Refuses the stop sequences, a field every body here carries.
        OtherField,
        /// Refuses a search the body no longer carries.
        SearchAgain,
        /// Repeats a refusal of the limit the client sent first.
        FirstLimitAgain,
        /// Refuses the temperature, then a limit above [`LOWER`], then is down.
        TemperatureThenLower,
    }

    /// A model that refuses a limit by naming the first of `limits` below it,
    /// and a search once the limit sent is `search_at` or less.
    #[derive(Clone, Copy, Debug)]
    struct Model {
        limits: &'static [u32],
        search_at: u32,
        end: End,
    }

    const SEARCH_FIRST: u32 = u32::MAX;
    const TAKES_SEARCH: u32 = 0;
    const SERVES: Model = Model {
        limits: &[],
        search_at: TAKES_SEARCH,
        end: End::Serve,
    };

    impl Model {
        fn answer(&self, form: Form, body: &serde_json::Value) -> Option<Error> {
            let sent = limit_of(body);
            if carries_search(body) && sent <= self.search_at {
                return Some(form.refusal(form.search_message()));
            }
            if let Some(limit) = self.limits.iter().find(|limit| **limit < sent) {
                return Some(form.refusal(&limit_message(sent, *limit)));
            }
            match self.end {
                End::Serve => None,
                End::Unavailable => Some(unavailable()),
                End::OtherField => {
                    Some(form.refusal("stop_sequences: Extra inputs are not permitted"))
                }
                End::SearchAgain => Some(form.refusal(form.search_message())),
                End::FirstLimitAgain => Some(form.refusal(&limit_message(CLIENT, self.limits[0]))),
                End::TemperatureThenLower if body.get("temperature").is_some() => {
                    Some(form.refusal("temperature: Extra inputs are not permitted"))
                }
                End::TemperatureThenLower if sent > LOWER => {
                    Some(form.refusal(&limit_message(sent, LOWER)))
                }
                End::TemperatureThenLower => Some(unavailable()),
            }
        }
    }

    fn limit_of(body: &serde_json::Value) -> u32 {
        u32::try_from(sent_max_tokens(body).expect("a limit")).expect("u32")
    }

    fn carries_search(body: &serde_json::Value) -> bool {
        body["tools"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .any(|tool| tool["type"] == "web_search_20250305")
        })
    }

    /// The names of the tools the last body of `seat` carried.
    fn last_tools(seat: &Seat) -> Vec<String> {
        let body = seat.chain.bodies().pop().expect("a body");
        let tools = body["tools"].as_array().cloned().unwrap_or_default();
        let name = |tool: &serde_json::Value| tool["name"].as_str().expect("a name").to_string();
        tools.iter().map(name).collect()
    }

    /// When a streamed refusal arrives.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Arrives {
        InsteadOfAStream,
        AfterTheRole,
        AfterContent,
    }

    /// A seat over the real Anthropic body assembly that answers as a [`Model`].
    struct Seat {
        form: Form,
        chain: Arc<ChainSeat>,
        model: Mutex<Model>,
        arrives: Arrives,
    }

    impl Seat {
        fn new(form: Form, model: Model) -> Arc<Self> {
            Self::with(form, model, true, Arrives::InsteadOfAStream)
        }

        /// A seat that hands the wire check no body unless `recorded`.
        fn with(form: Form, model: Model, recorded: bool, arrives: Arrives) -> Arc<Self> {
            let deposits = if recorded { usize::MAX } else { 0 };
            Arc::new(Self {
                form,
                chain: ChainSeat::depositing(Egress::Anthropic, |_, _| None, deposits),
                model: Mutex::new(model),
                arrives,
            })
        }

        fn becomes(&self, model: Model) {
            *self.model.lock() = model;
        }

        /// The limit of every body since the last call, and whether it carried
        /// the search.
        fn sent(&self) -> Vec<(u32, bool)> {
            let bodies = std::mem::take(&mut *self.chain.bodies.lock());
            bodies
                .iter()
                .map(|body| (limit_of(body), carries_search(body)))
                .collect()
        }

        fn refuses(&self, req: &ChatRequest) -> Result<Option<Error>> {
            self.chain.answer(req)?;
            let body = self.chain.bodies().pop().expect("the body just sent");
            Ok(self.model.lock().answer(self.form, &body))
        }
    }

    fn role_chunk() -> ChatChunk {
        let mut chunk = content_chunk();
        chunk.choices[0].delta = ChunkDelta {
            role: Some(Role::Assistant),
            ..Default::default()
        };
        chunk
    }

    #[async_trait::async_trait]
    impl Provider for Seat {
        fn id(&self) -> &'static str {
            "chain-seat"
        }
        fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
            Ok(json!({}))
        }
        fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
            Err(Error::normalize_response("chain-seat", "unused"))
        }
        async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
            self.refuses(&req)?.map_or(Ok(success_response()), Err)
        }
        async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
            let frames = match (self.refuses(&req)?, self.arrives) {
                (None, _) => vec![Ok(role_chunk()), Ok(content_chunk())],
                (Some(err), Arrives::InsteadOfAStream) => return Err(err),
                (Some(err), Arrives::AfterTheRole) => vec![Ok(role_chunk()), Err(err)],
                (Some(err), Arrives::AfterContent) => vec![Ok(content_chunk()), Err(err)],
            };
            Ok(stream::iter(frames).boxed())
        }
    }

    // -------------------------------------------------------------------
    // Requests and routers
    // -------------------------------------------------------------------

    fn router_of(seats: &[(&str, &Arc<Seat>)]) -> Router {
        let placeholders: Vec<_> = seats
            .iter()
            .map(|(toml, seat)| (*toml, &seat.chain))
            .collect();
        let mut router = chain_router(&placeholders, ONE_ATTEMPT);
        router.install_resolved_models(
            seats
                .iter()
                .enumerate()
                .map(|(idx, (_, seat))| {
                    let provider = Arc::clone(*seat) as Arc<dyn Provider>;
                    let nickname = format!("m{idx}");
                    let entry = format!("p{idx}");
                    let model = ResolvedModel::new(nickname.clone(), entry, provider, "upstream");
                    (nickname, Arc::new(model))
                })
                .collect(),
        );
        router
    }

    fn search_tool() -> serde_json::Value {
        json!({"type": "web_search_20250305", "name": "web_search"})
    }

    /// A Messages client's turn at [`CLIENT`] tokens with a stop sequence and
    /// a function tool, and a web search beside it when `search`.
    fn turn(search: bool) -> ChatRequest {
        let shell = json!({"name": "shell", "input_schema": {"type": "object"}});
        let mut req = anthropic_req(CLIENT, true);
        req.reasoning = None;
        req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
        req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::SentNone;
        let mut client = json!({
            "model": ALIAS,
            "max_tokens": CLIENT,
            "messages": [{"role": "user", "content": "hello"}],
            "stop_sequences": [STOP],
            "tools": [shell],
        });
        let mut tools = vec![ToolDef::Custom(
            serde_json::from_value(shell).expect("a custom tool"),
        )];
        if search {
            tools.push(ToolDef::Other(search_tool()));
            client["tools"]
                .as_array_mut()
                .expect("tools")
                .push(search_tool());
        }
        req.tools = Some(tools);
        req.routectl_internal.ingress_wire = Some(IngressWire {
            dialect: IngressDialect::Anthropic,
            client_version: None,
            bytes: serde_json::to_vec(&client).expect("serialize").into(),
        });
        req
    }

    /// `req` with the member `name` set in the client's body.
    fn stating(mut req: ChatRequest, name: &str, value: serde_json::Value) -> ChatRequest {
        let wire = req.routectl_internal.ingress_wire.as_mut().expect("bytes");
        let mut client: serde_json::Value =
            serde_json::from_slice(&wire.bytes).expect("the client body");
        client[name] = value;
        wire.bytes = serde_json::to_vec(&client).expect("serialize").into();
        req
    }

    /// Send `req` whole, or streamed and read to its end.
    async fn send(
        router: &Router,
        streamed: bool,
        req: ChatRequest,
    ) -> (Result<()>, crate::router::DispatchMeta) {
        if !streamed {
            let done = router
                .complete_with_options(req, RouterOptions::new())
                .await;
            return (done.result.map(|_| ()), done.meta);
        }
        let opened = router.stream_with_options(req, RouterOptions::new()).await;
        let served = match opened.result {
            Ok(frames) => {
                let frames: Vec<Result<ChatChunk>> = frames.collect().await;
                frames.into_iter().collect::<Result<Vec<_>>>().map(|_| ())
            }
            Err(err) => Err(err),
        };
        (served, opened.meta)
    }

    const WALKS: [bool; 2] = [false, true];

    // -------------------------------------------------------------------
    // What was learned
    // -------------------------------------------------------------------

    /// The capabilities `meta` learned, by key.
    fn learned(meta: &crate::router::DispatchMeta) -> Vec<(String, Option<VerdictValue>)> {
        let mut learned = verdicts(meta);
        learned.sort_by(|a, b| a.0.cmp(&b.0));
        learned
    }

    fn limit_lesson(limit: u32) -> (String, Option<VerdictValue>) {
        (key(MAX_TOKENS_PATH), Some(VerdictValue::Ceiling(limit)))
    }

    fn search_lesson() -> (String, Option<VerdictValue>) {
        (WEB_SEARCH.to_string(), None)
    }

    /// Acknowledge the durable write of every field verdict `meta` learned.
    fn acknowledge(router: &Router, meta: &crate::router::DispatchMeta) {
        for event in &meta.learned_capabilities {
            if !crate::field_capability::capability_key_is_field_verdict(&event.capability_key) {
                continue;
            }
            assert!(
                router.acknowledge_durable_field_confirmation(
                    &event.state_key,
                    &event.capability_key,
                    &event.provider_kind,
                    event.persistence_generation,
                    event.incarnation,
                    event.observations,
                ),
                "premise: the write of {} acknowledges",
                event.capability_key,
            );
        }
    }

    /// Teach the lane of `seat` the limit [`LEARNED`], with a turn that has no
    /// search.
    async fn teach_limit(router: &Router, seat: &Seat) -> crate::router::CapabilityLearnEvent {
        seat.becomes(Model {
            limits: &[LEARNED],
            ..SERVES
        });
        let (served, meta) = send(router, false, turn(false)).await;
        assert!(served.is_ok(), "premise: {served:?}");
        assert_eq!(learned(&meta), [limit_lesson(LEARNED)], "premise");
        acknowledge(router, &meta);
        assert_eq!(seat.sent(), [(CLIENT, false), (LEARNED, false)], "premise");
        meta.learned_capabilities[0].clone()
    }

    /// The limit and search the next turn goes out with, to a model that
    /// takes everything.
    async fn next_turn(router: &Router, seat: &Seat) -> Vec<(u32, bool)> {
        seat.becomes(SERVES);
        let (served, _) = send(router, false, turn(true)).await;
        assert!(served.is_ok(), "premise: {served:?}");
        seat.sent()
    }

    #[derive(Clone, Copy, Debug)]
    enum Order {
        LimitThenSearch,
        SearchThenLimit,
    }

    const ORDERS: [Order; 2] = [Order::LimitThenSearch, Order::SearchThenLimit];

    impl Order {
        /// A model with the limit [`LOWER`] and no search, refusing in this
        /// order.
        const fn model(self, end: End) -> Model {
            Model {
                limits: &[LOWER],
                search_at: match self {
                    Self::LimitThenSearch => LOWER,
                    Self::SearchThenLimit => SEARCH_FIRST,
                },
                end,
            }
        }

        const fn sent_from(self, first: u32) -> [(u32, bool); 3] {
            let between = match self {
                Self::LimitThenSearch => (LOWER, true),
                Self::SearchThenLimit => (first, false),
            };
            [(first, true), between, (LOWER, false)]
        }
    }

    /// Two refusals, two repairs, then the end of the row. A served request
    /// teaches both. A refusal of another field the sent body is known to
    /// carry teaches the limit alone; without a record of the body nothing is
    /// known of it, and it teaches nothing. Any other failure teaches nothing
    /// and leaves the limit learned before.
    #[tokio::test]
    async fn a_limit_and_a_search_repaired_in_one_request_are_each_learned_once_proven() {
        for &form in FORMS {
            for recorded in [true, false] {
                for streamed in WALKS {
                    for known in [None, Some(LEARNED)] {
                        for order in ORDERS {
                            for end in [End::Serve, End::Unavailable, End::OtherField] {
                                let name = format!(
                                    "{form:?} recorded={recorded} streamed={streamed} \
                                     known={known:?} {order:?} {end:?}"
                                );
                                // Arrange
                                let arrives = Arrives::InsteadOfAStream;
                                let seat = Seat::with(form, SERVES, recorded, arrives);
                                let router = router_of(&[(form.toml(), &seat)]);
                                if known.is_some() {
                                    teach_limit(&router, &seat).await;
                                }
                                seat.becomes(order.model(end));

                                // Act
                                let (served, meta) = send(&router, streamed, turn(true)).await;

                                // Assert
                                let first = known.unwrap_or(CLIENT);
                                assert_eq!(served.is_ok(), end == End::Serve, "{name}");
                                assert_eq!(last_tools(&seat), ["shell"], "{name}");
                                assert_eq!(seat.sent(), order.sent_from(first), "{name}");
                                let (lessons, next) = match end {
                                    End::Serve => {
                                        (vec![limit_lesson(LOWER), search_lesson()], (LOWER, false))
                                    }
                                    End::OtherField if recorded => {
                                        (vec![limit_lesson(LOWER)], (LOWER, true))
                                    }
                                    _ => (Vec::new(), (first, true)),
                                };
                                assert_eq!(learned(&meta), lessons, "{name}");
                                assert!(meta.cleared_capabilities.is_empty(), "{name}");
                                acknowledge(&router, &meta);
                                assert_eq!(next_turn(&router, &seat).await, [next], "{name}: next");
                            }
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn a_replaced_limit_and_a_removed_search_are_both_known_after_a_restart() {
        for &form in FORMS {
            for streamed in WALKS {
                for order in ORDERS {
                    let name = format!("{form:?} streamed={streamed} {order:?}");
                    // Arrange
                    let seat = Seat::new(form, SERVES);
                    let router = router_of(&[(form.toml(), &seat)]);
                    let old = teach_limit(&router, &seat).await;
                    seat.becomes(order.model(End::Serve));
                    let (served, meta) = send(&router, streamed, turn(true)).await;
                    assert!(served.is_ok(), "{name}: {served:?}");
                    let mut events = vec![old];
                    events.extend(meta.learned_capabilities);

                    // Act
                    let seat = Seat::new(form, SERVES);
                    let router = router_of(&[(form.toml(), &seat)]);
                    again::replay(&router, &events);

                    // Assert
                    assert_eq!(next_turn(&router, &seat).await, [(LOWER, false)], "{name}");
                }
            }
        }
    }

    // -------------------------------------------------------------------
    // The shared allowance
    // -------------------------------------------------------------------

    const STEPS: &[u32] = &[90_000, 80_000, 70_000, 60_000, 50_000, 40_000];

    /// A request gets five repairs, whichever they are. The sixth refusal
    /// reaches the client and counts once; a search refused then is still in
    /// the request, so its refusal is learned as one nothing repaired.
    #[tokio::test]
    async fn a_removed_search_is_one_of_the_five_repairs_a_request_gets() {
        type Row = (&'static str, u32, Vec<(u32, bool)>, bool);
        let rows: [Row; 4] = [
            (
                "search first, a limit denied",
                SEARCH_FIRST,
                vec![
                    (CLIENT, true),
                    (CLIENT, false),
                    (90_000, false),
                    (80_000, false),
                    (70_000, false),
                    (60_000, false),
                ],
                false,
            ),
            (
                "search between, a limit denied",
                80_000,
                vec![
                    (CLIENT, true),
                    (90_000, true),
                    (80_000, true),
                    (80_000, false),
                    (70_000, false),
                    (60_000, false),
                ],
                false,
            ),
            (
                "search fifth, a limit denied",
                60_000,
                vec![
                    (CLIENT, true),
                    (90_000, true),
                    (80_000, true),
                    (70_000, true),
                    (60_000, true),
                    (60_000, false),
                ],
                false,
            ),
            (
                "search sixth, denied",
                50_000,
                vec![
                    (CLIENT, true),
                    (90_000, true),
                    (80_000, true),
                    (70_000, true),
                    (60_000, true),
                    (50_000, true),
                ],
                true,
            ),
        ];
        for &form in FORMS {
            for streamed in WALKS {
                for (name, search_at, sent, denies_search) in &rows {
                    let name = format!("{name}: {form:?} streamed={streamed}");
                    // Arrange
                    let model = Model {
                        limits: STEPS,
                        search_at: *search_at,
                        end: End::Serve,
                    };
                    let seat = Seat::new(form, model);
                    let router = router_of(&[(form.toml(), &seat)]);

                    // Act
                    let (served, meta) = send(&router, streamed, turn(true)).await;

                    // Assert
                    let refused = served.expect_err("the sixth refusal reaches the client");
                    let (message, lessons) = if *denies_search {
                        let message = form.search_message().to_string();
                        (message, vec![search_lesson()])
                    } else {
                        (limit_message(60_000, 50_000), Vec::new())
                    };
                    let Error::Upstream { status, body, .. } = &refused else {
                        panic!("{name}: {refused:?}");
                    };
                    assert_eq!(*status, 400, "{name}");
                    assert!(body.contains(&message), "{name}: {body}");
                    assert_eq!(&seat.sent(), sent, "{name}");
                    assert_eq!(learned(&meta), lessons, "{name}");
                    assert_eq!(router.repairs_per_request(), one_request_in(5), "{name}");
                    assert_eq!(exhausted_lanes(&router), [(LANE.to_string(), 1)], "{name}");
                }
            }
        }
    }

    /// With no repair left, a refusal that offers none is not one the request
    /// could not pay for: a search already removed, or a limit the refused
    /// body did not send.
    #[tokio::test]
    async fn a_refusal_with_nothing_to_repair_exhausts_no_allowance() {
        for &form in FORMS {
            for streamed in WALKS {
                for end in [End::SearchAgain, End::FirstLimitAgain] {
                    let name = format!("{form:?} streamed={streamed} {end:?}");
                    // Arrange
                    let model = Model {
                        limits: &[90_000, 80_000, 70_000, 60_000],
                        search_at: SEARCH_FIRST,
                        end,
                    };
                    let seat = Seat::new(form, model);
                    let router = router_of(&[(form.toml(), &seat)]);

                    // Act
                    let (served, meta) = send(&router, streamed, turn(true)).await;

                    // Assert
                    assert!(served.is_err(), "{name}");
                    let sent = seat.sent();
                    assert_eq!(sent.len(), 6, "{name}");
                    assert_eq!(sent.last(), Some(&(60_000, false)), "{name}");
                    assert_eq!(router.repairs_per_request(), one_request_in(5), "{name}");
                    assert!(exhausted_lanes(&router).is_empty(), "{name}");
                    assert!(meta.learned_capabilities.is_empty(), "{name}");
                }
            }
        }
    }

    /// The sixth refusal states the limit that was sent and asks for one the
    /// target refused before, so it offers no repair: no call and no
    /// exhaustion. One asking for a limit not sent yet is the control.
    #[cfg(feature = "bedrock")]
    #[tokio::test]
    async fn a_sixth_refusal_asking_for_a_refused_limit_exhausts_no_allowance() {
        const CONVERSE: &str = "format = \"bedrock-converse\"\n\
            cloud = { name = \"aws\", region = \"us-east-1\" }\n\
            credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n";
        const REFUSED: u32 = 40_000;
        const UNSENT: u32 = 25_000;
        fn sent_of(body: &serde_json::Value) -> (u32, bool) {
            let limit = body["inferenceConfig"]["maxTokens"].as_u64();
            let limit = u32::try_from(limit.expect("a limit")).expect("u32");
            (limit, body.to_string().contains("web_search_20250305"))
        }
        fn answer(body: &serde_json::Value, minimum: u32) -> Option<Error> {
            let message = match sent_of(body) {
                (_, true) => Form::InvokeTemplate.search_message().to_string(),
                (20_000, _) => format!(
                    "Invalid 'max_tokens': integer below minimum value. Expected a value >= \
                     {minimum}, but got 20000 instead."
                ),
                (sent, _) => {
                    let limits = [50_000, REFUSED, 30_000, 20_000];
                    let limit = limits.iter().find(|limit| **limit < sent)?;
                    format!(
                        "The maximum tokens you requested exceeds the model limit of {limit}. Try \
                         again with a maximum tokens value that is lower than {limit}."
                    )
                }
            };
            Some(Form::InvokeTemplate.refusal(&message))
        }
        let rows: [(&str, Respond, usize); 2] = [
            ("refused before", |body, _| answer(body, REFUSED), 0),
            ("not sent yet", |body, _| answer(body, UNSENT), 1),
        ];
        for (name, respond, exhausted) in rows {
            for streamed in WALKS {
                let name = format!("{name} streamed={streamed}");
                // Arrange
                let seat = ChainSeat::new(Egress::BedrockConverse, respond);
                let router = chain_router(&[(CONVERSE, &seat)], ONE_ATTEMPT);

                // Act
                let (served, meta) = send(&router, streamed, turn(true)).await;

                // Assert
                assert!(served.is_err(), "{name}");
                let sent: Vec<_> = seat.bodies().iter().map(sent_of).collect();
                let expected = [
                    (CLIENT, true),
                    (CLIENT, false),
                    (50_000, false),
                    (REFUSED, false),
                    (30_000, false),
                    (20_000, false),
                ];
                assert_eq!(sent, expected, "{name}");
                assert_eq!(router.repairs_per_request(), one_request_in(5), "{name}");
                assert_eq!(exhausted_lanes(&router).len(), exhausted, "{name}");
                assert!(meta.learned_capabilities.is_empty(), "{name}");
            }
        }
    }

    /// The next target is sent the client's own limit and search, and what is
    /// left of the five repairs.
    #[tokio::test]
    async fn the_fallback_gets_the_clients_request_and_the_repairs_left() {
        type Row = (
            &'static str,
            Model,
            Vec<(u32, bool)>,
            Model,
            Vec<(u32, bool)>,
            &'static str,
            Vec<(String, Option<VerdictValue>)>,
        );
        let four_then_down = Model {
            limits: &[90_000, 80_000, 70_000],
            search_at: 70_000,
            end: End::Unavailable,
        };
        let all_five = Model {
            limits: STEPS,
            search_at: 60_000,
            end: End::Serve,
        };
        let search_denied = Model {
            search_at: 50_000,
            ..all_five
        };
        let rows: [Row; 3] = [
            (
                "one repair left",
                four_then_down,
                vec![
                    (CLIENT, true),
                    (90_000, true),
                    (80_000, true),
                    (70_000, true),
                    (70_000, false),
                ],
                Order::SearchThenLimit.model(End::Serve),
                vec![(CLIENT, true), (CLIENT, false)],
                "p1#upstream",
                vec![],
            ),
            (
                "no repair left",
                all_five,
                vec![
                    (CLIENT, true),
                    (90_000, true),
                    (80_000, true),
                    (70_000, true),
                    (60_000, true),
                    (60_000, false),
                ],
                SERVES,
                vec![(CLIENT, true)],
                LANE,
                vec![],
            ),
            (
                "no repair left for the search",
                search_denied,
                vec![
                    (CLIENT, true),
                    (90_000, true),
                    (80_000, true),
                    (70_000, true),
                    (60_000, true),
                    (50_000, true),
                ],
                SERVES,
                vec![(CLIENT, true)],
                LANE,
                vec![search_lesson()],
            ),
        ];
        for &form in FORMS {
            for streamed in WALKS {
                for (name, first_model, first_sent, second_model, sent, exhausted, lessons) in &rows
                {
                    let name = format!("{name}: {form:?} streamed={streamed}");
                    // Arrange
                    let first = Seat::new(form, *first_model);
                    let second = Seat::new(Form::MessagesProse, *second_model);
                    let router = router_of(&[(form.toml(), &first), (OTHER_ENDPOINT, &second)]);

                    // Act
                    let (served, meta) = send(&router, streamed, turn(true)).await;

                    // Assert
                    assert_eq!(served.is_ok(), sent.len() == 1, "{name}: {served:?}");
                    assert_eq!(&first.sent(), first_sent, "{name}");
                    assert_eq!(&second.sent(), sent, "{name}");
                    assert_eq!(router.repairs_per_request(), one_request_in(5), "{name}");
                    assert_eq!(
                        exhausted_lanes(&router),
                        [((*exhausted).to_string(), 1)],
                        "{name}"
                    );
                    assert_eq!(&learned(&meta), lessons, "{name}");
                }
            }
        }
    }

    // -------------------------------------------------------------------
    // The wire findings
    // -------------------------------------------------------------------

    /// The path and outcome of every rejection finding, oldest first.
    fn findings(router: &Router) -> Vec<(String, FieldRepairOutcome)> {
        let findings = router.wire_check_snapshot().findings;
        findings
            .iter()
            .filter_map(|found| {
                let outcome = found.field_repair_outcome?;
                Some((found.path.as_str().to_string(), outcome))
            })
            .collect()
    }

    #[derive(Clone, Copy)]
    enum Refused {
        Limit,
        Search,
        Temperature,
        Stop,
    }

    impl Refused {
        const fn path(self, form: Form) -> &'static str {
            match self {
                Self::Limit => "/max_tokens",
                Self::Search => form.search_path(),
                Self::Temperature => "/temperature",
                Self::Stop => "/stop_sequences",
            }
        }
    }

    /// Each refusal is recorded with what became of its own repair, a search
    /// between two refusals of the limit included. A prose search refusal
    /// names no path, and its finding sits at the root. In the last row the
    /// refused temperature proves the first limit, and nothing the second.
    #[tokio::test]
    async fn each_refusal_of_a_mixed_request_is_found_with_its_own_outcome() {
        use FieldRepairOutcome::{Repaired, RepairedLossy, Unrepaired};
        use Refused::{Limit, Search, Stop, Temperature};
        const fn between(end: End) -> Model {
            Model {
                limits: &[LEARNED, LOWER],
                search_at: LEARNED,
                end,
            }
        }
        type Shape = (&'static str, fn(End) -> Model, &'static [Refused]);
        type Case = (String, Model, bool, Vec<(Refused, FieldRepairOutcome)>);
        let shapes: [Shape; 3] = [
            (
                "limit, search",
                |end| Order::LimitThenSearch.model(end),
                &[Limit, Search],
            ),
            (
                "search, limit",
                |end| Order::SearchThenLimit.model(end),
                &[Search, Limit],
            ),
            ("limit, search, limit", between, &[Limit, Search, Limit]),
        ];
        // (end, is a fallback behind it, the limit's outcome, the search's)
        let ends = [
            (End::Serve, false, RepairedLossy, RepairedLossy),
            (End::Unavailable, false, Unrepaired, Unrepaired),
            (End::Unavailable, true, Unrepaired, Unrepaired),
            (End::OtherField, false, RepairedLossy, Unrepaired),
        ];
        let mut cases: Vec<Case> = Vec::new();
        for (name, model, refusals) in shapes {
            for (end, has_fallback, limit, search) in ends {
                let outcome = |refused: &Refused| match refused {
                    Search => (Search, search),
                    other => (*other, limit),
                };
                let mut expected: Vec<_> = refusals.iter().map(outcome).collect();
                if end == End::OtherField {
                    expected.push((Stop, Unrepaired));
                }
                let name = format!("{name}: {end:?} fallback={has_fallback}");
                cases.push((name, model(end), has_fallback, expected));
            }
        }
        cases.push((
            "limit, search, temperature, limit".to_string(),
            Model {
                limits: &[LEARNED],
                search_at: LEARNED,
                end: End::TemperatureThenLower,
            },
            false,
            vec![
                (Limit, RepairedLossy),
                (Search, Unrepaired),
                (Temperature, Repaired),
                (Limit, Unrepaired),
            ],
        ));
        for &form in FORMS {
            for streamed in WALKS {
                for (name, model, has_fallback, expected) in &cases {
                    let name = format!("{name} {form:?} streamed={streamed}");
                    // Arrange
                    let first = Seat::new(form, *model);
                    let second = Seat::new(Form::MessagesProse, SERVES);
                    let mut seats = vec![(form.toml(), &first)];
                    if *has_fallback {
                        seats.push((OTHER_ENDPOINT, &second));
                    }
                    let router = router_of(&seats);
                    let mut req = stating(turn(true), "temperature", json!(0.5));
                    req.temperature = Some(0.5);

                    // Act
                    let (served, _) = send(&router, streamed, req).await;

                    // Assert
                    let serves = model.end == End::Serve || *has_fallback;
                    assert_eq!(served.is_ok(), serves, "{name}");
                    let expected: Vec<_> = expected
                        .iter()
                        .map(|(refused, outcome)| (refused.path(form).to_string(), *outcome))
                        .collect();
                    assert_eq!(findings(&router), expected, "{name}");
                }
            }
        }
    }

    // -------------------------------------------------------------------
    // A server on this machine
    // -------------------------------------------------------------------

    /// Hold a lapsed refusal of the search for the first seat, so the next
    /// turn that carries one tests it again.
    fn plant_lapsed_search(router: &Router) {
        use crate::learned_capability::{EntryVerdict, ExportedEntry};
        let stamped = std::time::Instant::now();
        router
            .learned_registry()
            .import_entries(vec![ExportedEntry {
                state_key: LANE.into(),
                feature_key: WEB_SEARCH.into(),
                provider_kind: "anthropic-api".into(),
                verdict: EntryVerdict::Negative,
                signal: routectl_core::capability::SignalTier::SelfIdentifying,
                observations: 1,
                first_seen: stamped,
                last_seen: stamped,
                expires_at: stamped,
                phase: routectl_core::capability::FailurePhase::F1,
                source: routectl_core::capability::EvidenceSource::Live,
                in_flight: false,
                consecutive_failed_probes: 0,
                evidence_class: None,
            }]);
    }

    /// Whether a re-check of the search is running, and how many it failed.
    fn search_recheck(router: &Router) -> Option<(bool, u32)> {
        let entries = router.learned_registry().export_entries();
        let search = entries
            .iter()
            .find(|entry| entry.feature_key == WEB_SEARCH)?;
        Some((search.in_flight, search.consecutive_failed_probes))
    }

    /// A field repaired on a server on this machine keeps the whole request
    /// from teaching, the search removed beside it included, and the re-check
    /// it held is given back. The controls learn: the same request elsewhere,
    /// and a search removed alone on this machine.
    #[tokio::test]
    async fn a_search_removed_beside_a_field_repaired_on_this_machine_is_not_learned() {
        let local =
            ANTHROPIC_API_TOML.replace("https://api.anthropic.com", "http://localhost:18080");
        assert_ne!(local, ANTHROPIC_API_TOML, "premise");
        let search_alone = Model {
            limits: &[],
            search_at: SEARCH_FIRST,
            end: End::Serve,
        };
        let limit_first = Order::LimitThenSearch.model(End::Serve);
        let search_first = Order::SearchThenLimit.model(End::Serve);
        let both = || vec![limit_lesson(LOWER), search_lesson()];
        let limit_first_sent = Order::LimitThenSearch.sent_from(CLIENT).to_vec();
        let search_first_sent = Order::SearchThenLimit.sent_from(CLIENT).to_vec();
        let search_alone_sent = vec![(CLIENT, true), (CLIENT, false)];
        let rows = [
            (
                "local",
                local.as_str(),
                limit_first,
                &limit_first_sent,
                vec![],
            ),
            (
                "local, search first",
                local.as_str(),
                search_first,
                &search_first_sent,
                vec![],
            ),
            (
                "local, search alone",
                local.as_str(),
                search_alone,
                &search_alone_sent,
                vec![search_lesson()],
            ),
            (
                "remote",
                ANTHROPIC_API_TOML,
                limit_first,
                &limit_first_sent,
                both(),
            ),
            (
                "remote, search first",
                ANTHROPIC_API_TOML,
                search_first,
                &search_first_sent,
                both(),
            ),
        ];
        for (name, toml, model, sent, lessons) in rows {
            for streamed in WALKS {
                for is_recheck in [false, true] {
                    let name = format!("{name} streamed={streamed} recheck={is_recheck}");
                    // Arrange
                    let seat = Seat::new(Form::MessagesProse, model);
                    let router = router_of(&[(toml, &seat)]);
                    if is_recheck {
                        plant_lapsed_search(&router);
                    }

                    // Act
                    let (served, meta) = send(&router, streamed, turn(true)).await;

                    // Assert
                    assert!(served.is_ok(), "{name}: {served:?}");
                    assert_eq!(&seat.sent(), sent, "{name}");
                    let rechecks = router.metrics.probe_attempts_total();
                    assert_eq!(rechecks, u64::from(is_recheck), "{name}: premise");
                    assert_eq!(learned(&meta), lessons, "{name}");
                    assert!(meta.cleared_capabilities.is_empty(), "{name}");
                    let is_learned = !lessons.is_empty();
                    let recheck = (is_recheck || is_learned)
                        .then_some((false, u32::from(is_recheck && is_learned)));
                    assert_eq!(search_recheck(&router), recheck, "{name}");
                }
            }
        }
    }

    /// A re-check that finds the search still refused says so once, and says
    /// nothing about a learned limit the same request was sent at.
    #[tokio::test]
    async fn a_search_refused_at_its_recheck_leaves_the_learned_limit_alone() {
        for streamed in WALKS {
            // Arrange
            let seat = Seat::new(Form::MessagesProse, SERVES);
            let router = router_of(&[(ANTHROPIC_API_TOML, &seat)]);
            teach_limit(&router, &seat).await;
            plant_lapsed_search(&router);
            seat.becomes(Model {
                search_at: SEARCH_FIRST,
                ..SERVES
            });

            // Act
            let (served, meta) = send(&router, streamed, turn(true)).await;

            // Assert
            assert!(served.is_ok(), "streamed={streamed}: {served:?}");
            assert_eq!(seat.sent(), [(LEARNED, true), (LEARNED, false)]);
            assert_eq!(learned(&meta), [search_lesson()], "streamed={streamed}");
            let evidence = meta.learned_capabilities[0].evidence_class;
            assert_eq!(evidence, Some(RECHECK_REFUSED), "streamed={streamed}");
            assert!(meta.cleared_capabilities.is_empty(), "streamed={streamed}");
            assert_eq!(search_recheck(&router), Some((false, 1)));
            let next = next_turn(&router, &seat).await;
            assert_eq!(next[0].0, LEARNED, "streamed={streamed}: the limit stays");
        }
    }

    // -------------------------------------------------------------------
    // Token counts and streams
    // -------------------------------------------------------------------

    fn budget_of(body: &serde_json::Value) -> Option<u64> {
        body["thinking"]["budget_tokens"].as_u64()
    }

    fn budget_refused(body: &serde_json::Value) -> Option<String> {
        budget_of(body)
            .is_some_and(|budget| budget < u64::from(BUDGET_MINIMUM))
            .then(|| {
                format!(
                    "thinking.enabled.budget_tokens: Input should be greater than or equal to \
                     {BUDGET_MINIMUM}"
                )
            })
    }

    fn search_refused(body: &serde_json::Value) -> Option<String> {
        carries_search(body).then(|| Form::MessagesProse.search_message().to_string())
    }

    /// The first target's real Messages egress, sending to `origin`.
    fn count_router(origin: &str) -> Router {
        use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
        let placeholder = ChainSeat::new(Egress::Anthropic, |_, _| None);
        let mut router = anthropic_router(&placeholder, ONE_ATTEMPT);
        let mut cfg = AnthropicApiConfig::new("a", "k");
        cfg.base_url = origin.to_string();
        let provider = Arc::new(AnthropicApiProvider::new(cfg));
        let model = ResolvedModel::new("m0", "p0", provider, "upstream");
        router.install_resolved_models(BTreeMap::from([("m0".to_string(), Arc::new(model))]));
        router
    }

    /// A token count raises a low thinking budget and leaves out the search in
    /// the body the count endpoint gets, which has no output limit, and leaves
    /// nothing behind: no lesson, and no finding.
    #[tokio::test]
    async fn a_token_count_repairs_a_low_budget_and_a_search_and_keeps_nothing() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};
        type Refuse = fn(&serde_json::Value) -> Option<String>;
        let low = u64::from(LOW_BUDGET);
        let raised = u64::from(BUDGET_MINIMUM);
        let rows: [(&str, Refuse, (u64, bool)); 2] = [
            (
                "budget first",
                |body| budget_refused(body).or_else(|| search_refused(body)),
                (raised, true),
            ),
            (
                "search first",
                |body| search_refused(body).or_else(|| budget_refused(body)),
                (low, false),
            ),
        ];
        for (name, refuse, between) in rows {
            // Arrange
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/messages/count_tokens"))
                .respond_with(move |sent: &Request| {
                    let body = serde_json::from_slice(&sent.body).expect("a JSON body");
                    match refuse(&body) {
                        None => {
                            ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 7}))
                        }
                        Some(message) => ResponseTemplate::new(400).set_body_json(json!({
                            "type": "error",
                            "error": {"type": "invalid_request_error", "message": message},
                        })),
                    }
                })
                .mount(&server)
                .await;
            let router = count_router(&server.uri());
            let thinking = json!({"type": "enabled", "budget_tokens": LOW_BUDGET});
            let mut req = stating(turn(true), "thinking", thinking.clone());
            req.reasoning = Some(ReasoningConfig {
                effort: None,
                max_tokens: Some(LOW_BUDGET),
                exclude: None,
                enabled: Some(true),
            });
            req.routectl_internal.anthropic_thinking = native_thinking(thinking);

            // Act
            let counted = router.count_tokens_with_meta(req).await;

            // Assert
            assert!(counted.result.is_ok(), "{name}: {:?}", counted.result.err());
            let mut sent = Vec::new();
            for request in server.received_requests().await.expect("recording") {
                let body = serde_json::from_slice(&request.body).expect("a JSON body");
                assert_eq!(sent_max_tokens(&body), None, "{name}: no limit in a count");
                sent.push((budget_of(&body).expect("a budget"), carries_search(&body)));
            }
            assert_eq!(sent, [(low, true), between, (raised, false)], "{name}");
            assert!(counted.meta.learned_capabilities.is_empty(), "{name}");
            assert!(router.learned_capability_snapshot().is_empty(), "{name}");
            assert_eq!(findings(&router), [], "{name}");
        }
    }

    /// A refusal inside a stream is repaired while the client has no content
    /// yet.
    #[tokio::test]
    async fn a_refusal_after_the_role_of_a_stream_is_repaired() {
        for &form in FORMS {
            for order in ORDERS {
                let name = format!("{form:?} {order:?}");
                // Arrange
                let model = order.model(End::Serve);
                let seat = Seat::with(form, model, true, Arrives::AfterTheRole);
                let router = router_of(&[(form.toml(), &seat)]);

                // Act
                let (served, meta) = send(&router, true, turn(true)).await;

                // Assert
                assert!(served.is_ok(), "{name}: {served:?}");
                assert_eq!(seat.sent(), order.sent_from(CLIENT), "{name}");
                let lessons = [limit_lesson(LOWER), search_lesson()];
                assert_eq!(learned(&meta), lessons, "{name}");
            }
        }
    }

    /// Once the client has content, the refusal ends its stream and nothing
    /// is sent again.
    #[tokio::test]
    async fn a_refusal_after_the_first_content_of_a_stream_reaches_the_client() {
        for &form in FORMS {
            for (order, message) in [
                (Order::LimitThenSearch, limit_message(CLIENT, LOWER)),
                (Order::SearchThenLimit, form.search_message().to_string()),
            ] {
                let name = format!("{form:?} {order:?}");
                // Arrange
                let model = order.model(End::Serve);
                let seat = Seat::with(form, model, true, Arrives::AfterContent);
                let router = router_of(&[(form.toml(), &seat)]);

                // Act
                let opened = router
                    .stream_with_options(turn(true), RouterOptions::new())
                    .await;
                let frames: Vec<_> = opened.result.expect("the stream opens").collect().await;

                // Assert
                let [Ok(content), Err(Error::Upstream { body, .. })] = frames.as_slice() else {
                    panic!("{name}: content, then the refusal: {frames:?}");
                };
                assert_eq!(
                    content.choices[0].delta.content.as_deref(),
                    Some("ok"),
                    "{name}"
                );
                assert!(body.contains(&message), "{name}: {body}");
                assert_eq!(seat.sent(), [(CLIENT, true)], "{name}");
                assert!(opened.meta.learned_capabilities.is_empty(), "{name}");
            }
        }
    }
}
