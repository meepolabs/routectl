// Two eligible Converse seats on one alias, with a ceiling learned and
// acknowledged on the preferred seat only: which seat each later request is
// dialed on first, the limit each seat receives, and which seat serves.
// An `include!`d FRAGMENT of the `converse_ceiling` module in
// `field_repair_ceiling_tests.rs`.

/// A seat that appends its nickname to a dial log shared by every seat on the
/// alias, then answers as the wrapped Converse seat does.
struct LoggedSeat {
    nickname: &'static str,
    inner: Arc<ConverseSeat>,
    dials: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait::async_trait]
impl Provider for LoggedSeat {
    fn id(&self) -> &'static str {
        "converse-seat"
    }
    fn normalize_request(&self, req: &ChatRequest) -> Result<serde_json::Value> {
        self.inner.normalize_request(req)
    }
    fn normalize_response(&self, raw: serde_json::Value) -> Result<ChatResponse> {
        self.inner.normalize_response(raw)
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.dials.lock().push(self.nickname);
        self.inner.complete(req).await
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.dials.lock().push(self.nickname);
        self.inner.stream(req).await
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.dials.lock().push(self.nickname);
        self.inner.count_tokens(req).await
    }
}

const PREFERRED: &str = "m0";
const FALLBACK: &str = "m1";

/// The upstream model ids of the preferred and fallback seats.
const WIRES: [&str; 2] = ["wire-0", "wire-1"];

/// Upstream ids of the Anthropic family, which the token-count walk admits.
const COUNTING_WIRES: [&str; 2] = ["anthropic.zz-0", "anthropic.zz-1"];

/// The preferred seat, the fallback seat, the router walking them in that
/// order, and the dial log both seats write to.
struct OrderedPair {
    preferred: Arc<ConverseSeat>,
    fallback: Arc<ConverseSeat>,
    router: Router,
    dials: Arc<Mutex<Vec<&'static str>>>,
    upstreams: [&'static str; 2],
}

impl OrderedPair {
    fn new(preferred: Seat, fallback: Seat) -> Self {
        Self::of(ConverseSeat::new(preferred), ConverseSeat::new(fallback))
    }

    /// [`Self::new`] on upstreams the token-count walk can dial.
    fn counting(preferred: Seat, fallback: Seat) -> Self {
        Self::on(
            COUNTING_WIRES,
            ConverseSeat::new(preferred),
            ConverseSeat::new(fallback),
        )
    }

    fn of(preferred: Arc<ConverseSeat>, fallback: Arc<ConverseSeat>) -> Self {
        Self::on(WIRES, preferred, fallback)
    }

    fn on(
        upstreams: [&'static str; 2],
        preferred: Arc<ConverseSeat>,
        fallback: Arc<ConverseSeat>,
    ) -> Self {
        let dials = Arc::new(Mutex::new(Vec::new()));
        let mut router = converse_router(&[&preferred, &fallback]);
        router.install_resolved_models(Self::models_on(upstreams, &preferred, &fallback, &dials));
        Self {
            preferred,
            fallback,
            router,
            dials,
            upstreams,
        }
    }

    fn models(
        preferred: &Arc<ConverseSeat>,
        fallback: &Arc<ConverseSeat>,
        dials: &Arc<Mutex<Vec<&'static str>>>,
    ) -> BTreeMap<String, Arc<ResolvedModel>> {
        Self::models_on(WIRES, preferred, fallback, dials)
    }

    fn models_on(
        upstreams: [&'static str; 2],
        preferred: &Arc<ConverseSeat>,
        fallback: &Arc<ConverseSeat>,
        dials: &Arc<Mutex<Vec<&'static str>>>,
    ) -> BTreeMap<String, Arc<ResolvedModel>> {
        [
            (PREFERRED, preferred, upstreams[0]),
            (FALLBACK, fallback, upstreams[1]),
        ]
        .into_iter()
        .map(|(nickname, seat, upstream)| {
            let logged: Arc<dyn Provider> = Arc::new(LoggedSeat {
                nickname,
                inner: Arc::clone(seat),
                dials: Arc::clone(dials),
            });
            (
                nickname.to_string(),
                Arc::new(ResolvedModel::new(
                    nickname,
                    "p0",
                    logged,
                    upstream.to_string(),
                )),
            )
        })
        .collect()
    }

    /// Replace the preferred seat on the same lane, keeping every learned
    /// verdict the router holds for that lane.
    fn swap_preferred(&mut self, preferred: Seat) {
        self.preferred = ConverseSeat::new(preferred);
        let models = Self::models_on(self.upstreams, &self.preferred, &self.fallback, &self.dials);
        self.router.install_resolved_models(models);
    }

    /// Learn and acknowledge the ceiling on the preferred seat, then clear
    /// the dial log so later assertions read only the request under test.
    async fn learn_on_preferred(&self) -> crate::router::CapabilityLearnEvent {
        let event = learn_and_acknowledge(&self.router).await;
        assert_eq!(
            *self.dials.lock(),
            vec![PREFERRED, PREFERRED],
            "premise: the learning request stayed on the preferred seat",
        );
        assert!(
            self.fallback.sent_limits().is_empty(),
            "premise: the fallback learned nothing"
        );
        assert_eq!(
            self.router
                .field_verdicts()
                .verdict_value(&event_key(&event), event.incarnation),
            Some(crate::VerdictValue::Ceiling(NAMED_LIMIT)),
            "premise: the preferred lane holds the ceiling",
        );
        let stored: Vec<(String, String)> = self
            .router
            .learned_capability_snapshot()
            .into_iter()
            .map(|entry| (entry.state_key, entry.feature_key))
            .collect();
        assert_eq!(
            stored,
            vec![(event.state_key.clone(), event.capability_key.clone())],
            "premise: one learned row, on the preferred lane only",
        );
        assert!(
            event.state_key.ends_with(self.upstreams[0]),
            "premise: preferred lane"
        );
        self.dials.lock().clear();
        event
    }

    fn dials(&self) -> Vec<&'static str> {
        self.dials.lock().clone()
    }
}

/// The client request under test: an explicit limit, or none at all.
fn limit_req(limit: Option<u32>) -> ChatRequest {
    let mut req = client_req(limit.unwrap_or(CLIENT_MAX_TOKENS));
    if limit.is_none() {
        req.max_tokens = None;
        req.routectl_internal.ingress_wire = None;
    }
    req
}

/// The pre-flight decision planned for the target `nickname`, if that target
/// was planned at all.
fn preflight_reason_on(meta: &crate::router::DispatchMeta, nickname: &str) -> Option<&'static str> {
    meta.field_preflight
        .iter()
        .find(|record| record.field_path == Some("max_tokens") && record.state_key == nickname)
        .map(|record| record.reason)
}

/// What one request did on the pair: the dial order, which seat served, the
/// limit each seat received for this request alone, and the pre-flight
/// decision recorded for each lane.
#[derive(Debug, PartialEq, Eq)]
struct Observed {
    served: bool,
    dials: Vec<&'static str>,
    served_model: Option<String>,
    preferred_sent: Vec<serde_json::Value>,
    fallback_sent: Vec<serde_json::Value>,
    preferred_preflight: Option<&'static str>,
    fallback_preflight: Option<&'static str>,
    reactive_repairs: usize,
}

/// Dispatch `limit` on the pair and observe only what this request did.
async fn observe(pair: &OrderedPair, stream: bool, limit: Option<u32>) -> Observed {
    let preferred_before = pair.preferred.sent_limits().len();
    let fallback_before = pair.fallback.sent_limits().len();
    let (meta, served) = dispatch(&pair.router, stream, limit_req(limit)).await;
    Observed {
        served,
        dials: pair.dials(),
        served_model: meta.served_model.clone(),
        preferred_sent: pair.preferred.sent_limits().split_off(preferred_before),
        fallback_sent: pair.fallback.sent_limits().split_off(fallback_before),
        preferred_preflight: preflight_reason_on(&meta, PREFERRED),
        fallback_preflight: preflight_reason_on(&meta, FALLBACK),
        reactive_repairs: meta.field_repairs.len(),
    }
}

/// A limit at or below the preferred seat's learned ceiling fits it, so the
/// ceiling alone leaves the preferred seat first: it is dialed once with the
/// client's limit unchanged and serves, and the fallback is never dialed.
#[tokio::test]
async fn a_limit_within_the_preferred_seats_ceiling_keeps_it_first() {
    // (row, client limit)
    let rows = [("below", 4096), ("equal", NAMED_LIMIT)];
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for stream in [false, true] {
        for (row, limit) in rows {
            // Arrange
            let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
            pair.learn_on_preferred().await;

            // Act
            observed.push((row, stream, observe(&pair, stream, Some(limit)).await));

            expected.push((
                row,
                stream,
                Observed {
                    served: true,
                    dials: vec![PREFERRED],
                    served_model: Some(PREFERRED.to_string()),
                    preferred_sent: vec![json!(limit)],
                    fallback_sent: Vec::new(),
                    preferred_preflight: Some(
                        crate::router::field_preflight::FIELD_PREFLIGHT_WITHIN_CEILING,
                    ),
                    fallback_preflight: None,
                    reactive_repairs: 0,
                },
            ));
        }
    }

    // Assert
    assert_eq!(observed, expected);
}

/// Twin with no ceiling learned: the same pair and the same limits keep the
/// configured order, so any order change above is the learned ceiling's.
#[tokio::test]
async fn with_no_learned_ceiling_the_preferred_seat_serves_first() {
    for stream in [false, true] {
        for limit in [4096, NAMED_LIMIT] {
            // Arrange
            let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);

            // Act
            let seen = observe(&pair, stream, Some(limit)).await;

            // Assert
            let case = format!("limit={limit} stream={stream}");
            assert!(seen.served, "{case}");
            assert_eq!(seen.dials, vec![PREFERRED], "{case}");
            assert_eq!(seen.served_model.as_deref(), Some(PREFERRED), "{case}");
            assert_eq!(seen.preferred_sent, vec![json!(limit)], "{case}");
            assert!(seen.fallback_sent.is_empty(), "{case}");
        }
    }
}

/// Twin of the case above on the same learned state: an omitted limit
/// carries no limit field, keeps the preferred seat first, and adds no limit.
#[tokio::test]
async fn an_omitted_limit_keeps_the_preferred_seat_first_after_its_ceiling_is_learned() {
    for stream in [false, true] {
        // Arrange
        let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
        let event = pair.learn_on_preferred().await;

        // Act
        let (meta, served) = dispatch(&pair.router, stream, limit_req(None)).await;

        // Assert
        assert!(served, "stream={stream}");
        assert_eq!(pair.dials(), vec![PREFERRED], "stream={stream}: dial order");
        assert_eq!(
            meta.served_model.as_deref(),
            Some(PREFERRED),
            "stream={stream}"
        );
        let bodies = pair.preferred.bodies();
        assert!(
            bodies
                .last()
                .is_some_and(|body| body["inferenceConfig"].get("maxTokens").is_none()),
            "stream={stream}: an omitted limit stays omitted",
        );
        assert!(pair.fallback.sent_limits().is_empty(), "stream={stream}");
        assert!(
            pair.router.field_verdicts().preflight_eligible(
                &event_key(&event),
                pair.router.registry_generation(),
                std::time::Instant::now(),
            ),
            "stream={stream}: the ceiling is still resident and acting",
        );
    }
}

/// A limit above the preferred seat's learned ceiling is a request the
/// ceiling applies to: the preferred seat is moved behind the fallback, which
/// receives the client's limit and serves.
#[tokio::test]
async fn a_limit_above_the_preferred_seats_ceiling_is_served_by_the_fallback() {
    const ABOVE: u32 = 16_384;
    for stream in [false, true] {
        // Arrange
        let pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
        pair.learn_on_preferred().await;

        // Act
        let (meta, served) = dispatch(&pair.router, stream, limit_req(Some(ABOVE))).await;

        // Assert
        assert!(served, "stream={stream}");
        assert_eq!(pair.dials(), vec![FALLBACK], "stream={stream}: dial order");
        assert_eq!(
            meta.served_model.as_deref(),
            Some(FALLBACK),
            "stream={stream}"
        );
        assert_eq!(
            pair.fallback.sent_limits(),
            vec![json!(ABOVE)],
            "stream={stream}: the fallback receives the client's limit",
        );
        assert_eq!(
            pair.preferred.sent_limits().len(),
            2,
            "stream={stream}: the preferred seat saw only the learning pair",
        );
    }
}

/// A preferred seat that fails on its own (a 503 at any limit it accepts)
/// after its ceiling is learned: a limit within the ceiling still dials it
/// first, with the client's limit, and the fallback serves only after it fails.
#[tokio::test]
async fn a_failing_preferred_seat_within_its_ceiling_is_tried_before_the_fallback() {
    const BELOW: u32 = 4096;
    // Arrange
    let mut pair = OrderedPair::new(Seat::CapsThenServes, Seat::ServesAll);
    pair.learn_on_preferred().await;
    pair.swap_preferred(Seat::CapsThenUnavailable);

    // Act
    let (meta, served) = dispatch(&pair.router, false, limit_req(Some(BELOW))).await;

    // Assert
    assert!(served, "the fallback serves");
    assert_eq!(pair.dials(), vec![PREFERRED, FALLBACK], "dial order");
    assert_eq!(pair.preferred.sent_limits(), vec![json!(BELOW)]);
    assert_eq!(pair.fallback.sent_limits(), vec![json!(BELOW)]);
    assert_eq!(meta.served_model.as_deref(), Some(FALLBACK));
}

/// Above the ceiling with a fallback that is unavailable at any limit: the
/// demoted preferred seat is still reached after the fallback fails, and
/// pre-flight lowers the limit to its ceiling before sending.
#[tokio::test]
async fn a_limit_above_the_ceiling_reaches_the_preferred_seat_at_its_ceiling_after_the_fallback_fails()
 {
    const ABOVE: u32 = 16_384;
    // Arrange: a fallback whose model enforces no limit this test reaches.
    let unavailable = ConverseSeat::naming(Seat::CapsThenUnavailable, u32::MAX);
    let pair = OrderedPair::of(ConverseSeat::new(Seat::CapsThenServes), unavailable);
    pair.learn_on_preferred().await;

    // Act
    let seen = observe(&pair, false, Some(ABOVE)).await;

    // Assert
    assert!(seen.served, "the preferred seat serves at its ceiling");
    assert_eq!(seen.dials, vec![FALLBACK, PREFERRED], "dial order");
    assert_eq!(seen.served_model.as_deref(), Some(PREFERRED));
    assert_eq!(seen.fallback_sent, vec![json!(ABOVE)]);
    assert_eq!(seen.preferred_sent, vec![json!(NAMED_LIMIT)]);
    assert_eq!(
        seen.preferred_preflight,
        Some(crate::router::field_preflight::FIELD_PREFLIGHT_ACTION_CEILING),
    );
    assert_eq!(seen.reactive_repairs, 0);
}
