//! A restriction on hosted web search governs a target only when that target
//! would receive a search tool, or when the client requires one.
//!
//! Every lane is a real egress aimed at its own mock upstream, so a row reads
//! both which target served and which tools its request carried.

use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, WEB_SEARCH};
use routectl_core::{
    CustomTool, Message, MessageContent, Provider, RequestProvenance, Role, ToolDef,
};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_providers::gemini::{GeminiConfig, GeminiProvider};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_providers::openai_responses::{AuthKind, OpenAiResponsesConfig};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::config::Config;
use crate::cookie_jar_test_support::ScratchJar;
use crate::learned_capability::{EntryVerdict, ExportedEntry};
use crate::resolved::ResolvedModel;
use crate::router::{Dispatched, RouterOptions};

const ALIAS: &str = "search-alias";
const REGION: &str = "us-east-1";
/// A synthetic Anthropic-family wire id, so Converse carries Anthropic tools
/// and no baked prior applies.
const WIRE: &str = "us.anthropic.zz-search";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Anthropic,
    Invoke,
    Converse,
    Chat,
    Gemini,
    Responses,
    /// Converse to a model whose id proves it is not Claude.
    ConverseOther,
    /// The Responses format on Bedrock's managed endpoint.
    ResponsesMantle,
}

impl Lane {
    const fn upstream(self) -> &'static str {
        match self {
            Self::ConverseOther => "meta.zz-search",
            _ => WIRE,
        }
    }

    const fn entry(self) -> &'static str {
        match self {
            Self::Anthropic => {
                "format = \"anthropic-messages\"\nbase_url = \"https://a.test\"\n\
                 credential = \"literal:k\"\nauth = \"x-api-key\"\n"
            }
            Self::Invoke => {
                "format = \"bedrock-invoke\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\n\
                 credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n"
            }
            Self::Converse | Self::ConverseOther => {
                "format = \"bedrock-converse\"\n\
                 cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                 credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n"
            }
            Self::Chat => {
                "format = \"openai-chat\"\nbase_url = \"https://c.test/v1\"\n\
                 credential = \"literal:k\"\nauth = \"bearer\"\n"
            }
            Self::Gemini => {
                "format = \"gemini\"\nbase_url = \"https://g.test\"\n\
                 credential = \"literal:k\"\nauth = \"x-goog-api-key\"\n"
            }
            Self::Responses => {
                "format = \"openai-responses\"\nbase_url = \"https://r.test/v1\"\n\
                 credential = \"literal:k\"\nauth = \"bearer\"\n"
            }
            Self::ResponsesMantle => {
                "format = \"openai-responses\"\n\
                 cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                 credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n"
            }
        }
    }

    fn success(self) -> Value {
        match self {
            Self::Anthropic | Self::Invoke => json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": WIRE,
                "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": 1}, "input_tokens": 3, "inputTokens": 3
            }),
            Self::Converse | Self::ConverseOther => json!({
                "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
                "stopReason": "end_turn",
                "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4}
            }),
            Self::Chat => json!({
                "id": "c1", "object": "chat.completion", "created": 1, "model": WIRE,
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
            }),
            Self::Gemini => json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                                "finishReason": "STOP", "index": 0}],
                "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                                  "totalTokenCount": 4}
            }),
            Self::Responses | Self::ResponsesMantle => json!({
                "id": "resp_1", "object": "response", "status": "completed", "model": WIRE,
                "output": [{"type": "message", "id": "m1", "role": "assistant",
                            "status": "completed",
                            "content": [{"type": "output_text", "text": "ok",
                                         "annotations": []}]}],
                "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
            }),
        }
    }

    /// A success as the lane's wire sends it: the Responses egress always reads
    /// a stream.
    fn answer(self) -> ResponseTemplate {
        let ok = ResponseTemplate::new(200);
        if matches!(self, Self::Responses | Self::ResponsesMantle) {
            let event = json!({"type": "response.completed", "response": self.success()});
            return ok
                .set_body_string(format!("event: response.completed\ndata: {event}\n\n"))
                .insert_header("content-type", "text/event-stream");
        }
        ok.set_body_json(self.success())
    }

    async fn provider(self, origin: &str, jar: &ScratchJar) -> Arc<dyn Provider> {
        match self {
            Self::Anthropic => {
                let mut cfg = AnthropicApiConfig::new("a", "k");
                cfg.base_url = origin.to_string();
                Arc::new(AnthropicApiProvider::new(cfg))
            }
            Self::Invoke => bedrock(BedrockApiShape::Invoke, WIRE, origin).await,
            Self::Converse | Self::ConverseOther => {
                bedrock(BedrockApiShape::Converse, self.upstream(), origin).await
            }
            Self::Chat => Arc::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new(
                "c", origin, "k",
            ))),
            Self::Gemini => {
                let mut cfg = GeminiConfig::new("g", "k");
                cfg.base_url = origin.to_string();
                Arc::new(GeminiProvider::new(cfg))
            }
            Self::Responses => {
                let mut cfg = OpenAiResponsesConfig::new("r", "k");
                cfg.base_url = origin.to_string();
                cfg.auth_kind = AuthKind::ApiKey;
                Arc::new(jar.provider(cfg))
            }
            Self::ResponsesMantle => {
                let mut cfg = OpenAiResponsesConfig::new("rm", "k");
                cfg.base_url = origin.to_string();
                cfg.auth_kind = AuthKind::BedrockMantle;
                Arc::new(jar.provider(cfg))
            }
        }
    }
}

async fn bedrock(shape: BedrockApiShape, model_id: &str, origin: &str) -> Arc<dyn Provider> {
    let creds = BedrockCreds::BearerKey {
        key: ["search", "test", "key"].join("-"),
    };
    let resolved = auth::resolve(&creds, REGION).await.expect("resolve");
    let cfg = BedrockConfig {
        id: "b".into(),
        region: REGION.into(),
        model_id: model_id.into(),
        api_shape: shape,
        creds,
        user_agent: None,
        header_extras: Vec::new(),
    };
    Arc::new(
        BedrockProvider::new(cfg, resolved)
            .expect("canonical region")
            .with_runtime_origin_for_tests(origin),
    )
}

/// Where the restriction on `web_search` comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restriction {
    None,
    Configured,
    Learned,
    /// Expired, its re-check slot free.
    Lapsed,
    /// Expired, its re-check slot held by another request.
    LapsedHeld,
}

struct Chain {
    router: Router,
    servers: Vec<MockServer>,
    _jar: ScratchJar,
}

impl Chain {
    /// Targets in chain order, target `i` on provider `p<i>`.
    async fn start(lanes: &[(Lane, Restriction)]) -> Self {
        let mut answers = Vec::new();
        for (lane, _) in lanes {
            answers.push(lane.answer());
        }
        Self::answering(lanes, answers).await
    }

    async fn answering(lanes: &[(Lane, Restriction)], answers: Vec<ResponseTemplate>) -> Self {
        Self::restricting(WEB_SEARCH, lanes, answers).await
    }

    /// [`Self::answering`] with the restrictions on the feature `key`.
    async fn restricting(
        key: &str,
        lanes: &[(Lane, Restriction)],
        answers: Vec<ResponseTemplate>,
    ) -> Self {
        Self::configured(key, lanes, answers, "").await
    }

    /// [`Self::restricting`] with `extra` lines at the end of `[capability]`.
    async fn configured(
        key: &str,
        lanes: &[(Lane, Restriction)],
        answers: Vec<ResponseTemplate>,
        extra: &str,
    ) -> Self {
        use std::fmt::Write as _;
        let mut toml_text = String::from(
            "[retry]\nmax_attempts = 1\ninitial_backoff_ms = 0\njitter_ms = 0\n\
             [capability]\nenabled = true\n",
        );
        toml_text.push_str(extra);
        let names: Vec<String> = (0..lanes.len()).map(|i| format!("\"m{i}\"")).collect();
        for (i, (lane, restriction)) in lanes.iter().enumerate() {
            write!(toml_text, "[providers.p{i}]\n{}", lane.entry()).expect("write");
            if *restriction == Restriction::Configured {
                write!(
                    toml_text,
                    "[capability.overrides.p{i}]\nunsupported = [\"{key}\"]\n"
                )
                .expect("write");
            }
        }
        write!(
            toml_text,
            "[aliases]\n\"{ALIAS}\" = [{}]\n",
            names.join(", ")
        )
        .expect("write");
        let config: Config = toml::from_str(&toml_text).expect("valid test toml");
        let mut router = Router::new(Arc::new(config));
        let jar = ScratchJar::new();
        let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
        let mut servers = Vec::new();
        for (i, ((lane, _), answer)) in lanes.iter().zip(answers).enumerate() {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(answer)
                .mount(&server)
                .await;
            let provider = lane.provider(&server.uri(), &jar).await;
            let nickname = format!("m{i}");
            models.insert(
                nickname.clone(),
                Arc::new(ResolvedModel::new(
                    nickname,
                    format!("p{i}"),
                    provider,
                    lane.upstream(),
                )),
            );
            servers.push(server);
        }
        router.install_resolved_models(models);
        for (i, (lane, restriction)) in lanes.iter().enumerate() {
            seed(&router, i, *lane, key, *restriction);
        }
        Self {
            router,
            servers,
            _jar: jar,
        }
    }

    async fn complete(&self, req: ChatRequest) -> Dispatched {
        self.router
            .complete_with_options(req, RouterOptions::default())
            .await
    }

    async fn hits(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for server in &self.servers {
            out.push(server.received_requests().await.expect("recording").len());
        }
        out
    }

    /// The type, else the name, of every tool the last request to `target`
    /// carried, in whichever slot its wire keeps tools.
    async fn wire_tools(&self, target: usize) -> Vec<String> {
        let requests = self.servers[target]
            .received_requests()
            .await
            .expect("recording");
        let body: Value =
            serde_json::from_slice(&requests.last().expect("one request").body).expect("JSON body");
        [
            "/tools",
            "/additionalModelRequestFields/tools",
            "/toolConfig/tools",
            "/tools/0/functionDeclarations",
        ]
        .iter()
        .filter_map(|slot| body.pointer(slot).and_then(Value::as_array))
        .flatten()
        .filter_map(|tool| {
            [
                tool.pointer("/type").filter(|t| *t != "function"),
                tool.pointer("/name"),
                tool.pointer("/function/name"),
                tool.pointer("/toolSpec/name"),
            ]
            .into_iter()
            .flatten()
            .find_map(Value::as_str)
            .map(str::to_string)
        })
        .collect()
    }

    fn search_entry(&self) -> Option<ExportedEntry> {
        self.entry(WEB_SEARCH)
    }

    fn entry(&self, key: &str) -> Option<ExportedEntry> {
        self.router
            .learned_capabilities
            .export_entries()
            .into_iter()
            .find(|entry| entry.feature_key == key)
    }
}

fn seed(router: &Router, target: usize, lane: Lane, key: &str, restriction: Restriction) {
    let now = Instant::now();
    let expires_at = match restriction {
        Restriction::None | Restriction::Configured => return,
        Restriction::Learned => now + Duration::from_hours(48),
        Restriction::Lapsed | Restriction::LapsedHeld => now,
    };
    let provider = format!("p{target}");
    let kind = router.config.providers[&provider].kind_str();
    let state_key = format!("{provider}#{}", lane.upstream());
    router
        .learned_capabilities
        .import_entries(vec![ExportedEntry {
            provider_kind: kind.into(),
            state_key: state_key.clone(),
            feature_key: key.into(),
            verdict: EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: now,
            last_seen: now,
            expires_at,
            evidence_class: None,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);
    if restriction == Restriction::LapsedHeld {
        let claimed =
            router
                .learned_capabilities
                .acting_negative_for(&state_key, key, kind, Instant::now());
        assert_eq!(
            claimed,
            crate::learned_capability::RoutingDecision::ProbeAdmitted
        );
    }
}

fn function_tool(name: &str) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: name.into(),
        description: None,
        input_schema: json!({"type": "object", "properties": {}}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })
}

/// OpenAI's hosted search tool, as Codex sends it.
fn hosted() -> ToolDef {
    ToolDef::Other(json!({"type": "web_search", "external_web_access": true}))
}

/// Anthropic's own search tool.
fn dated() -> ToolDef {
    ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"}))
}

fn request(provenance: RequestProvenance, tools: Vec<ToolDef>) -> ChatRequest {
    let mut req = ChatRequest {
        model: ALIAS.into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(64),
        tools: Some(tools),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

/// A Codex turn: a function tool and the hosted search tool.
fn codex() -> ChatRequest {
    request(
        RequestProvenance::ResponsesIngress,
        vec![function_tool("shell"), hosted()],
    )
}

/// A Claude Code turn: a function tool and Anthropic's search tool.
fn claude_code() -> ChatRequest {
    request(
        RequestProvenance::AnthropicIngress,
        vec![function_tool("shell"), dated()],
    )
}

fn choosing(mut req: ChatRequest, choice: Value) -> ChatRequest {
    req.tool_choice = Some(choice);
    req
}

/// Claude Code's own search request: the search tool alone.
fn claude_search() -> ChatRequest {
    request(RequestProvenance::AnthropicIngress, vec![dated()])
}

fn codex_search() -> ChatRequest {
    request(RequestProvenance::ResponsesIngress, vec![hosted()])
}

fn forced(req: ChatRequest) -> ChatRequest {
    choosing(req, json!({"type": "tool", "name": "web_search"}))
}

fn forced_codex() -> ChatRequest {
    choosing(codex(), json!({"type": "web_search"}))
}

fn forced_claude_code() -> ChatRequest {
    forced(claude_code())
}

type RequestFn = fn() -> ChatRequest;

const RESTRICTIONS: [Restriction; 3] = [
    Restriction::Configured,
    Restriction::Learned,
    Restriction::LapsedHeld,
];

#[tokio::test]
async fn a_restricted_single_target_serves_a_turn_whose_search_tool_it_withholds() {
    let rows: [(Lane, fn() -> ChatRequest); 7] = [
        (Lane::ResponsesMantle, codex),
        (Lane::Invoke, codex),
        (Lane::Converse, codex),
        (Lane::Chat, codex),
        (Lane::Gemini, codex),
        (Lane::Chat, claude_code),
        (Lane::Converse, || {
            choosing(claude_code(), json!({"type": "none"}))
        }),
    ];
    for (lane, req) in rows {
        for restriction in RESTRICTIONS {
            // Arrange
            let chain = Chain::start(&[(lane, restriction)]).await;

            // Act
            let out = chain.complete(req()).await;

            // Assert
            assert!(
                out.result.is_ok(),
                "{lane:?} {restriction:?}: {:?}",
                out.result.err()
            );
            assert_eq!(chain.hits().await, [1], "{lane:?} {restriction:?}");
            let tools = chain.wire_tools(0).await;
            assert!(
                !tools.iter().any(|tool| tool.starts_with("web_search")),
                "{lane:?} {restriction:?}: {tools:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_restricted_single_target_refuses_a_turn_that_needs_the_search_it_would_receive() {
    let rows: [(&str, Lane, RequestFn); 6] = [
        ("dated", Lane::Anthropic, forced_claude_code),
        ("dated alone", Lane::Anthropic, claude_search),
        ("dated", Lane::Invoke, forced_claude_code),
        ("dated", Lane::Converse, forced_claude_code),
        ("hosted", Lane::Responses, forced_codex),
        ("dated beside hosted", Lane::Anthropic, || {
            forced(request(
                RequestProvenance::ResponsesIngress,
                vec![function_tool("shell"), hosted(), dated()],
            ))
        }),
    ];
    for (name, lane, req) in rows {
        for restriction in RESTRICTIONS {
            // Arrange
            let chain = Chain::start(&[(lane, restriction)]).await;
            let open = Chain::start(&[(lane, Restriction::None)]).await;

            // Act
            let out = chain.complete(req()).await;
            let control = open.complete(req()).await;

            // Assert
            let refused = match restriction {
                Restriction::Configured => matches!(out.result, Err(Error::NotImplemented(..))),
                _ => matches!(
                    out.result,
                    Err(Error::CapabilityUnsupportedEverywhere { .. })
                ),
            };
            assert!(refused, "{name} {lane:?} {restriction:?}: {:?}", out.result);
            assert_eq!(chain.hits().await, [0], "{name} {lane:?} {restriction:?}");
            assert!(control.result.is_ok(), "{:?}", control.result.err());
            let tools = open.wire_tools(0).await;
            assert!(
                tools.iter().any(|tool| tool.starts_with("web_search")),
                "{name} {lane:?}: the target does receive search: {tools:?}"
            );
        }
    }
}

#[tokio::test]
async fn each_target_of_a_mixed_chain_is_judged_by_what_it_receives_and_the_turn_needs() {
    use Restriction::{Configured, Learned, None as Open};
    type MixedRow = (
        &'static str,
        fn() -> ChatRequest,
        [(Lane, Restriction); 2],
        usize,
    );
    let rows: [MixedRow; 10] = [
        (
            "withheld, configured",
            codex,
            [(Lane::Invoke, Configured), (Lane::Chat, Open)],
            0,
        ),
        (
            "withheld, learned",
            codex,
            [(Lane::Invoke, Learned), (Lane::Chat, Open)],
            0,
        ),
        (
            "forwarded, configured",
            claude_code,
            [(Lane::Anthropic, Configured), (Lane::Invoke, Open)],
            0,
        ),
        (
            "forwarded and required, configured",
            forced_claude_code,
            [(Lane::Anthropic, Configured), (Lane::Invoke, Open)],
            1,
        ),
        (
            "forwarded, learned",
            claude_code,
            [(Lane::Anthropic, Learned), (Lane::Invoke, Open)],
            0,
        ),
        (
            "forwarded and required, learned",
            forced_claude_code,
            [(Lane::Anthropic, Learned), (Lane::Invoke, Open)],
            1,
        ),
        (
            "both restricted, first withholds",
            codex,
            [(Lane::Invoke, Learned), (Lane::Responses, Learned)],
            0,
        ),
        (
            "both restricted, second withholds",
            codex,
            [(Lane::Responses, Learned), (Lane::Invoke, Learned)],
            0,
        ),
        (
            "both configured, second withholds",
            codex,
            [(Lane::Responses, Configured), (Lane::Invoke, Configured)],
            0,
        ),
        (
            "restriction on a later withholding target",
            codex,
            [(Lane::Responses, Open), (Lane::Invoke, Learned)],
            0,
        ),
    ];
    for (name, req, lanes, serving) in rows {
        // Arrange
        let chain = Chain::start(&lanes).await;

        // Act
        let out = chain.complete(req()).await;

        // Assert
        assert!(out.result.is_ok(), "{name}: {:?}", out.result.err());
        let mut want = [0, 0];
        want[serving] = 1;
        assert_eq!(chain.hits().await, want, "{name}");
    }
}

#[tokio::test]
async fn a_restricted_withholding_target_keeps_its_place_when_an_earlier_one_fails() {
    // Arrange: the first target answers 500, so the walk shows the order.
    let lanes = [
        (Lane::Chat, Restriction::None),
        (Lane::Invoke, Restriction::Learned),
        (Lane::Gemini, Restriction::None),
    ];
    let chain = Chain::answering(
        &lanes,
        vec![
            ResponseTemplate::new(500),
            ResponseTemplate::new(200).set_body_json(Lane::Invoke.success()),
            ResponseTemplate::new(200).set_body_json(Lane::Gemini.success()),
        ],
    )
    .await;

    // Act
    let out = chain.complete(codex()).await;

    // Assert
    assert!(out.result.is_ok(), "{:?}", out.result.err());
    assert_eq!(chain.hits().await, [1, 1, 0]);
}

/// `(name, tools, tool_choice, whether the choice requires search)`.
type RequiredRow = (&'static str, Vec<ToolDef>, Value, bool);

/// Send each row to a target that withholds hosted search, restricted or not:
/// the turn is refused exactly when the row requires search.
async fn assert_required(lane: Lane, client: RequestProvenance, rows: Vec<RequiredRow>) {
    for (name, tools, choice, required) in rows {
        for restriction in [
            Restriction::None,
            Restriction::Configured,
            Restriction::Learned,
        ] {
            // Arrange
            let chain = Chain::start(&[(lane, restriction)]).await;
            let req = choosing(request(client, tools.clone()), choice.clone());

            // Act
            let out = chain.complete(req).await;

            // Assert
            assert_eq!(
                out.result.is_err(),
                required,
                "{name} {lane:?} {restriction:?}: {:?}",
                out.result
            );
            assert_eq!(
                chain.hits().await,
                [usize::from(!required)],
                "{name} {lane:?} {restriction:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_target_that_withholds_a_required_search_is_not_sent_the_turn() {
    let shell = || vec![function_tool("shell"), hosted()];
    let only = || vec![hosted()];
    let own = || vec![function_tool("web_search"), hosted()];
    let mcp = || {
        vec![
            ToolDef::Other(json!({"type": "mcp", "server_label": "s"})),
            hosted(),
        ]
    };
    let rows: Vec<RequiredRow> = vec![
        ("type", shell(), json!({"type": "web_search"}), true),
        (
            "preview type",
            shell(),
            json!({"type": "web_search_preview"}),
            true,
        ),
        (
            "dated type",
            shell(),
            json!({"type": "web_search_20250305"}),
            true,
        ),
        (
            "anthropic name",
            shell(),
            json!({"type": "tool", "name": "web_search"}),
            true,
        ),
        (
            "chat name",
            shell(),
            json!({"type": "function", "function": {"name": "web_search"}}),
            true,
        ),
        (
            "flat function name",
            shell(),
            json!({"type": "function", "name": "web_search"}),
            true,
        ),
        (
            "converse name",
            shell(),
            json!({"tool": {"name": "web_search"}}),
            true,
        ),
        ("bare name", shell(), json!("web_search"), true),
        ("required, search alone", only(), json!("required"), true),
        ("any, search alone", only(), json!({"type": "any"}), true),
        (
            "converse any, search alone",
            only(),
            json!({"any": {}}),
            true,
        ),
        (
            "required, other tool withheld too",
            mcp(),
            json!("required"),
            true,
        ),
        (
            "required beside a function",
            shell(),
            json!("required"),
            false,
        ),
        (
            "any beside a function",
            shell(),
            json!({"type": "any"}),
            false,
        ),
        (
            "another tool named",
            shell(),
            json!({"type": "function", "function": {"name": "shell"}}),
            false,
        ),
        (
            "the client's own function named web_search",
            own(),
            json!({"type": "function", "function": {"name": "web_search"}}),
            false,
        ),
        ("auto", only(), json!("auto"), false),
        ("none", only(), json!("none"), false),
    ];
    assert_required(Lane::Invoke, RequestProvenance::ResponsesIngress, rows).await;
}

#[tokio::test]
async fn an_allowed_tools_list_requires_search_only_when_nothing_else_it_allows_can_be_called() {
    let mcp = || ToolDef::Other(json!({"type": "mcp", "server_label": "s"}));
    let shell = || vec![function_tool("shell"), mcp(), hosted()];
    let own = || vec![function_tool("web_search"), hosted()];
    let search = || json!({"type": "web_search"});
    let function = |name: &str| json!({"type": "function", "name": name});
    let chat_function = |name: &str| json!({"type": "function", "function": {"name": name}});
    let flat = |mode: &str, tools: Vec<Value>| json!({"type": "allowed_tools", "mode": mode, "tools": tools});
    let chat = |mode: &str, tools: Vec<Value>| json!({"type": "allowed_tools", "allowed_tools": {"mode": mode, "tools": tools}});
    assert_required(
        Lane::Invoke,
        RequestProvenance::ResponsesIngress,
        vec![
            (
                "allowed list, auto",
                shell(),
                flat("auto", vec![function("shell"), search()]),
                false,
            ),
            (
                "allowed list, auto, search alone",
                shell(),
                flat("auto", vec![search()]),
                false,
            ),
            (
                "chat allowed list, auto",
                shell(),
                chat("auto", vec![search()]),
                false,
            ),
            (
                "no mode",
                shell(),
                json!({"type": "allowed_tools", "tools": [search()]}),
                false,
            ),
            (
                "chat, no mode",
                shell(),
                json!({"type": "allowed_tools", "allowed_tools": {"tools": [search()]}}),
                false,
            ),
            (
                "required, search alone",
                shell(),
                flat("required", vec![search()]),
                true,
            ),
            (
                "chat required, search alone",
                shell(),
                chat("required", vec![search()]),
                true,
            ),
            (
                "required, search by name",
                shell(),
                flat("required", vec![function("web_search")]),
                true,
            ),
            (
                "required, search and a function",
                shell(),
                flat("required", vec![search(), function("shell")]),
                false,
            ),
            (
                "chat required, search and a function",
                shell(),
                chat("required", vec![search(), chat_function("shell")]),
                false,
            ),
            (
                "required, search and a function by its bare name",
                shell(),
                flat("required", vec![search(), json!("shell")]),
                false,
            ),
            (
                "required, search and an undeclared function",
                shell(),
                flat("required", vec![search(), function("absent")]),
                true,
            ),
            (
                "chat required, search and an undeclared function",
                shell(),
                chat("required", vec![search(), chat_function("absent")]),
                true,
            ),
            (
                "required, search and a tool withheld too",
                shell(),
                flat(
                    "required",
                    vec![search(), json!({"type": "mcp", "server_label": "s"})],
                ),
                true,
            ),
            (
                "required, the client's own function named web_search",
                own(),
                flat("required", vec![function("web_search")]),
                false,
            ),
            (
                "required, without search",
                shell(),
                flat("required", vec![function("shell")]),
                false,
            ),
            (
                "required, without search or a reachable tool",
                shell(),
                flat("required", vec![function("absent")]),
                false,
            ),
        ],
    )
    .await;
}

/// A freeform tool is the client's own, like a function, and a Chat target is
/// sent a Chat client's while an Anthropic one is not.
#[tokio::test]
async fn a_freeform_tool_stands_in_for_search_only_on_a_target_that_is_sent_it() {
    let freeform = |name: &str| json!({"type": "custom", "custom": {"name": name}});
    let tools = |name: &str| vec![ToolDef::Other(freeform(name)), hosted()];
    let list = |entries: Vec<Value>| {
        json!({"type": "allowed_tools",
               "allowed_tools": {"mode": "required", "tools": entries}})
    };
    let search = || json!({"type": "web_search"});
    let function = json!({"type": "function", "function": {"name": "web_search"}});
    // The last two: whether search is required on a target that is not sent
    // the freeform tool, and on one that is.
    let rows: Vec<(&'static str, Vec<ToolDef>, Value, bool, bool)> = vec![
        ("required", tools("free"), json!("required"), true, false),
        ("any", tools("free"), json!({"type": "any"}), true, false),
        (
            "required list",
            tools("free"),
            list(vec![search(), freeform("free")]),
            true,
            false,
        ),
        (
            "required list, undeclared freeform",
            tools("free"),
            list(vec![search(), freeform("absent")]),
            true,
            true,
        ),
        (
            "required list, search alone",
            tools("free"),
            list(vec![search()]),
            true,
            true,
        ),
        (
            "bare name it shares with search",
            tools("web_search"),
            json!("web_search"),
            false,
            false,
        ),
        (
            "function shape naming it",
            tools("web_search"),
            function,
            false,
            false,
        ),
        (
            "freeform shape naming it",
            tools("web_search"),
            freeform("web_search"),
            false,
            false,
        ),
        (
            "required list naming it",
            tools("web_search"),
            list(vec![freeform("web_search")]),
            false,
            false,
        ),
        (
            "search type beside it",
            tools("web_search"),
            search(),
            true,
            true,
        ),
        (
            "freeform shape naming search alone",
            vec![hosted()],
            freeform("web_search"),
            true,
            true,
        ),
    ];
    let on = |sent: bool| {
        rows.iter()
            .map(|(name, tools, choice, unsent_required, sent_required)| {
                let required = if sent {
                    *sent_required
                } else {
                    *unsent_required
                };
                (*name, tools.clone(), choice.clone(), required)
            })
            .collect()
    };
    let client = RequestProvenance::OpenaiIngress;
    assert_required(Lane::Invoke, client, on(false)).await;
    assert_required(Lane::Chat, client, on(true)).await;
}

#[tokio::test]
async fn force_supported_and_other_restrictions_are_untouched_by_a_withheld_search() {
    // Arrange: `computer_use` is also declared unsupported, and the target
    // receives that tool.
    let config: Config = toml::from_str(&format!(
        "[providers.p0]\n{}[capability.overrides.p0]\n\
         unsupported = [\"web_search\", \"computer_use\"]\n[aliases]\n\"{ALIAS}\" = [\"m0\"]\n",
        Lane::Invoke.entry()
    ))
    .expect("valid test toml");
    let mut chain = Chain::start(&[(Lane::Invoke, Restriction::None)]).await;
    let models = chain.router.resolved_models.clone();
    chain.router = Router::new(Arc::new(config));
    chain.router.resolved_models = models;
    let mut req = codex();
    req.tools.as_mut().expect("tools").push(ToolDef::Other(
        json!({"type": "computer_20250124", "name": "computer"}),
    ));

    // Act
    let refused = chain.complete(req).await;
    let served = chain.complete(codex()).await;

    // Assert
    assert!(matches!(refused.result, Err(Error::NotImplemented(..))));
    assert!(served.result.is_ok(), "{:?}", served.result.err());
    assert_eq!(chain.hits().await, [1]);
}

#[tokio::test]
async fn an_emptied_chain_names_a_required_search_that_removed_a_target() {
    for (case, base, expected) in [
        (
            "required",
            forced_codex as fn() -> ChatRequest,
            "web_search, computer_use",
        ),
        ("offered", codex, "computer_use"),
    ] {
        // Arrange: only the second target is sent the search, both restrict
        // `computer_use`, and nothing restricts `advisor`.
        let lanes = [
            (Lane::Chat, Restriction::Configured),
            (Lane::Responses, Restriction::Configured),
        ];
        let answers = lanes.iter().map(|(lane, _)| lane.answer()).collect();
        let chain = Chain::restricting("computer_use", &lanes, answers).await;
        let mut req = base();
        req.tools.as_mut().expect("tools").extend([
            ToolDef::Other(json!({"type": "advisor"})),
            ToolDef::Other(json!({"type": "computer_20250124", "name": "computer"})),
        ]);

        // Act
        let (out, events) = routectl_testkit::with_capture(chain.complete(req)).await;

        // Assert
        let Err(Error::NotImplemented(_, text)) = &out.result else {
            panic!("{case}: {:?}", out.result);
        };
        assert_eq!(
            *text,
            format!("no provider in chain supports features: {expected}"),
            "{case}"
        );
        let warned: Vec<Option<&str>> = events
            .iter()
            .filter(|event| event.message.starts_with("alias chain filtered to empty"))
            .map(|event| event.field("features"))
            .collect();
        assert_eq!(warned, [Some(expected)], "{case}");
        assert_eq!(chain.hits().await, [0, 0], "{case}");
    }
}

#[tokio::test]
async fn a_stream_and_a_token_count_judge_a_withheld_search_as_a_completion_does() {
    for (name, req, lane, withheld) in [
        ("hosted", codex as fn() -> ChatRequest, Lane::Invoke, true),
        ("dated", forced_claude_code, Lane::Anthropic, false),
    ] {
        for restriction in [Restriction::Configured, Restriction::Learned] {
            // Arrange
            let lanes = [(lane, restriction)];
            let sse = forced_choice_evidence_tests::streamed(lane);
            let streaming = Chain::answering(&lanes, vec![sse]).await;
            let counting = Chain::start(&[lanes[0], (Lane::Invoke, Restriction::None)]).await;

            // Act
            let streamed = streaming
                .router
                .stream_with_options(req(), RouterOptions::default())
                .await;
            let counted = counting.router.count_tokens_with_meta(req()).await;

            // Assert
            assert!(
                counted.result.is_ok(),
                "{name} {restriction:?}: {:?}",
                counted.result.err()
            );
            assert_eq!(streamed.result.is_ok(), withheld, "{name} {restriction:?}");
            assert_eq!(
                streaming.hits().await,
                [usize::from(withheld)],
                "{name} {restriction:?}"
            );
            let want = if withheld { [1, 0] } else { [0, 1] };
            assert_eq!(counting.hits().await, want, "{name} {restriction:?} count");
        }
    }
}

#[tokio::test]
async fn only_a_turn_that_sends_search_claims_and_clears_a_lapsed_restriction() {
    let both = || {
        request(
            RequestProvenance::AnthropicIngress,
            vec![function_tool("shell"), hosted(), dated()],
        )
    };
    let rows: [(&str, Lane, RequestFn, bool); 5] = [
        ("hosted withheld", Lane::Invoke, codex, false),
        ("hosted withheld on chat", Lane::Chat, codex, false),
        ("hosted withheld on gemini", Lane::Gemini, codex, false),
        ("dated sent", Lane::Invoke, claude_code, true),
        ("dated sent beside hosted", Lane::Invoke, both, true),
    ];
    for (name, lane, req, sent) in rows {
        // Arrange
        let chain = Chain::start(&[(lane, Restriction::Lapsed)]).await;

        // Act
        let out = chain.complete(req()).await;

        // Assert
        assert!(out.result.is_ok(), "{name}: {:?}", out.result.err());
        assert_eq!(
            chain.router.metrics.probe_attempts_total(),
            u64::from(sent),
            "{name}: re-check claims"
        );
        assert_eq!(
            out.meta.cleared_capabilities.len(),
            usize::from(sent),
            "{name}"
        );
        let negative = chain
            .search_entry()
            .is_some_and(|entry| entry.verdict == EntryVerdict::Negative && !entry.in_flight);
        assert_eq!(negative, !sent, "{name}: {:?}", chain.search_entry());
    }
}

#[tokio::test]
async fn a_rejection_naming_search_teaches_only_when_the_target_received_it() {
    let aws = || {
        ResponseTemplate::new(400)
            .insert_header(
                "x-amzn-ErrorType",
                "ValidationException:http://example.invalid/errtype/",
            )
            .set_body_json(json!({
                "message": "tool type 'web_search_20250305' is not supported for this model"
            }))
    };
    let openai = || {
        ResponseTemplate::new(400).set_body_json(json!({"error": {
            "type": "invalid_request_error", "code": "unsupported_parameter",
            "param": "web_search", "message": "Unsupported parameter."
        }}))
    };
    let both = || {
        forced(request(
            RequestProvenance::AnthropicIngress,
            vec![function_tool("shell"), hosted(), dated()],
        ))
    };
    let rows = [
        ("withheld on invoke", Lane::Invoke, codex(), aws(), false),
        ("withheld on chat", Lane::Chat, codex(), openai(), false),
        (
            "sent on invoke",
            Lane::Invoke,
            forced_claude_code(),
            aws(),
            true,
        ),
        (
            "sent beside a withheld one",
            Lane::Invoke,
            both(),
            aws(),
            true,
        ),
    ];
    for (name, lane, req, answer, teaches) in rows {
        // Arrange
        let chain = Chain::answering(&[(lane, Restriction::None)], vec![answer]).await;

        // Act
        let out = chain.complete(req).await;

        // Assert
        assert!(out.result.is_err(), "{name}");
        assert_eq!(chain.hits().await, [1], "{name}");
        assert_eq!(
            out.meta.learned_capabilities.len(),
            usize::from(teaches),
            "{name}: {:?}",
            out.meta.learned_capabilities
        );
        assert_eq!(chain.search_entry().is_some(), teaches, "{name}");
    }
}

#[tokio::test]
async fn a_forced_search_leaves_a_suspected_absence_only_where_it_was_sent() {
    let (codex, claude) = (
        RequestProvenance::ResponsesIngress,
        RequestProvenance::AnthropicIngress,
    );
    for (name, lane, from, forced, is_sent) in [
        ("withheld on chat", Lane::Chat, codex, hosted(), false),
        (
            "another format's client",
            Lane::Invoke,
            codex,
            dated(),
            false,
        ),
        ("sent on invoke", Lane::Invoke, claude, dated(), true),
    ] {
        // Arrange
        let chain = Chain::start(&[(lane, Restriction::None)]).await;
        let req = choosing(request(from, vec![forced]), json!("required"));

        // Act: twice, so a suspicion would be corroborated.
        let first = chain.complete(req.clone()).await;
        let second = chain.complete(req).await;

        // Assert
        assert_eq!(first.result.is_ok(), is_sent, "{name}");
        assert_eq!(second.result.is_ok(), is_sent, "{name}");
        assert_eq!(chain.hits().await, [2 * usize::from(is_sent)], "{name}");
        assert_eq!(chain.search_entry().is_some(), is_sent, "{name}");
    }
}

#[path = "freeform_routing_tests.rs"]
mod freeform_routing_tests;

#[path = "foreign_tool_routing_tests.rs"]
mod foreign_tool_routing_tests;

#[path = "forced_choice_evidence_tests.rs"]
mod forced_choice_evidence_tests;

#[path = "refusal_effect_routing_tests.rs"]
mod refusal_effect_routing_tests;

#[path = "search_need_routing_tests.rs"]
mod search_need_routing_tests;
