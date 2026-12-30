//! An upstream reply's cache-read count from its wire bytes to the persisted
//! `cache_read` column, on every provider adapter, complete and streamed, and
//! what the readers of that column make of it: the cache-hit share of a sliced
//! query and the cache-ignore report. The cache-write count of a stream that
//! states usage twice is followed the same way. Loopback upstreams, synthetic replies
//! and scratch ledgers only.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use aws_smithy_types::event_stream::{Header, HeaderValue as FrameValue, Message};
use axum::body::{Bytes, to_bytes};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_providers::openai_responses::AuthKind;
use routectl_router::{
    AliasValue, CURRENT_CONFIG_VERSION, CacheCapability, Config, ModelEntry, ProviderEntry,
    ResolvedModel, Router, parse_config,
};
use routectl_usage::test_support::start_writer;
use routectl_usage::{
    CHANNEL_CAPACITY, GroupDim, QuerySpec, RowCost, UsageDb, UsageHandle, UsageWriter,
};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ingress_handle;
use super::opening_rig::session_headers;
use crate::cache_ignore::{LaneVerdict, cache_ignore_report};
use crate::handlers::usage_capture::epoch_ms_now;
use crate::ingress::IngressAdapter;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;

const ALIAS: &str = "a";
const NICKNAME: &str = "m";
/// Uncached input of every reply; the whole prompt is this plus the count.
const INPUT: u32 = 100;
const HIT: u32 = 40;
const COUNTS: [(&str, Option<u32>); 3] = [("absent", None), ("zero", Some(0)), ("hit", Some(HIT))];
const LANDING_BUDGET: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq)]
enum Lane {
    Anthropic,
    Invoke,
    Converse,
    Gemini,
    Responses,
    Chat,
}

const LANES: [Lane; 6] = [
    Lane::Anthropic,
    Lane::Invoke,
    Lane::Converse,
    Lane::Gemini,
    Lane::Responses,
    Lane::Chat,
];

/// The lanes whose stream states usage twice, on its opener and at its close.
const TWO_REPORT_LANES: [Lane; 2] = [Lane::Anthropic, Lane::Invoke];

impl Lane {
    const fn provider(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Invoke => "invoke",
            Self::Converse => "converse",
            Self::Gemini => "gemini",
            Self::Responses => "responses",
            Self::Chat => "chat",
        }
    }
}

// ---------------------------------------------------------- upstream replies

const SSE: &str = "text/event-stream";
const FRAMES: &str = "application/vnd.amazon.eventstream";

fn with_count(mut usage: Value, key: &str, count: Option<u32>) -> Value {
    if let Some(n) = count {
        usage[key] = json!(n);
    }
    usage
}

fn usage(lane: Lane, count: Option<u32>) -> Value {
    let prompt = INPUT + count.unwrap_or(0);
    match lane {
        Lane::Anthropic | Lane::Invoke => with_count(
            json!({"input_tokens": INPUT, "output_tokens": 7}),
            "cache_read_input_tokens",
            count,
        ),
        Lane::Converse => with_count(
            json!({"inputTokens": INPUT, "outputTokens": 7}),
            "cacheReadInputTokens",
            count,
        ),
        Lane::Gemini => with_count(
            json!({"promptTokenCount": prompt, "candidatesTokenCount": 7}),
            "cachedContentTokenCount",
            count,
        ),
        Lane::Responses => json!({"input_tokens": prompt, "output_tokens": 7,
            "total_tokens": prompt + 7,
            "input_tokens_details": with_count(json!({}), "cached_tokens", count)}),
        Lane::Chat => json!({"prompt_tokens": prompt, "completion_tokens": 7,
            "total_tokens": prompt + 7,
            "prompt_tokens_details": with_count(json!({}), "cached_tokens", count)}),
    }
}

fn complete_body(lane: Lane, count: Option<u32>) -> Value {
    let usage = usage(lane, count);
    match lane {
        Lane::Anthropic | Lane::Invoke => json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "u",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "stop_sequence": null, "usage": usage}),
        Lane::Converse => json!({
            "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
            "stopReason": "end_turn", "usage": usage}),
        Lane::Gemini => json!({
            "candidates": [{"content": {"parts": [{"text": "ok"}], "role": "model"},
                            "finishReason": "STOP", "index": 0}],
            "usageMetadata": usage, "modelVersion": "u", "responseId": "r"}),
        Lane::Responses => json!({
            "id": "resp_1", "object": "response", "status": "completed", "model": "u",
            "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                        "status": "completed",
                        "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
            "usage": usage}),
        Lane::Chat => json!({
            "id": "c1", "object": "chat.completion", "created": 1, "model": "u",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                         "finish_reason": "stop"}],
            "usage": usage}),
    }
}

/// An Anthropic-shape stream stating `opening` usage and then each of
/// `closings`, in `lane`'s own framing.
fn anthropic_stream(lane: Lane, opening: &Value, closings: &[Value]) -> (&'static str, Vec<u8>) {
    let mut events = vec![
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "u", "content": [],
            "stop_reason": null, "stop_sequence": null, "usage": opening}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
    ];
    events.extend(closings.iter().map(|usage| {
        json!({"type": "message_delta",
               "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": usage})
    }));
    events.push(json!({"type": "message_stop"}));
    if lane == Lane::Invoke {
        let frames = events
            .iter()
            .flat_map(|e| frame("chunk", &json!({"bytes": STANDARD.encode(e.to_string())})))
            .collect();
        (FRAMES, frames)
    } else {
        (SSE, sse(&events).into_bytes())
    }
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|data| match data["type"].as_str() {
            Some(name) => format!("event: {name}\ndata: {data}\n\n"),
            None => format!("data: {data}\n\n"),
        })
        .collect()
}

fn frame(event_type: &str, payload: &Value) -> Vec<u8> {
    let string = |s: &str| FrameValue::String(s.to_string().into());
    let message = Message::new(Bytes::from(payload.to_string()))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string(event_type)));
    let mut wire = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut wire).expect("frame encodes");
    wire
}

fn stream_reply(lane: Lane, count: Option<u32>) -> (&'static str, Vec<u8>) {
    match lane {
        Lane::Anthropic | Lane::Invoke => {
            anthropic_stream(lane, &usage(lane, count), &[json!({"output_tokens": 7})])
        }
        Lane::Converse => {
            let frames = [
                frame("messageStart", &json!({"role": "assistant"})),
                frame(
                    "contentBlockDelta",
                    &json!({"contentBlockIndex": 0, "delta": {"text": "ok"}}),
                ),
                frame("messageStop", &json!({"stopReason": "end_turn"})),
                frame("metadata", &json!({"usage": usage(lane, count)})),
            ]
            .concat();
            (FRAMES, frames)
        }
        Lane::Gemini => (SSE, sse(&[complete_body(lane, count)]).into_bytes()),
        Lane::Responses => {
            let events = [
                json!({"type": "response.created", "response": {"id": "resp_1", "model": "u"}}),
                json!({"type": "response.output_item.added", "output_index": 0,
                       "item": {"type": "message", "id": "msg_1", "role": "assistant",
                                "content": []}}),
                json!({"type": "response.output_text.delta", "output_index": 0,
                       "item_id": "msg_1", "content_index": 0, "delta": "ok"}),
                json!({"type": "response.completed", "response": complete_body(lane, count)}),
            ];
            (SSE, sse(&events).into_bytes())
        }
        Lane::Chat => {
            let head = json!({"id": "c1", "object": "chat.completion.chunk", "created": 1,
                "model": "u", "choices": [{"index": 0,
                    "delta": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]});
            let tail = json!({"id": "c1", "object": "chat.completion.chunk", "created": 1,
                "model": "u", "choices": [], "usage": usage(lane, count)});
            let body = format!("{}data: [DONE]\n\n", sse(&[head, tail]));
            (SSE, body.into_bytes())
        }
    }
}

fn streamed((content_type, body): (&'static str, Vec<u8>)) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body, content_type)
}

// ------------------------------------------------------------------ routers

async fn router(lane: Lane, base: &str) -> (Router, Arc<Config>) {
    let provider = lane.provider();
    let secret = || crate::test_secret::file_ref("k");
    let entry = match lane {
        Lane::Invoke => return bedrock_router(provider, BedrockApiShape::Invoke, base).await,
        Lane::Converse => return bedrock_router(provider, BedrockApiShape::Converse, base).await,
        Lane::Anthropic => {
            let mut entry = ProviderEntry::anthropic_api(secret()).with_base_url(base);
            // A custom base URL is otherwise taken not to report cache hits.
            entry.cache_capability = Some(CacheCapability::new(true, true));
            entry
        }
        Lane::Gemini => ProviderEntry::gemini(secret()).with_base_url(base),
        Lane::Responses => ProviderEntry::openai_responses(secret())
            .with_openai_responses_auth_kind(AuthKind::ApiKey)
            .with_openai_responses_base_url(base),
        Lane::Chat => ProviderEntry::openai_compat(base, secret()),
    };
    let config = Arc::new(Config {
        providers: BTreeMap::from([(provider.to_string(), entry)]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(provider, "u"))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.into()))]),
        ..Default::default()
    });
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let router = crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::clone(&config),
        Arc::new(routectl_auth::MemoryStore::new()),
        cookies.path().join("cookies.json"),
        false,
    )
    .await
    .expect("router builds");
    (router, config)
}

/// A real Bedrock provider whose transport is aimed at `origin`.
async fn bedrock_router(
    provider: &str,
    api_shape: BedrockApiShape,
    origin: &str,
) -> (Router, Arc<Config>) {
    const REGION: &str = "us-east-1";
    const MODEL: &str = "us.anthropic.claude-sonnet-4-5";
    let key = "synthetic-key".to_string();
    let format = match api_shape {
        BedrockApiShape::Invoke => "bedrock-invoke",
        BedrockApiShape::Converse => "bedrock-converse",
        other => panic!("no format for {other:?}"),
    };
    let config = parse_config(&format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.{provider}]\n\
         format = \"{format}\"\n\
         cloud = {{ name = \"aws\", region = \"{REGION}\" }}\n\
         credential = \"{}\"\n\
         auth = \"bearer\"\n\
         [models.{NICKNAME}]\n\
         provider = \"{provider}\"\n\
         upstream = \"{MODEL}\"\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n",
        crate::test_secret::file_ref(&key),
    ))
    .expect("bedrock config parses");
    let creds = BedrockCreds::BearerKey { key };
    let resolved = auth::resolve(&creds, REGION).await.expect("creds resolve");
    let bedrock = BedrockProvider::new(
        BedrockConfig {
            id: format!("bedrock:{provider}"),
            region: REGION.into(),
            model_id: MODEL.into(),
            api_shape,
            creds,
            user_agent: None,
            header_extras: Vec::new(),
        },
        resolved,
    )
    .expect("provider builds")
    .with_runtime_origin_for_tests(origin);
    let config = Arc::new(config);
    let mut router = Router::new(Arc::clone(&config));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            provider,
            Arc::new(bedrock),
            MODEL,
        )),
    )]));
    (router, config)
}

// ---------------------------------------------------------------------- rig

struct Ledger {
    usage: UsageHandle,
    /// Held so the writer keeps running; behind a lock only so futures
    /// borrowing the ledger stay `Send`.
    _writer: parking_lot::Mutex<UsageWriter>,
    dir: tempfile::TempDir,
}

impl Ledger {
    fn start() -> Self {
        let dir = tempfile::tempdir().expect("ledger dir");
        let (usage, writer) = start_writer(dir.path().join("usage.db"), CHANNEL_CAPACITY, 0);
        Self {
            usage,
            _writer: parking_lot::Mutex::new(writer),
            dir,
        }
    }

    /// The ledger once `rows` rows have landed.
    async fn read(&self, rows: u64) -> UsageDb {
        let deadline = Instant::now() + LANDING_BUDGET;
        while self.usage.counters().persisted() < rows {
            assert!(Instant::now() < deadline, "{rows} rows never landed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        routectl_usage::open(self.dir.path().join("usage.db")).expect("open ledger")
    }
}

/// One lane's upstream and a daemon state routing to it alone.
struct Daemon {
    upstream: MockServer,
    state: Arc<AppState>,
    config: Arc<Config>,
}

impl Daemon {
    async fn start(lane: Lane, ledger: &Ledger) -> Self {
        let upstream = MockServer::start().await;
        let (router, config) = router(lane, &upstream.uri()).await;
        let swap = Arc::new(ArcSwap::from_pointee(router));
        Self {
            upstream,
            state: AppState::for_test_with_usage(swap, ledger.usage.clone()),
            config,
        }
    }

    /// One turn answered with `reply`, recorded under `id`.
    async fn turn<A: IngressAdapter + 'static>(
        &self,
        ingress: A,
        body: &Value,
        reply: ResponseTemplate,
        id: &str,
    ) {
        self.upstream.reset().await;
        Mock::given(method("POST"))
            .respond_with(reply)
            .mount(&self.upstream)
            .await;
        let response = Box::pin(ingress_handle(
            Arc::clone(&self.state),
            session_headers(Some("session-1")),
            Some(RequestId(id.to_string())),
            Ok(Bytes::from(body.to_string())),
            ingress,
        ))
        .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("client body");
        let text = String::from_utf8_lossy(&bytes);
        assert!(status.is_success(), "{id}: {status} {text}");
    }
}

fn chat_body(stream: bool) -> Value {
    json!({"model": ALIAS, "max_tokens": 16, "stream": stream,
           "messages": [{"role": "user", "content": "hi"}]})
}

/// `(outcome, input_tokens, cache_read)` by request id.
type Rows = BTreeMap<String, (String, Option<i64>, Option<i64>)>;

fn persisted(db: &UsageDb) -> Rows {
    db.conn()
        .prepare("SELECT request_id, outcome, input_tokens, cache_read FROM requests")
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// Each provider's request count and cache-hit share over the whole ledger.
fn shares(db: &mut UsageDb) -> BTreeMap<String, (i64, Option<f64>)> {
    let spec = QuerySpec {
        from_ms: 0,
        to_ms: epoch_ms_now() + 1,
        group_by: GroupDim::Provider,
        alias_filter: None,
        provider_filter: None,
        model_filter: None,
        bucket: None,
    };
    let deadline = Instant::now() + Duration::from_mins(1);
    routectl_usage::query(db, &spec, |_| RowCost::Unpriced(Vec::new()), deadline)
        .expect("query")
        .groups
        .into_iter()
        .map(|g| (g.label, (g.metrics.requests, g.metrics.cache_hit_pct)))
        .collect()
}

// -------------------------------------------------------------------- tests

#[tokio::test]
async fn each_adapters_cache_read_reaches_the_ledger_and_the_cache_hit_share() {
    // Arrange
    let ledger = Ledger::start();
    let mut want = Rows::new();

    // Act
    for lane in LANES {
        let daemon = Daemon::start(lane, &ledger).await;
        for (count_name, count) in COUNTS {
            for (mode, stream) in [("complete", false), ("stream", true)] {
                // The Responses provider asks its upstream for a stream even
                // when the client did not.
                let reply = if stream || lane == Lane::Responses {
                    streamed(stream_reply(lane, count))
                } else {
                    ResponseTemplate::new(200).set_body_json(complete_body(lane, count))
                };
                let id = format!("{}-{mode}-{count_name}", lane.provider());
                daemon
                    .turn(OpenAiIngress, &chat_body(stream), reply, &id)
                    .await;
                let row = ("ok".into(), Some(INPUT.into()), count.map(i64::from));
                want.insert(id, row);
            }
        }
    }
    let mut db = ledger.read(36).await;

    // Assert: the columns.
    assert_eq!(want.len(), 36);
    assert_eq!(persisted(&db), want);

    // Assert: the share, with the streamed rows moved eight days back so the
    // query reads the two halves of every group in different slices. Each
    // provider reported two zeros and two hits: 80 / (4 * 100 + 80).
    const WANT_SHARE: f64 = 80.0 / 480.0 * 100.0;
    db.conn()
        .execute(
            "UPDATE requests SET ts_start = ts_start - 691200000 WHERE stream = 1",
            [],
        )
        .expect("spread the window");
    let shares = shares(&mut db);
    assert_eq!(shares.len(), LANES.len());
    for lane in LANES {
        let (requests, share) = shares[lane.provider()];
        let share = share.expect("a share");
        assert_eq!(requests, 6, "{}", lane.provider());
        assert!(
            (share - WANT_SHARE).abs() < 1e-9,
            "{}: {share}",
            lane.provider()
        );
    }
}

/// No positive count is no evidence of a prompt, so the zero read is kept
/// beside an unknown input.
#[tokio::test]
async fn a_stream_whose_input_counts_are_all_zero_records_the_zero_read_and_no_input() {
    // Arrange
    let zeros = json!({"input_tokens": 0, "output_tokens": 7,
        "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0});
    let closings = [
        ("output only", json!({"output_tokens": 7})),
        ("zeros restated", zeros.clone()),
    ];
    let ledger = Ledger::start();
    let mut want = Rows::new();

    // Act
    for lane in TWO_REPORT_LANES {
        let daemon = Daemon::start(lane, &ledger).await;
        for (name, closing) in &closings {
            let id = format!("{}, {name}", lane.provider());
            let reply = streamed(anthropic_stream(
                lane,
                &zeros,
                std::slice::from_ref(closing),
            ));
            daemon
                .turn(OpenAiIngress, &chat_body(true), reply, &id)
                .await;
            want.insert(id, ("ok".into(), None, Some(0)));
        }
    }
    let db = ledger.read(4).await;

    // Assert
    assert_eq!(persisted(&db), want);
}

/// `(input_tokens, cache_write_tokens, cache_write_lifetimes)` by request id.
type WriteRows = BTreeMap<String, (Option<i64>, Option<i64>, Option<String>)>;

fn persisted_writes(db: &UsageDb) -> WriteRows {
    db.conn()
        .prepare(
            "SELECT request_id, input_tokens, cache_write_tokens, cache_write_lifetimes \
             FROM requests",
        )
        .expect("prepare")
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

#[tokio::test]
async fn a_streams_zero_write_is_stored_and_never_replaces_a_stored_write() {
    // Arrange
    let bare = json!({"input_tokens": 100, "output_tokens": 1});
    let opens_zero = json!({"input_tokens": 100, "output_tokens": 1,
        "cache_creation_input_tokens": 0});
    let output_only = json!({"output_tokens": 7});
    let zero = json!({"output_tokens": 7, "cache_creation_input_tokens": 0});
    let positive = json!({"output_tokens": 7, "cache_creation_input_tokens": 50});
    let split =
        |n: u32| json!({"output_tokens": 7, "cache_creation": {"ephemeral_5m_input_tokens": n}});
    let split_opening = json!({"input_tokens": 100, "output_tokens": 1,
        "cache_creation": {"ephemeral_5m_input_tokens": 50}});
    // (case, opening usage, closing usages, the stored row)
    let cases = [
        ("none", &bare, vec![output_only.clone()], (100, None, None)),
        (
            "opening",
            &opens_zero,
            vec![output_only],
            (100, Some(0), None),
        ),
        ("closing", &bare, vec![zero.clone()], (100, Some(0), None)),
        (
            "after a write",
            &bare,
            vec![positive, zero.clone()],
            (50, Some(50), None),
        ),
        (
            "beside a split",
            &split_opening,
            vec![zero.clone()],
            (50, Some(50), Some(r#"{"300":50}"#)),
        ),
        (
            "after a split",
            &bare,
            vec![split(50), zero.clone()],
            (50, Some(50), Some(r#"{"300":50}"#)),
        ),
        (
            "after a zero split",
            &bare,
            vec![split(0), zero],
            (100, Some(0), Some(r#"{"300":0}"#)),
        ),
    ];
    let ledger = Ledger::start();
    let mut want = WriteRows::new();

    // Act
    for lane in TWO_REPORT_LANES {
        let daemon = Daemon::start(lane, &ledger).await;
        for (name, opening, closings, (input, write, lifetimes)) in &cases {
            let id = format!("{}, {name}", lane.provider());
            let reply = streamed(anthropic_stream(lane, opening, closings));
            daemon
                .turn(OpenAiIngress, &chat_body(true), reply, &id)
                .await;
            want.insert(id, (Some(*input), *write, lifetimes.map(str::to_owned)));
        }
    }
    let db = ledger.read(14).await;

    // Assert
    assert_eq!(persisted_writes(&db), want);
}

#[tokio::test]
async fn the_cache_ignore_report_counts_a_streamed_zero_read_and_skips_a_missing_one() {
    // Arrange: four turns of one session over one prefix, so three follow
    // another inside the cache lifetime. (case, opening usage, closing usage,
    // the lane's verdict, evidence turns and active turns).
    const TURNS: u64 = 4;
    let output_only = json!({"output_tokens": 7});
    let zeros = json!({"input_tokens": 5000, "output_tokens": 7,
        "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0});
    let cases = [
        (
            "zero read beside a write",
            json!({"input_tokens": 5000, "output_tokens": 1,
                "cache_creation_input_tokens": 300, "cache_read_input_tokens": 0}),
            &output_only,
            Some((LaneVerdict::Clear, 0, 3)),
        ),
        (
            "zero read beside a stated zero write",
            zeros.clone(),
            &zeros,
            Some((LaneVerdict::Ignoring, 3, 0)),
        ),
        (
            "zero read beside a zero write only the opening states",
            zeros.clone(),
            &output_only,
            Some((LaneVerdict::Ignoring, 3, 0)),
        ),
        (
            "no read reported beside a write",
            json!({"input_tokens": 5000, "output_tokens": 1,
                "cache_creation_input_tokens": 300}),
            &output_only,
            None,
        ),
    ];
    let body = json!({"model": ALIAS, "max_tokens": 16, "stream": true,
        "system": [{"type": "text", "text": "s", "cache_control": {"type": "ephemeral"}}],
        "messages": [{"role": "user", "content": "hi"}]});

    for lane in TWO_REPORT_LANES {
        for (name, opening, closing, want) in &cases {
            let at = format!("{}, {name}", lane.provider());
            let ledger = Ledger::start();
            let daemon = Daemon::start(lane, &ledger).await;

            // Act
            for i in 0..TURNS {
                let reply = streamed(anthropic_stream(
                    lane,
                    opening,
                    std::slice::from_ref(*closing),
                ));
                daemon
                    .turn(AnthropicIngress, &body, reply, &format!("turn-{i}"))
                    .await;
            }
            let mut db = ledger.read(TURNS).await;
            let deadline = Instant::now() + Duration::from_mins(1);
            let report = cache_ignore_report(&mut db, &daemon.config, epoch_ms_now() + 1, deadline);

            // Assert
            assert_eq!(report.evaluated, [lane.provider()], "{at}");
            let lanes: Vec<_> = report
                .lanes
                .iter()
                .map(|l| (l.verdict, l.evidence_turns, l.active_turns))
                .collect();
            assert_eq!(lanes, Vec::from_iter(*want), "{at}: {:?}", persisted(&db));
        }
    }
}
