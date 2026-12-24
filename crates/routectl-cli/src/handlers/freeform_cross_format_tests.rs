//! What becomes of a freeform tool a client declares, names in `tool_choice`
//! or has called before, on every provider kind. The cases parse a real
//! client body, build the real provider's request from it, and read that
//! body, the request's own drop classes and the log lines it emitted.

use axum::http::{HeaderMap, StatusCode};
use routectl_core::wire_check::EgressKind;
use routectl_core::{ChatRequest, RequestObservation, RequestProvenance, ToolDef};
use routectl_providers::openai_responses::AuthKind;
use routectl_testkit::CapturedEvent;
use serde_json::{Value, json};

use super::past_freeform_call_e2e_tests::{Answer, Client, Gateway, Target};
use crate::ingress::IngressAdapter;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;

const NAME: &str = "marker_exec";
const GRAMMAR: &str = "start: /marker_grammar/";
const INPUT: &str = "marker_input caf\u{e9}";
const RESULT: &str = "marker_result";

const API_KEY: Target = Target::Responses(AuthKind::ApiKey);
const CHATGPT: Target = Target::Responses(AuthKind::ChatgptOauth);
const MANTLE: Target = Target::Responses(AuthKind::BedrockMantle);
/// The targets whose format has no freeform tool.
const OTHER_FORMATS: [Target; 5] = [
    Target::Compat,
    Target::Anthropic,
    Target::Invoke,
    Target::Converse,
    Target::Gemini,
];

/// Every drop class a case here can charge. One missing from the list still
/// shows, as a total the found classes do not add up to.
const CLASSES: [&str; 11] = [
    "freeform_tool_unrepresentable",
    "non_custom_tool_unrepresentable",
    "builtin_tool_unrepresentable",
    "tool_def_unnamed",
    "hosted_web_search_unrepresentable",
    "unknown_member_withheld",
    "tool_choice_shape_unrepresentable",
    "tool_choice_name_missing",
    "forcing_tool_choice_without_tools",
    "foreign_dialect_extra",
    "one_tool_call_not_carried",
];

const fn egress(target: Target) -> EgressKind {
    match target {
        Target::Compat => EgressKind::OpenaiCompat,
        Target::Anthropic => EgressKind::AnthropicApi,
        Target::Invoke => EgressKind::BedrockInvoke,
        Target::Converse => EgressKind::BedrockConverse,
        Target::Gemini => EgressKind::Gemini,
        Target::Responses(AuthKind::BedrockMantle) => EgressKind::OpenaiResponsesMantle,
        Target::Responses(_) => EgressKind::OpenaiResponses,
    }
}

fn parse(client: Client, body: &Value) -> ChatRequest {
    let headers = HeaderMap::new();
    let (parsed, from) = match client {
        Client::Responses => (
            ResponsesIngress.parse_request_value(&headers, body.clone()),
            RequestProvenance::ResponsesIngress,
        ),
        Client::Chat => (
            OpenAiIngress.parse_request_value(&headers, body.clone()),
            RequestProvenance::OpenaiIngress,
        ),
        Client::Anthropic | Client::AnthropicCount => (
            AnthropicIngress.parse_request_value(&headers, body.clone()),
            RequestProvenance::AnthropicIngress,
        ),
    };
    let mut req = parsed.unwrap_or_else(|e| panic!("{e}: {body}"));
    req.routectl_internal.provenance = from;
    req
}

struct Outcome {
    sent: Value,
    drops: Vec<&'static str>,
    events: Vec<CapturedEvent>,
    /// Whether the router's answer is that the body carries each declared
    /// tool that is not a function.
    carried: Vec<bool>,
}

impl Outcome {
    fn warns(&self) -> Vec<&CapturedEvent> {
        self.events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN)
            .collect()
    }
}

async fn build(client: Client, target: Target, body: &Value) -> Outcome {
    let (out, total) = build_counting(client, target, body).await;
    let found = &out.drops;
    assert_eq!(
        total,
        found.len() as u64,
        "{target:?}: found only {found:?}"
    );
    out
}

/// [`build`] with the number of drop classes charged, for a request that may
/// charge one [`CLASSES`] does not list.
async fn build_counting(client: Client, target: Target, body: &Value) -> (Outcome, u64) {
    let mut req = parse(client, body);
    req.model = target.upstream().into();
    let slot = RequestObservation::new();
    req.routectl_internal.observation = Some(slot.clone());
    let provider = target.provider("test:p", "http://127.0.0.1:9").await;
    let mut sent = Value::Null;
    let events = routectl_testkit::capture_events(|| {
        sent = provider.normalize_request(&req).expect("body assembles");
    });
    let total = slot.snapshot().translation_drops;
    let drops: Vec<&str> = CLASSES
        .into_iter()
        .filter(|class| !slot.note_translation_drop(target.drop_lane(), class))
        .collect();
    let carried = req
        .tools
        .iter()
        .flatten()
        .filter(|td| matches!(td, ToolDef::Other(_)))
        .map(|td| {
            routectl_providers::egress_carries_tool(egress(target), target.upstream(), &req, td)
        })
        .collect();
    let out = Outcome {
        sent,
        drops,
        events,
        carried,
    };
    (out, total)
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn lookup() -> Value {
    json!({"type": "function", "name": "lookup", "parameters": {
        "type": "object", "properties": {"q": {"type": "string"}}}})
}

fn text_tool() -> Value {
    json!({"type": "custom", "name": NAME, "description": "marker_words",
           "format": {"type": "text"}})
}

fn grammar_tool() -> Value {
    json!({"type": "custom", "name": NAME, "description": "marker_words",
           "format": {"type": "grammar", "syntax": "lark", "definition": GRAMMAR}})
}

fn chat_tool() -> Value {
    json!({"type": "custom", "custom": {"name": NAME, "description": "marker_words",
           "format": {"type": "text"}}})
}

fn namespace(tools: &Value) -> Value {
    json!({"type": "namespace", "name": "functions", "description": "d", "tools": tools})
}

fn unnamed_namespace(tools: &Value) -> Value {
    json!({"type": "namespace", "description": "d", "tools": tools})
}

/// The nested form with a null top-level name, and a schema a function has.
fn null_named_tool() -> Value {
    json!({"type": "custom", "name": null, "input_schema": {"type": "object"},
           "custom": {"name": NAME, "description": "marker_words"}})
}

fn function_choice(name: &str) -> Value {
    json!({"type": "function", "function": {"name": name}})
}

fn user(text: &str) -> Value {
    json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]})
}

/// A Responses request with `tools` beside the function `lookup`.
fn top_level(tools: &[Value]) -> Value {
    let mut all = vec![lookup()];
    all.extend_from_slice(tools);
    json!({"model": "a", "tools": all, "input": [user("go")]})
}

/// A Responses request declaring `tools` in an `additional_tools` item.
fn inline(tools: &[Value]) -> Value {
    json!({"model": "a", "tools": [lookup()], "input": [
        {"type": "additional_tools", "role": "developer", "tools": tools}, user("go")]})
}

fn past_call() -> Value {
    json!({"type": "custom_tool_call", "call_id": "marker_call", "name": NAME, "input": INPUT})
}

fn past_result() -> Value {
    json!({"type": "custom_tool_call_output", "call_id": "marker_call", "output": RESULT})
}

/// A Responses conversation whose past holds `items` beside a function call
/// and its result.
fn history(items: &[Value]) -> Value {
    let mut input = vec![
        user("first"),
        json!({"type": "function_call", "call_id": "call_fn", "name": "lookup",
               "arguments": "{\"q\":\"x\"}"}),
        json!({"type": "function_call_output", "call_id": "call_fn", "output": "3 rows"}),
    ];
    input.extend_from_slice(items);
    input.push(user("next"));
    json!({"model": "a", "tools": [lookup()], "input": input})
}

fn choosing(mut body: Value, choice: Value) -> Value {
    body["tool_choice"] = choice;
    body
}

fn choice() -> Value {
    json!({"type": "custom", "name": NAME})
}

/// Each way a Responses client uses a freeform tool.
fn responses_shapes() -> Vec<(&'static str, Value)> {
    vec![
        ("flat text", top_level(&[text_tool()])),
        ("flat grammar", top_level(&[grammar_tool()])),
        (
            "in a namespace",
            top_level(&[namespace(&json!([grammar_tool()]))]),
        ),
        ("nested Chat shape", top_level(&[chat_tool()])),
        (
            "one name in two namespaces",
            top_level(&[
                namespace(&json!([grammar_tool()])),
                namespace(&json!([text_tool()])),
            ]),
        ),
        (
            "a namespace in a namespace",
            top_level(&[namespace(&json!([namespace(&json!([text_tool()]))]))]),
        ),
        (
            "a namespace without a name",
            top_level(&[unnamed_namespace(&json!([grammar_tool()]))]),
        ),
        (
            "a namespace with a null name",
            top_level(&[
                json!({"type": "namespace", "name": null, "tools": [text_tool(), lookup()]}),
            ]),
        ),
        (
            "a null name beside the nested one",
            choosing(top_level(&[null_named_tool()]), function_choice(NAME)),
        ),
        ("inline flat text", inline(&[text_tool()])),
        ("inline flat grammar", inline(&[grammar_tool()])),
        (
            "inline namespace",
            inline(&[namespace(&json!([grammar_tool()]))]),
        ),
        (
            "choice, flat",
            choosing(top_level(&[text_tool()]), choice()),
        ),
        (
            "choice, inline flat",
            choosing(inline(&[text_tool()]), choice()),
        ),
        (
            "choice, inline namespace",
            choosing(inline(&[namespace(&json!([grammar_tool()]))]), choice()),
        ),
        ("past call", history(&[past_call()])),
        ("past result", history(&[past_result()])),
        (
            "past call and result",
            history(&[past_call(), past_result()]),
        ),
    ]
}

fn messages_nested() -> Value {
    json!({"model": "a", "max_tokens": 64, "messages": [{"role": "user", "content": "go"}],
           "tools": [{"name": "lookup", "input_schema": {"type": "object"}}, chat_tool()]})
}

/// Text a client wrote on its freeform tool, call or result.
const MARKERS: [&str; 6] = [
    NAME,
    "marker_words",
    "marker_grammar",
    "marker_input",
    "marker_call",
    RESULT,
];

fn held(text: &str) -> Vec<&'static str> {
    MARKERS.into_iter().filter(|m| text.contains(m)).collect()
}

// ---------------------------------------------------------------------------
// On a format without a freeform tool
// ---------------------------------------------------------------------------

#[tokio::test]
async fn another_format_is_sent_nothing_of_a_freeform_tool_and_counts_it_once() {
    let mut rows: Vec<(Client, &str, Value)> = responses_shapes()
        .into_iter()
        .map(|(name, body)| (Client::Responses, name, body))
        .collect();
    rows.push((Client::Anthropic, "Messages nested", messages_nested()));
    let mut every_kind = history(&[past_call(), past_result()]);
    every_kind["tools"] = json!([lookup(), text_tool(), chat_tool()]);
    every_kind["input"]
        .as_array_mut()
        .expect("input")
        .push(json!({"type": "additional_tools", "tools": [text_tool(), grammar_tool()]}));
    every_kind["tool_choice"] = choice();
    rows.push((Client::Responses, "every kind at once", every_kind));
    let mut failures = Vec::new();
    for (client, name, body) in rows {
        for target in OTHER_FORMATS {
            let out = build(client, target, &body).await;

            let row = format!("{name} on {target:?}");
            let wire = out.sent.to_string();
            assert!(wire.contains("\"lookup\""), "control, {row}: {wire}");
            let logged = format!("{:?}", out.events);
            for (what, found) in [("sent", held(&wire)), ("logged", held(&logged))] {
                if !found.is_empty() {
                    failures.push(format!("{row}: {what} {found:?}"));
                }
            }
            if out.drops != ["freeform_tool_unrepresentable"] {
                failures.push(format!("{row}: counted {:?}", out.drops));
            }
            if out.warns().len() != 1 {
                failures.push(format!("{row}: {} warnings", out.warns().len()));
            }
            if out.carried.contains(&true) {
                failures.push(format!("{row}: the router takes it as sent"));
            }
        }
    }
    assert_eq!(failures, Vec::<String>::new());
}

#[tokio::test]
async fn a_left_out_freeform_tool_changes_nothing_else_in_the_body() {
    let others = [
        lookup(),
        json!({"type": "web_search"}),
        json!({"type": "web_search_20250305", "name": "web_search"}),
        json!({"type": "bash_20250124", "name": "bash"}),
    ];
    let mut with = others.to_vec();
    with.insert(1, text_tool());
    with.insert(3, namespace(&json!([grammar_tool()])));
    for target in OTHER_FORMATS {
        for choice in [
            json!("auto"),
            json!("required"),
            json!({"type": "function", "name": "lookup"}),
        ] {
            let build_with = |tools: &[Value]| {
                let mut body = history(&[]);
                body["tools"] = json!(tools);
                choosing(body, choice.clone())
            };

            let control = build(Client::Responses, target, &build_with(&others)).await;
            let out = build(Client::Responses, target, &build_with(&with)).await;

            assert_eq!(out.sent, control.sent, "{target:?}, {choice}");
            let mut drops = control.drops.clone();
            drops.insert(0, "freeform_tool_unrepresentable");
            assert_eq!(out.drops, drops, "{target:?}, {choice}");
        }
    }
}

/// A Codex turn holds unmodeled items of other kinds, and function tools in
/// every place a freeform one can stand.
#[tokio::test]
async fn a_turn_without_a_freeform_tool_counts_and_warns_nothing() {
    let inner = json!({"type": "function", "name": "inner", "parameters": {"type": "object"}});
    let body = json!({"model": "a", "tools": [lookup(), namespace(&json!([inner]))], "input": [
        {"type": "additional_tools", "role": "developer", "tools": [
            {"type": "function", "name": "custom", "parameters": {"type": "object"}},
            {"type": "web_search"}]},
        user("go"),
        {"type": "local_shell_call", "call_id": "c1", "status": "completed",
         "action": {"type": "exec", "command": ["ls"]}},
        {"type": "function_call", "call_id": "call_fn", "name": "lookup", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "call_fn", "output": "custom_tool_call"},
        user("next")]});
    for target in OTHER_FORMATS {
        for choice in [json!("auto"), json!({"type": "function", "name": "lookup"})] {
            let out = build(Client::Responses, target, &choosing(body.clone(), choice)).await;

            assert_eq!(out.drops, [""; 0], "{target:?}");
            let freeform = out.warns().iter().any(|e| e.message.contains("freeform"));
            assert!(!freeform, "{target:?}: {:?}", out.warns());
        }
    }
}

/// With `none`, in a spelling the format honors, the client asked for no tool
/// call: a left-out tool costs it nothing, while a past call is lost as ever.
#[tokio::test]
async fn a_client_that_forbids_tool_calls_loses_only_its_past_ones() {
    let mut alone = top_level(&[]);
    alone["tools"] = json!([text_tool()]);
    for target in OTHER_FORMATS {
        for none in [json!("none"), json!({"type": "none"})] {
            // Gemini reads the object form as `AUTO`.
            if target == Target::Gemini && none.is_object() {
                continue;
            }
            for (body, lost) in [
                (top_level(&[text_tool()]), 0),
                (alone.clone(), 0),
                (inline(&[text_tool()]), 0),
                (history(&[past_call()]), 1),
            ] {
                let out = build(Client::Responses, target, &choosing(body, none.clone())).await;

                let row = format!("{target:?}, {none}: {}", out.sent);
                assert_eq!(held(&out.sent.to_string()), [""; 0], "{row}");
                let want = &["freeform_tool_unrepresentable"][..lost];
                assert_eq!(out.drops, want, "{row}");
                assert_eq!(out.warns().len(), lost, "{row}, {:?}", out.warns());
            }
        }
    }
}

/// A forbidding choice is itself still sent where the format has one.
#[tokio::test]
async fn a_forbidding_choice_is_sent_beside_the_tools_that_are_left() {
    for (target, at, want) in [
        (Target::Compat, "/tool_choice", "none"),
        (
            Target::Gemini,
            "/toolConfig/functionCallingConfig/mode",
            "NONE",
        ),
    ] {
        let body = choosing(top_level(&[text_tool()]), json!("none"));

        let out = build(Client::Responses, target, &body).await;

        assert_eq!(out.sent.pointer(at), Some(&json!(want)), "{}", out.sent);
    }
}

/// A container that holds no freeform tool is another tool kind, with the
/// result such a kind always had.
#[tokio::test]
async fn a_nameless_namespace_without_a_freeform_tool_keeps_its_own_class() {
    let container = unnamed_namespace(&json!([lookup()]));
    let body = top_level(std::slice::from_ref(&container));
    for (target, drops) in [
        (Target::Compat, vec!["non_custom_tool_unrepresentable"]),
        (Target::Anthropic, vec![]),
        (Target::Invoke, vec![]),
        (Target::Converse, vec!["builtin_tool_unrepresentable"]),
        (Target::Gemini, vec!["tool_def_unnamed"]),
    ] {
        let out = build(Client::Responses, target, &body).await;

        assert_eq!(out.drops, drops, "{target:?}");
        if drops.is_empty() {
            assert_eq!(out.sent["tools"][1], container, "{target:?}");
        }
    }
}

/// A hosted tool that shares the freeform one's name keeps the choice only
/// where the body carries that hosted tool.
#[tokio::test]
async fn a_name_only_left_out_tools_have_does_not_keep_the_choice() {
    let hosted = json!({"type": "web_search", "name": NAME});
    for target in OTHER_FORMATS {
        for choice in [function_choice(NAME), json!({"type": "tool", "name": NAME})] {
            let body = choosing(top_level(&[hosted.clone(), text_tool()]), choice.clone());

            let out = build(Client::Responses, target, &body).await;

            let is_named = ["/tool_choice", "/toolConfig/toolChoice"]
                .iter()
                .filter_map(|at| out.sent.pointer(at))
                .any(|sent| sent.to_string().contains(NAME));
            assert!(!is_named, "{target:?}, {choice}: {}", out.sent);
        }
    }
}

#[tokio::test]
async fn converse_reads_a_choices_type_before_its_native_keys() {
    let left_out = json!({"name": NAME});
    for (choice, want) in [
        (
            json!({"type": "auto", "tool": left_out}),
            json!({"auto": {}}),
        ),
        (json!({"type": "any", "tool": left_out}), json!({"any": {}})),
        (
            json!({"type": "function", "function": {"name": "lookup"}, "auto": {}}),
            json!({"tool": {"name": "lookup"}}),
        ),
        (
            json!({"type": "tool", "tool": {"name": "lookup"}}),
            json!({"tool": {"name": "lookup"}}),
        ),
    ] {
        let body = choosing(top_level(&[text_tool()]), choice.clone());

        let out = build(Client::Responses, Target::Converse, &body).await;

        let sent = out.sent.pointer("/toolConfig/toolChoice");
        assert_eq!(sent, Some(&want), "{choice}: {}", out.sent);
    }
}

#[tokio::test]
async fn a_body_left_without_a_tool_carries_no_tool_choice() {
    for target in OTHER_FORMATS {
        for choice in [json!("auto"), json!("required"), choice()] {
            let mut top = top_level(&[]);
            top["tools"] = json!([text_tool()]);
            let mut only_inline = inline(&[text_tool()]);
            only_inline
                .as_object_mut()
                .expect("a request")
                .remove("tools");
            for body in [top, only_inline] {
                let out = build(Client::Responses, target, &choosing(body, choice.clone())).await;

                for slot in ["tool_choice", "toolConfig"] {
                    assert!(
                        out.sent.get(slot).is_none(),
                        "{target:?}, {choice}: {}",
                        out.sent
                    );
                }
                if !matches!(target, Target::Anthropic | Target::Invoke) {
                    assert!(out.sent.get("tools").is_none(), "{target:?}: {}", out.sent);
                }
            }
        }
    }
}

/// A past freeform call and its own result are left out together, and the
/// request is served.
#[tokio::test]
async fn a_conversation_with_past_freeform_calls_is_served_by_another_format() {
    for target in OTHER_FORMATS {
        let gateway = Gateway::new(&[(target, Answer::Serves)], false).await;

        let reply = gateway
            .send(Client::Responses, &history(&[past_call(), past_result()]))
            .await;

        assert_eq!(reply.status, StatusCode::OK, "{target:?}: {}", reply.body);
        let received = gateway.received().await;
        assert_eq!(received[0].len(), 1, "{target:?}");
        let wire = received[0][0].to_string();
        assert_eq!(held(&wire), [""; 0], "{target:?}");
        for kept in ["first", "call_fn", "3 rows", "next"] {
            let renamed = target == Target::Gemini && kept == "call_fn";
            assert!(
                renamed || wire.contains(kept),
                "{target:?} lost {kept}: {wire}"
            );
        }
    }
}

/// Freeform items between the parts of a turn neither split it nor move what
/// is around them.
#[tokio::test]
async fn left_out_past_freeform_calls_leave_the_rest_of_the_history_in_order() {
    let call = |n: u8| {
        json!({"type": "function_call", "call_id": format!("call_{n}"), "name": "lookup",
               "arguments": format!("{{\"q\":\"arg_{n}\"}}")})
    };
    let output = |n: u8| {
        json!({"type": "function_call_output", "call_id": format!("call_{n}"),
               "output": format!("out_{n}")})
    };
    let said = |text: &str| {
        json!({"type": "message", "role": "assistant",
               "content": [{"type": "output_text", "text": text}]})
    };
    let kept = [said("said_1"), call(1), call(2), output(1), output(2)];
    let mut mixed = kept.to_vec();
    mixed.insert(4, past_result());
    mixed.insert(2, past_call());
    mixed.extend([past_call(), past_result(), said("said_2")]);
    let plain = [&kept[..], &[said("said_2")]].concat();
    for target in OTHER_FORMATS {
        let control = build(Client::Responses, target, &history(&plain)).await;

        let out = build(Client::Responses, target, &history(&mixed)).await;

        assert_eq!(out.sent, control.sent, "{target:?}");
        let wire = out.sent.to_string();
        let order = ["said_1", "arg_1", "arg_2", "out_1", "out_2", "said_2"];
        let found: Vec<_> = order.iter().map(|text| wire.find(text)).collect();
        assert!(
            found.iter().all(Option::is_some) && found.is_sorted(),
            "{target:?}: {found:?} in {wire}"
        );
    }
}

// ---------------------------------------------------------------------------
// On a Responses upstream
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_responses_upstream_is_sent_the_tools_and_past_items_as_written() {
    for (name, body) in responses_shapes() {
        for target in [API_KEY, CHATGPT] {
            let out = build(Client::Responses, target, &body).await;

            assert_eq!(out.sent["tools"], body["tools"], "{name}, {target:?}");
            assert_eq!(out.sent["input"], body["input"], "{name}, {target:?}");
            assert_eq!(out.drops, [""; 0], "{name}, {target:?}");
        }
    }
}

#[tokio::test]
async fn a_responses_upstream_is_sent_a_choice_naming_a_freeform_tool_as_written() {
    let with_member = json!({"type": "custom", "name": NAME, "x_note": 1});
    let declared = [
        ("flat", top_level(&[text_tool()])),
        (
            "in a namespace",
            top_level(&[namespace(&json!([grammar_tool()]))]),
        ),
        ("inline flat", inline(&[text_tool()])),
    ];
    for (name, body) in declared {
        for choice in [choice(), with_member.clone()] {
            for target in [API_KEY, CHATGPT, MANTLE] {
                let body = choosing(body.clone(), choice.clone());

                let out = build(Client::Responses, target, &body).await;

                let is_native = target != MANTLE;
                let expected = is_native.then_some(&choice);
                assert_eq!(out.sent.get("tool_choice"), expected, "{name}, {target:?}");
                let dropped = out.drops == ["unknown_member_withheld"];
                assert_eq!(dropped, !is_native, "{name}, {target:?}: {:?}", out.drops);
            }
        }
    }
}

/// Every other spelling is still translated, for every client.
#[tokio::test]
async fn a_responses_upstream_is_sent_other_choices_as_before() {
    let function = json!({"type": "function", "name": "lookup"});
    for (choice, want) in [
        (json!("auto"), json!("auto")),
        (json!("required"), json!("required")),
        (
            json!({"type": "function", "name": "lookup"}),
            function.clone(),
        ),
        (json!({"type": "tool", "name": "lookup"}), function.clone()),
        (json!({"type": "custom", "name": ""}), Value::Null),
        (json!({"type": "custom"}), Value::Null),
    ] {
        for target in [API_KEY, CHATGPT] {
            let body = choosing(top_level(&[text_tool()]), choice.clone());

            let out = build(Client::Responses, target, &body).await;

            assert_eq!(out.sent["tool_choice"], want, "{choice}, {target:?}");
        }
    }
    let mut chat = json!({"model": "a", "messages": [{"role": "user", "content": "go"}],
        "tools": [{"type": "function", "function": {"name": "lookup"}}]});
    chat["tool_choice"] = json!({"type": "custom", "name": "lookup"});
    let out = build(Client::Chat, API_KEY, &chat).await;
    assert_eq!(out.sent["tool_choice"], function, "a Chat client");
}

/// A forced call needs a tool to call. `auto` and `none` ask for nothing, so
/// they stay.
#[tokio::test]
async fn a_responses_lane_left_without_a_tool_is_sent_no_forced_choice() {
    let only = |mut body: Value| {
        body.as_object_mut().expect("a request").remove("tools");
        body
    };
    let mut flat = top_level(&[]);
    flat["tools"] = json!([text_tool()]);
    let chat = json!({"model": "a", "messages": [{"role": "user", "content": "go"}],
                      "tools": [chat_tool()]});
    let rows = [
        (Client::Responses, MANTLE, flat.clone(), true),
        (
            Client::Responses,
            MANTLE,
            only(inline(&[text_tool()])),
            true,
        ),
        (Client::Chat, MANTLE, chat.clone(), true),
        (Client::Chat, API_KEY, chat, true),
        (Client::Responses, MANTLE, top_level(&[text_tool()]), false),
        (Client::Responses, API_KEY, flat, false),
    ];
    for (client, target, body, is_left_without) in rows {
        for (choice, want, is_forced) in [
            (json!("required"), "required", true),
            (json!({"type": "any"}), "required", true),
            (json!("auto"), "auto", false),
            (json!("none"), "none", false),
        ] {
            let out = build(client, target, &choosing(body.clone(), choice.clone())).await;

            let expected = (!(is_forced && is_left_without)).then(|| json!(want));
            let row = format!("{client:?}, {target:?}, {choice}: {}", out.sent);
            assert_eq!(out.sent.get("tool_choice"), expected.as_ref(), "{row}");
            let is_forbidden = client_forbids(&choice) && target == API_KEY;
            let is_lossless = target == API_KEY && !is_left_without;
            assert_eq!(out.drops.is_empty(), is_lossless || is_forbidden, "{row}");
        }
    }
}

/// The nested tool of another client is left out here too, at no loss to a
/// client that forbade calling it.
#[tokio::test]
async fn a_responses_lane_counts_no_foreign_tool_the_client_forbade_calling() {
    let nested = json!({"model": "a", "messages": [{"role": "user", "content": "go"}],
                        "tools": [chat_tool()]});
    for target in [API_KEY, CHATGPT] {
        for (choice, lost) in [
            (json!("none"), 0),
            (json!({"type": "none"}), 0),
            (json!("auto"), 1),
        ] {
            let out = build(
                Client::Chat,
                target,
                &choosing(nested.clone(), choice.clone()),
            )
            .await;

            let row = format!("{target:?}, {choice}: {}", out.sent);
            assert_eq!(held(&out.sent.to_string()), [""; 0], "{row}");
            assert_eq!(out.drops, &["unknown_member_withheld"][..lost], "{row}");
            assert_eq!(out.warns().len(), lost, "{row}: {:?}", out.warns());
        }
    }
}

fn client_forbids(choice: &Value) -> bool {
    choice == "none"
}

/// A demand in Converse's own form has no Responses form. Its loss counts as
/// the lane's withhold only where the client's tools were left out.
#[tokio::test]
async fn a_converse_shaped_demand_is_a_withhold_only_without_the_tools_it_needs() {
    let mut left_out = top_level(&[]);
    left_out["tools"] = json!([{"type": "web_search"}]);
    let mut undeclared = top_level(&[]);
    undeclared["tools"] = json!([]);
    for (body, class) in [
        (left_out, "unknown_member_withheld"),
        (undeclared, "tool_choice_shape_unrepresentable"),
        (top_level(&[]), "tool_choice_shape_unrepresentable"),
    ] {
        let body = choosing(body, json!({"any": {}}));

        let out = build(Client::Responses, MANTLE, &body).await;

        assert!(out.sent.get("tool_choice").is_none(), "{}", out.sent);
        assert_eq!(out.drops, [class], "{}", out.sent);
        assert_eq!(out.warns().len(), 1, "{:?}", out.warns());
    }
}

// ---------------------------------------------------------------------------
// Beside a past refusal
// ---------------------------------------------------------------------------

/// A Responses conversation whose past holds a refused turn and then `items`.
fn refused_history(items: &[Value]) -> Value {
    let refused = json!({"type": "message", "role": "assistant", "content": [
        {"type": "refusal", "refusal": "I will not say why."}]});
    history(&[&[refused], items].concat())
}

/// The control is the same history without the freeform items, so this says
/// nothing about how a format is sent the refusal.
#[tokio::test]
async fn a_past_refusal_changes_nothing_about_a_left_out_freeform_call() {
    let (without, with) = (
        refused_history(&[]),
        refused_history(&[past_call(), past_result()]),
    );
    for target in OTHER_FORMATS {
        let (control, control_total) = build_counting(Client::Responses, target, &without).await;
        let (out, total) = build_counting(Client::Responses, target, &with).await;

        assert_eq!(out.sent, control.sent, "{target:?}");
        assert_eq!(control.drops, [""; 0], "{target:?}");
        assert_eq!(out.drops, ["freeform_tool_unrepresentable"], "{target:?}");
        assert_eq!(total, control_total + 1, "{target:?}");
        let warned = out.warns().len();
        assert_eq!(warned, control.warns().len() + 1, "{target:?}");
    }
}

#[tokio::test]
async fn a_responses_upstream_is_sent_a_past_freeform_call_beside_a_refusal() {
    let items = [past_call(), past_result()];
    for target in [API_KEY, CHATGPT] {
        let control = build(Client::Responses, target, &refused_history(&[])).await;
        let out = build(Client::Responses, target, &refused_history(&items)).await;

        let mut expected = control.sent.clone();
        let input = expected["input"].as_array_mut().expect("input");
        let next = input.len() - 1;
        input.splice(next..next, items.clone());
        assert_eq!(out.sent, expected, "{target:?}");
        assert_eq!(out.drops, control.drops, "{target:?}");
    }
}
