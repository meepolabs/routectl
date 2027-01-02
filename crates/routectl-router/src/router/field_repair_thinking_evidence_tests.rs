// Response evidence on a thinking-type repair: which request the thinking
// detector reads when the attempt that succeeded is not the one the client
// sent. Each seat gates the attempt through the real Anthropic body assembly
// (the thinking seat above), then answers with a reply parsed by the real
// Anthropic response normalizer, or streamed through the real Anthropic SSE
// parser, so the evidence path reads what a provider would hand it.
// An `include!`d FRAGMENT of `field_repair_tests.rs`, sharing the seat
// harness of `field_repair_thinking_type_tests.rs` and the disabled-thinking
// requests of `field_repair_thinking_disabled_tests.rs`.

/// What an [`EvidenceSeat`] answers once its gate lets an attempt through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ThinkingReply {
    /// A clean reply carrying a signed thinking block before its text.
    WithThinking,
    /// The same clean reply with no thinking block.
    TextOnly,
}

/// A [`ThinkingTypeSeat`] gate in front of a real Anthropic wire reply.
struct EvidenceSeat {
    gate: ThinkingTypeSeat,
    reply: ThinkingReply,
    /// The reply's Anthropic `stop_reason`.
    stop_reason: &'static str,
    /// Whether the reply's usage reports a prompt-cache read.
    cache_read: bool,
}

impl EvidenceSeat {
    fn new(gate: ThinkingTypeSeat, reply: ThinkingReply) -> Arc<Self> {
        Self::replying(gate, reply, "end_turn", false)
    }

    fn replying(
        gate: ThinkingTypeSeat,
        reply: ThinkingReply,
        stop_reason: &'static str,
        cache_read: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            gate,
            reply,
            stop_reason,
            cache_read,
        })
    }

    /// The reply's usage block, with a cache read when the seat reports one.
    fn usage(&self, output_tokens: u32) -> serde_json::Value {
        let mut usage = json!({"input_tokens": 3, "output_tokens": output_tokens});
        if self.cache_read {
            usage["cache_read_input_tokens"] = json!(4096);
        }
        usage
    }

    fn bodies(&self) -> Vec<serde_json::Value> {
        self.gate.bodies()
    }

    /// The reply's content blocks as the upstream would send them.
    fn content_blocks(&self) -> Vec<serde_json::Value> {
        let text = json!({"type": "text", "text": "ok"});
        match self.reply {
            ThinkingReply::WithThinking => vec![
                json!({"type": "thinking", "thinking": "step", "signature": "c2lnLWV2aWRlbmNl"}),
                text,
            ],
            ThinkingReply::TextOnly => vec![text],
        }
    }

    fn wire_response(&self) -> serde_json::Value {
        json!({
            "id": "msg_evidence",
            "type": "message",
            "role": "assistant",
            "model": "upstream",
            "content": self.content_blocks(),
            "stop_reason": self.stop_reason,
            "stop_sequence": null,
            "usage": self.usage(5),
        })
    }

    /// The reply as Anthropic SSE event payloads, in wire order.
    fn wire_events(&self) -> Vec<String> {
        let mut events = vec![
            json!({"type": "message_start", "message": {
                "id": "msg_evidence", "type": "message", "role": "assistant",
                "model": "upstream", "content": [], "stop_reason": null,
                "stop_sequence": null, "usage": self.usage(1),
            }})
            .to_string(),
        ];
        let mut index = 0;
        if self.reply == ThinkingReply::WithThinking {
            events.extend([
                json!({"type": "content_block_start", "index": index,
                    "content_block": {"type": "thinking", "thinking": ""}})
                .to_string(),
                json!({"type": "content_block_delta", "index": index,
                    "delta": {"type": "thinking_delta", "thinking": "step"}})
                .to_string(),
                json!({"type": "content_block_delta", "index": index,
                    "delta": {"type": "signature_delta", "signature": "c2lnLWV2aWRlbmNl"}})
                .to_string(),
                json!({"type": "content_block_stop", "index": index}).to_string(),
            ]);
            index += 1;
        }
        events.extend([
            json!({"type": "content_block_start", "index": index,
                "content_block": {"type": "text", "text": ""}})
            .to_string(),
            json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "text_delta", "text": "ok"}})
            .to_string(),
            json!({"type": "content_block_stop", "index": index}).to_string(),
            json!({"type": "message_delta",
                "delta": {"stop_reason": self.stop_reason, "stop_sequence": null},
                "usage": {"output_tokens": 5}})
            .to_string(),
            json!({"type": "message_stop"}).to_string(),
        ]);
        events
    }

    fn streamed_chunks(&self) -> Vec<Result<ChatChunk>> {
        let mut state = routectl_providers::anthropic_api::sse::SseState::new("thinking-seat");
        self.wire_events()
            .iter()
            .filter_map(|event| state.parse_event("thinking-seat", event).transpose())
            .collect()
    }
}

#[async_trait::async_trait]
impl Provider for EvidenceSeat {
    fn id(&self) -> &'static str {
        "thinking-seat"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("thinking-seat", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.gate.answer(&req)?;
        routectl_providers::anthropic_api::response::normalize(
            "thinking-seat",
            self.wire_response(),
        )
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.gate.answer(&req)?;
        Ok(stream::iter(self.streamed_chunks()).boxed())
    }
}

/// A router over one anthropic-api [`EvidenceSeat`], built the way
/// [`thinking_chain`] builds its seats.
fn evidence_router(provider_toml: &str, seat: &Arc<EvidenceSeat>) -> Router {
    let mut config: Config =
        toml::from_str(&format!("\n[providers.p0]\n{provider_toml}")).expect("valid test toml");
    config.retry.max_attempts = 1;
    config
        .aliases
        .insert(ALIAS.to_string(), AliasValue::Chain(vec!["m0".to_string()]));
    let mut router = Router::new(Arc::new(config)).with_wire_check_params(WIRE_CHECK_EVERY);
    router.install_resolved_models(BTreeMap::from([(
        "m0".to_string(),
        Arc::new(ResolvedModel::new(
            "m0",
            "p0",
            Arc::clone(seat) as Arc<dyn Provider>,
            "upstream",
        )),
    )]));
    router.with_capability_writes_assumed_durable_for_tests()
}

/// The Anthropic client's `thinking: {type: adaptive}` beside
/// `output_config.effort: high`, as the ingress parses it.
fn adaptive_client_req() -> ChatRequest {
    let mut req = req_on(ALIAS);
    req.max_tokens = Some(4096);
    req.reasoning = Some(ReasoningConfig {
        effort: Some("high".into()),
        max_tokens: None,
        exclude: None,
        enabled: Some(true),
    });
    req.provider_extras = Some(json!({"output_config": {"effort": "high"}}));
    req.routectl_internal.anthropic_thinking_display = None;
    req.routectl_internal.anthropic_thinking = native_thinking(json!({"type": "adaptive"}));
    req
}

/// [`adaptive_client_req`] with a tool and a `tool_choice` forcing it, which
/// the egress answers by withholding the thinking it would compose.
fn adaptive_client_req_forcing_a_tool() -> ChatRequest {
    let mut req = adaptive_client_req();
    req.tools = Some(vec![routectl_core::ToolDef::Custom(
        routectl_core::CustomTool {
            name: "lookup".into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        },
    )]);
    req.tool_choice = Some(json!({"type": "any"}));
    req
}

/// The `thinking` capability observations a dispatch produced.
fn thinking_observations(
    events: &[crate::router::CapabilityObserveEvent],
) -> Vec<&crate::router::CapabilityObserveEvent> {
    events
        .iter()
        .filter(|event| event.capability_key == routectl_core::capability::THINKING)
        .collect()
}

/// The resident `thinking` registry entries.
fn resident_thinking(router: &Router) -> Vec<crate::learned_capability::LearnedRegistryEntry> {
    router
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.feature_key == routectl_core::capability::THINKING)
        .collect()
}

/// How a row reaches the evidence path.
#[derive(Clone, Copy, Debug)]
enum Surface {
    Complete,
    Stream,
}

const SURFACES: [Surface; 2] = [Surface::Complete, Surface::Stream];

/// Dispatch `req` on `surface`, consuming a stream to its natural end and
/// settling its evidence the verified-only way the stream reader does.
/// Returns the dispatch meta and the acting observations.
async fn dispatch_reading_evidence(
    router: &Router,
    req: ChatRequest,
    surface: Surface,
) -> (
    crate::router::DispatchMeta,
    Vec<crate::router::CapabilityObserveEvent>,
) {
    match surface {
        Surface::Complete => {
            let dispatched = router
                .complete_with_options(req, RouterOptions::new())
                .await;
            assert!(
                dispatched.result.is_ok(),
                "{surface:?}: the dispatch returned an error"
            );
            let events = dispatched.meta.capability_observations.clone();
            (dispatched.meta, events)
        }
        Surface::Stream => {
            let dispatched = router.stream_with_options(req, RouterOptions::new()).await;
            let mut stream = dispatched
                .result
                .unwrap_or_else(|_| panic!("{surface:?}: the stream dispatches"));
            while let Some(item) = stream.next().await {
                assert!(item.is_ok(), "{surface:?}: a stream item is an error");
            }
            let evidence =
                dispatched.meta.stream_evidence.clone().unwrap_or_else(|| {
                    panic!("{surface:?}: the attempt carries an evidence scope")
                });
            assert!(
                evidence.ended_naturally(),
                "{surface:?}: premise: the stream settled naturally"
            );
            let mut events = Vec::new();
            assert!(
                evidence.settle(
                    router,
                    crate::router::EvidencePolicy {
                        admit_suspect: false,
                    },
                    &mut events,
                ),
                "{surface:?}: premise: the detectors read the folded reply",
            );
            (dispatched.meta, events)
        }
    }
}

// ---------------------------------------------------------------------------
// disabled -> adaptive: the successful attempt asked for thinking
// ---------------------------------------------------------------------------

/// A disabled request the lane refuses is retried as adaptive thinking, and
/// the reply to that retry carries a thinking block: the attempt that
/// succeeded asked for thinking and the reply demonstrates it, so the lane's
/// thinking support is verified. The client's own feature keys still ride
/// the observation.
#[tokio::test]
async fn a_repaired_disabled_to_adaptive_reply_with_thinking_verifies_thinking() {
    let mut outcomes = Vec::new();
    for surface in SURFACES {
        let seat = EvidenceSeat::new(
            ThinkingTypeSeat::refusing_types(
                &["disabled"],
                anthropic_disabled_rejection,
                AfterRefusal::Serve,
            ),
            ThinkingReply::WithThinking,
        );
        let router = evidence_router(ANTHROPIC_API_TOML, &seat);
        let client = disabled_req(None);
        let client_features = super::request_feature_keys(router.field_repair_table(), &client);

        let (meta, events) = dispatch_reading_evidence(&router, client, surface).await;

        let bodies = seat.bodies();
        assert_eq!(
            bodies.len(),
            2,
            "{surface:?}: one refused attempt, one retry"
        );
        assert_eq!(
            bodies[0]["thinking"],
            json!({"type": "disabled"}),
            "{surface:?}"
        );
        assert_eq!(
            bodies[1]["thinking"],
            json!({"type": "adaptive"}),
            "{surface:?}: premise: the successful attempt sent adaptive thinking",
        );
        assert_eq!(
            meta.learned_capabilities
                .iter()
                .map(|event| event.capability_key.clone())
                .collect::<Vec<_>>(),
            vec![thinking_disabled_key()],
            "{surface:?}: premise: the repair committed its shape",
        );
        assert!(
            client_features.contains(&thinking_disabled_key()),
            "{surface:?}: premise: the client request keys on its disabled thinking: \
             {client_features:?}",
        );
        let thinking = thinking_observations(&events);
        outcomes.push((
            format!("{surface:?}"),
            thinking
                .iter()
                .map(|event| (event.direction, event.request_features == client_features))
                .collect::<Vec<_>>(),
            resident_thinking(&router)
                .iter()
                .map(|entry| entry.verdict)
                .collect::<Vec<_>>(),
        ));
    }
    let verified = || {
        (
            vec![(
                crate::capability_detect::ObservationDirection::Verified,
                true,
            )],
            vec![routectl_core::capability::Verdict::VerifiedWorking],
        )
    };
    assert_eq!(
        outcomes,
        SURFACES
            .iter()
            .map(|surface| {
                let (observed, resident) = verified();
                (format!("{surface:?}"), observed, resident)
            })
            .collect::<Vec<_>>(),
        "per surface: (thinking observations as (direction, keeps the client's feature \
         keys), resident thinking verdicts); the reply to the adaptive retry verifies \
         thinking and the registry holds the positive",
    );
}

/// Control: a lane that accepts disabled thinking serves the client's
/// disabled request as sent, and the same thinking reply verifies nothing,
/// since nothing that succeeded asked for thinking.
#[tokio::test]
async fn an_unrepaired_disabled_request_with_the_same_reply_verifies_nothing() {
    for surface in SURFACES {
        let seat = EvidenceSeat::new(
            ThinkingTypeSeat::refusing_types(
                &[],
                anthropic_disabled_rejection,
                AfterRefusal::Serve,
            ),
            ThinkingReply::WithThinking,
        );
        let router = evidence_router(ANTHROPIC_API_TOML, &seat);

        let (meta, events) = dispatch_reading_evidence(&router, disabled_req(None), surface).await;

        let bodies = seat.bodies();
        assert_eq!(bodies.len(), 1, "{surface:?}: sent once");
        assert_eq!(
            bodies[0]["thinking"],
            json!({"type": "disabled"}),
            "{surface:?}"
        );
        assert!(
            meta.field_repairs.is_empty(),
            "{surface:?}: premise: no repair"
        );
        assert!(
            thinking_observations(&events).is_empty(),
            "{surface:?}: observed capability keys {:?}",
            observed_keys(&events)
        );
        assert!(resident_thinking(&router).is_empty(), "{surface:?}");
    }
}

/// Control for the gate the rows above read: an adaptive request the lane
/// serves as sent, answered with the same thinking reply, verifies thinking
/// on this harness. The text-only reply to the same request verifies nothing.
#[tokio::test]
async fn an_already_adaptive_request_verifies_thinking_only_when_the_reply_shows_it() {
    for surface in SURFACES {
        for (reply, verifies) in [
            (ThinkingReply::WithThinking, true),
            (ThinkingReply::TextOnly, false),
        ] {
            let seat = EvidenceSeat::new(
                ThinkingTypeSeat::refusing_types(
                    &["disabled"],
                    anthropic_disabled_rejection,
                    AfterRefusal::Serve,
                ),
                reply,
            );
            let router = evidence_router(ANTHROPIC_API_TOML, &seat);

            let (meta, events) =
                dispatch_reading_evidence(&router, adaptive_client_req(), surface).await;

            let bodies = seat.bodies();
            assert_eq!(bodies.len(), 1, "{surface:?} {reply:?}: sent once");
            assert_eq!(
                bodies[0]["thinking"],
                json!({"type": "adaptive"}),
                "{surface:?} {reply:?}",
            );
            assert!(meta.field_repairs.is_empty(), "{surface:?} {reply:?}");
            assert_eq!(
                thinking_observations(&events).len(),
                usize::from(verifies),
                "{surface:?} {reply:?}: observed capability keys {:?}",
                observed_keys(&events),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Provider omission: the client asked for thinking, the egress withheld it
// ---------------------------------------------------------------------------

/// The client asks for adaptive thinking beside a forcing `tool_choice`; the
/// egress withholds the thinking, so the body that succeeded carries none.
/// A reply that nevertheless shows a thinking block says nothing about a
/// feature that was never sent, so no thinking evidence is admitted.
#[tokio::test]
async fn thinking_the_egress_withheld_earns_no_evidence_from_the_reply() {
    let mut outcomes = Vec::new();
    for surface in SURFACES {
        let seat = EvidenceSeat::new(
            ThinkingTypeSeat::refusing_types(
                &[],
                anthropic_disabled_rejection,
                AfterRefusal::Serve,
            ),
            ThinkingReply::WithThinking,
        );
        let router = evidence_router(ANTHROPIC_API_TOML, &seat);

        let (meta, events) =
            dispatch_reading_evidence(&router, adaptive_client_req_forcing_a_tool(), surface).await;

        let bodies = seat.bodies();
        assert_eq!(bodies.len(), 1, "{surface:?}: sent once");
        assert_eq!(
            bodies[0]["tool_choice"]["type"],
            json!("any"),
            "{surface:?}"
        );
        assert!(
            bodies[0].get("thinking").is_none(),
            "{surface:?}: premise: /thinking is absent from the sent body",
        );
        assert!(
            meta.field_repairs.is_empty(),
            "{surface:?}: premise: no repair"
        );
        outcomes.push((
            format!("{surface:?}"),
            thinking_observations(&events).len(),
            resident_thinking(&router).len(),
        ));
    }
    assert_eq!(
        outcomes,
        SURFACES
            .iter()
            .map(|surface| (format!("{surface:?}"), 0, 0))
            .collect::<Vec<_>>(),
        "per surface: (thinking observations, resident thinking entries)",
    );
}

// ---------------------------------------------------------------------------
// What survives a withhold, and the gates the evidence still passes through
// ---------------------------------------------------------------------------

/// The capability keys of the observations a dispatch produced.
fn observed_keys(events: &[crate::router::CapabilityObserveEvent]) -> Vec<String> {
    let mut keys: Vec<String> = events
        .iter()
        .map(|event| event.capability_key.clone())
        .collect();
    keys.sort();
    keys
}

/// A withheld capability takes only itself out of the reply's evidence: the
/// same reply's cache read still verifies prompt caching, which the request
/// did not need to ask for.
#[tokio::test]
async fn an_unrelated_signal_on_a_reply_without_its_thinking_still_verifies() {
    let mut outcomes = Vec::new();
    for surface in SURFACES {
        let seat = EvidenceSeat::replying(
            ThinkingTypeSeat::refusing_types(
                &[],
                anthropic_disabled_rejection,
                AfterRefusal::Serve,
            ),
            ThinkingReply::WithThinking,
            "end_turn",
            true,
        );
        let router = evidence_router(ANTHROPIC_API_TOML, &seat);

        let (_, events) =
            dispatch_reading_evidence(&router, adaptive_client_req_forcing_a_tool(), surface).await;

        assert!(
            seat.bodies()[0].get("thinking").is_none(),
            "{surface:?}: premise: the egress withheld thinking"
        );
        outcomes.push((format!("{surface:?}"), observed_keys(&events)));
    }
    assert_eq!(
        outcomes,
        SURFACES
            .iter()
            .map(|surface| (
                format!("{surface:?}"),
                vec![routectl_core::capability::PROMPT_CACHING.to_string()]
            ))
            .collect::<Vec<_>>(),
        "per surface: the observed capabilities",
    );
}

/// A target whose repaired retry fails hands the fallback the client's own
/// request: the fallback sends disabled thinking, so the thinking it shows
/// verifies nothing, whatever the failed target's retry had asked for.
#[tokio::test]
async fn a_failed_repaired_target_lends_its_request_to_no_later_evidence() {
    for surface in SURFACES {
        let primary = EvidenceSeat::new(
            ThinkingTypeSeat::refusing_types(
                &["disabled"],
                anthropic_disabled_rejection,
                AfterRefusal::Unavailable,
            ),
            ThinkingReply::WithThinking,
        );
        let fallback = EvidenceSeat::new(
            ThinkingTypeSeat::refusing_types(
                &[],
                anthropic_disabled_rejection,
                AfterRefusal::Serve,
            ),
            ThinkingReply::WithThinking,
        );
        let router = evidence_chain(&[Arc::clone(&primary), Arc::clone(&fallback)]);

        let (_, events) = dispatch_reading_evidence(&router, disabled_req(None), surface).await;

        let primary_bodies = primary.bodies();
        assert_eq!(
            primary_bodies.len(),
            2,
            "{surface:?}: refused, then repaired"
        );
        assert_eq!(
            primary_bodies[1]["thinking"],
            json!({"type": "adaptive"}),
            "{surface:?}: premise: the failed retry asked for thinking"
        );
        assert_eq!(
            fallback.bodies()[0]["thinking"],
            json!({"type": "disabled"}),
            "{surface:?}: premise: the fallback sent the client's request"
        );
        assert!(
            thinking_observations(&events).is_empty(),
            "{surface:?}: observed capability keys {:?}",
            observed_keys(&events)
        );
        assert!(resident_thinking(&router).is_empty(), "{surface:?}");
    }
}

/// A router over one anthropic-api [`EvidenceSeat`] per entry, in chain order.
fn evidence_chain(seats: &[Arc<EvidenceSeat>]) -> Router {
    let mut toml_text = String::new();
    for idx in 0..seats.len() {
        toml_text.push_str(&format!("\n[providers.p{idx}]\n{ANTHROPIC_API_TOML}"));
    }
    let mut config: Config = toml::from_str(&toml_text).expect("valid test toml");
    config.retry.max_attempts = 1;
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
                (
                    format!("m{idx}"),
                    Arc::new(ResolvedModel::new(
                        format!("m{idx}"),
                        format!("p{idx}"),
                        Arc::clone(seat) as Arc<dyn Provider>,
                        "upstream",
                    )),
                )
            })
            .collect(),
    );
    router.with_capability_writes_assumed_durable_for_tests()
}

/// The repaired attempt's thinking reaches the detectors only through the
/// clean-stop gate: a reply cut at its token limit, or one the upstream
/// ended as a refusal, verifies nothing even though it shows thinking.
#[tokio::test]
async fn a_repaired_reply_that_did_not_stop_cleanly_verifies_nothing() {
    for stop_reason in ["max_tokens", "refusal"] {
        for surface in SURFACES {
            let seat = EvidenceSeat::replying(
                ThinkingTypeSeat::refusing_types(
                    &["disabled"],
                    anthropic_disabled_rejection,
                    AfterRefusal::Serve,
                ),
                ThinkingReply::WithThinking,
                stop_reason,
                false,
            );
            let router = evidence_router(ANTHROPIC_API_TOML, &seat);

            let events = match surface {
                Surface::Complete => {
                    dispatch_reading_evidence(&router, disabled_req(None), surface)
                        .await
                        .1
                }
                Surface::Stream => stream_events_ignoring_the_read(&router).await,
            };

            assert_eq!(
                seat.bodies()[1]["thinking"],
                json!({"type": "adaptive"}),
                "{stop_reason} {surface:?}: premise: the repaired retry asked for thinking"
            );
            assert!(
                thinking_observations(&events).is_empty(),
                "{stop_reason} {surface:?}: observed capability keys {:?}",
                observed_keys(&events)
            );
            assert!(
                resident_thinking(&router).is_empty(),
                "{stop_reason} {surface:?}"
            );
        }
    }
}

/// Stream [`disabled_req`] to its natural end and settle its evidence,
/// keeping whatever the settlement admitted whether or not it read the fold.
async fn stream_events_ignoring_the_read(
    router: &Router,
) -> Vec<crate::router::CapabilityObserveEvent> {
    let dispatched = router
        .stream_with_options(disabled_req(None), RouterOptions::new())
        .await;
    let mut stream = dispatched
        .result
        .unwrap_or_else(|_| panic!("the stream dispatches"));
    while let Some(item) = stream.next().await {
        assert!(item.is_ok(), "a stream item is an error");
    }
    let evidence = dispatched
        .meta
        .stream_evidence
        .clone()
        .expect("the attempt carries an evidence scope");
    let mut events = Vec::new();
    evidence.settle(
        router,
        crate::router::EvidencePolicy {
            admit_suspect: false,
        },
        &mut events,
    );
    events
}

// ---------------------------------------------------------------------------
// Structured output the egress could not send
// ---------------------------------------------------------------------------

/// A request asking for a JSON-schema response, answered in prose.
fn schema_req(response_format: serde_json::Value) -> ChatRequest {
    let mut req = req_on(ALIAS);
    req.max_tokens = Some(4096);
    req.response_format = Some(response_format);
    req
}

/// Two prose replies to a request whose JSON-schema format the anthropic-api
/// egress could not express (no schema) earn no suspected absence: the
/// upstream was never asked for structured output. The same replies to a
/// well-formed format corroborate the suspect on this harness.
#[tokio::test]
async fn a_structured_output_request_the_egress_dropped_earns_no_suspect() {
    let malformed = json!({"type": "json_schema", "json_schema": {"name": "r"}});
    let well_formed = json!({"type": "json_schema", "json_schema": {
        "name": "r", "schema": {"type": "object", "properties": {}, "required": ["name"]},
    }});
    for (name, format, sent, suspects) in [
        ("dropped format", malformed, false, 0),
        ("sent format (control)", well_formed, true, 1),
    ] {
        let seat = EvidenceSeat::new(
            ThinkingTypeSeat::refusing_types(
                &[],
                anthropic_disabled_rejection,
                AfterRefusal::Serve,
            ),
            ThinkingReply::TextOnly,
        );
        let router = evidence_router(ANTHROPIC_API_TOML, &seat);
        let mut events = Vec::new();

        for _ in 0..2 {
            let (_, dispatched) =
                dispatch_reading_evidence(&router, schema_req(format.clone()), Surface::Complete)
                    .await;
            events.extend(dispatched);
        }

        for body in seat.bodies() {
            assert_eq!(
                body.pointer("/output_config/format").is_some(),
                sent,
                "{name}: premise: /output_config/format present"
            );
        }
        let structured: Vec<_> = events
            .iter()
            .filter(|event| event.capability_key == routectl_core::capability::STRUCTURED_OUTPUT)
            .collect();
        // The pending first reply and the corroborating second both ride out.
        assert_eq!(
            structured.len(),
            2 * suspects,
            "{name}: structured-output events"
        );
        let resident = router
            .learned_capability_snapshot()
            .into_iter()
            .filter(|entry| entry.feature_key == routectl_core::capability::STRUCTURED_OUTPUT)
            .count();
        assert_eq!(
            resident, suspects,
            "{name}: resident structured-output entries"
        );
    }
}
