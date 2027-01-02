//! A choice that limits a turn to some of its tools, from the router to the body
//! a target receives: when the search it names is removed, and when a target
//! refuses the call it demands.

use routectl_core::RequestObservation;

use super::super::forced_choice_evidence_tests::refusal;
use super::super::freeform_routing_tests::FORCED;
use super::*;

const LOST_CHOICE: &str = "tool_choice_shape_unrepresentable";

fn list(mode: &str, entries: Value) -> Value {
    json!({"type": "allowed_tools", "mode": mode, "tools": entries})
}

fn dated_entry() -> Value {
    json!({"type": "web_search_20250305"})
}

fn shell_entry() -> Value {
    json!({"type": "function", "name": "shell"})
}

/// The tools and the choice of the last body `target` received.
async fn last_sent(chain: &Chain, target: usize) -> (Vec<String>, Value) {
    let received = chain.servers[target].received_requests().await;
    let received = received.expect("recording");
    let body: Value =
        serde_json::from_slice(&received.last().expect("a request").body).expect("JSON body");
    let choice = ["/tool_choice", "/toolConfig/toolChoice"]
        .iter()
        .find_map(|slot| body.pointer(slot).cloned());
    (chain.wire_tools(target).await, choice.unwrap_or_default())
}

struct Row {
    name: &'static str,
    lane: Lane,
    req: ChatRequest,
    tools: Vec<&'static str>,
    choice: Value,
    /// Whether the choice is counted as lost.
    is_counted: bool,
}

fn rows() -> Vec<Row> {
    let row = |name, lane, choice, tools, wire, is_counted| Row {
        name,
        lane,
        req: choosing(claude_code(), choice),
        tools,
        choice: wire,
        is_counted,
    };
    let of_search = || list("auto", json!([dated_entry()]));
    let of_both = |mode: &str| list(mode, json!([dated_entry(), shell_entry()]));
    let free = json!({"type": "custom", "name": "free", "format": {"type": "text"}});
    let beside_unsent = request(
        RequestProvenance::AnthropicIngress,
        vec![ToolDef::Other(free), dated()],
    );
    vec![
        row(
            "list of search alone",
            Lane::Converse,
            of_search(),
            vec!["shell"],
            Value::Null,
            true,
        ),
        row(
            "required list of both",
            Lane::Converse,
            of_both("required"),
            vec!["shell"],
            json!({"tool": {"name": "shell"}}),
            false,
        ),
        row(
            "auto list of both",
            Lane::Converse,
            of_both("auto"),
            vec!["shell"],
            Value::Null,
            true,
        ),
        row(
            "own none",
            Lane::Converse,
            json!({"type": "none"}),
            vec![],
            Value::Null,
            false,
        ),
        Row {
            name: "search the only tool that is sent",
            lane: Lane::Converse,
            req: choosing(beside_unsent, of_search()),
            tools: vec![],
            choice: Value::Null,
            is_counted: true,
        },
        row(
            "list of search alone, another format",
            Lane::Invoke,
            of_search(),
            vec!["shell"],
            json!({"type": "none"}),
            false,
        ),
    ]
}

fn observed(mut req: ChatRequest) -> (ChatRequest, RequestObservation) {
    let slot = RequestObservation::new();
    req.routectl_internal.observation = Some(slot.clone());
    (req, slot)
}

fn lost_choices(slot: &RequestObservation) -> usize {
    let kinds = slot.snapshot().translation_drop_kinds;
    kinds
        .iter()
        .filter(|(_, class)| *class == LOST_CHOICE)
        .count()
}

#[tokio::test]
async fn a_list_that_loses_a_search_known_to_be_refused_never_costs_the_other_tools() {
    for row in rows() {
        for stream in [false, true] {
            // Arrange
            let name = format!("{} stream={stream}", row.name);
            let chain = start(&[(row.lane, Restriction::Learned)], stream).await;
            let (req, slot) = observed(row.req.clone());

            // Act
            let (served, _) = send(&chain, req, stream).await;

            // Assert
            assert!(served.is_ok(), "{name}: {served:?}");
            assert_eq!(chain.hits().await, [1], "{name}");
            let (tools, choice) = last_sent(&chain, 0).await;
            assert_eq!(tools, row.tools, "{name}");
            assert_eq!(choice, row.choice, "{name}");
            assert_eq!(lost_choices(&slot), usize::from(row.is_counted), "{name}");
        }
    }
}

/// The first attempt sends the search, the second goes without it: a loss both
/// have is one loss of the request.
#[tokio::test]
async fn a_list_that_loses_a_search_refused_now_never_costs_the_other_tools() {
    for row in rows() {
        if row.name == "own none" {
            continue;
        }
        for stream in [false, true] {
            // Arrange
            let name = format!("{} stream={stream}", row.name);
            let chain = start(&[(row.lane, OPEN)], stream).await;
            refuse_search(&chain, 0, row.lane, stream).await;
            let (req, slot) = observed(row.req.clone());

            // Act
            let (served, _) = send(&chain, req, stream).await;

            // Assert
            assert!(served.is_ok(), "{name}: {served:?}");
            assert_eq!(searches_sent(&chain, 0).await, [true, false], "{name}");
            let (tools, choice) = last_sent(&chain, 0).await;
            assert_eq!(tools, row.tools, "{name}");
            assert_eq!(choice, row.choice, "{name}");
            // Any format counts the first attempt's `auto` list or widened
            // `required` one.
            assert_eq!(lost_choices(&slot), 1, "{name}");
        }
    }
}

/// What a turn whose first target refuses a forced call comes to.
async fn refused(
    lane: Lane,
    choice: Value,
    stream: bool,
) -> (bool, Vec<usize>, Vec<String>, Value) {
    let lanes = [(lane, OPEN), (Lane::Gemini, OPEN)];
    let answers = vec![
        refusal(lane).expect("a known refusal"),
        success(Lane::Gemini, stream),
    ];
    let chain = Chain::answering(&lanes, answers).await;
    let tools = vec![function_tool("shell"), function_tool("look")];
    let req = choosing(request(RequestProvenance::OpenaiIngress, tools), choice);

    let (served, meta) = send(&chain, req, stream).await;

    let learned = learned_keys(&meta)
        .into_iter()
        .map(str::to_string)
        .collect();
    let (_, choice) = last_sent(&chain, 0).await;
    (served.is_ok(), chain.hits().await, learned, choice)
}

#[tokio::test]
async fn a_required_list_a_target_refuses_is_learned_and_falls_back_as_the_plain_choice_does() {
    let named = json!({"type": "function", "function": {"name": "shell"}});
    let look = json!({"type": "function", "name": "look"});
    let pairs = [
        (
            json!("required"),
            list("required", json!([shell_entry(), look])),
        ),
        (named, list("required", json!([shell_entry()]))),
    ];
    for lane in [Lane::Anthropic, Lane::Invoke, Lane::Converse, Lane::Chat] {
        for (plain, listed) in &pairs {
            for stream in [false, true] {
                let expected = refused(lane, plain.clone(), stream).await;
                let actual = refused(lane, listed.clone(), stream).await;

                assert_eq!(actual, expected, "{lane:?} {listed} stream={stream}");
                assert_eq!(expected.2, [FORCED], "{lane:?} {plain}: premise");
                assert_eq!(expected.1, [1, 1], "{lane:?} {plain}: premise");
            }
        }
    }
}

/// The body demands no call, so its answer says nothing about one.
#[tokio::test]
async fn a_required_list_of_nothing_that_is_sent_leaves_a_refused_forced_choice_alone() {
    let absent = list("required", json!([{"type": "function", "name": "absent"}]));
    for lane in [
        Lane::Anthropic,
        Lane::Invoke,
        Lane::Converse,
        Lane::Chat,
        Lane::Gemini,
        Lane::ResponsesMantle,
    ] {
        for stream in [false, true] {
            // Arrange
            let name = format!("{lane:?} stream={stream}");
            let lapsed = [(lane, Restriction::Lapsed)];
            let answers = vec![success(lane, stream)];
            let chain = Chain::restricting(FORCED, &lapsed, answers).await;
            let tools = vec![function_tool("shell")];
            let req = request(RequestProvenance::OpenaiIngress, tools);

            // Act
            let (served, meta) = send(&chain, choosing(req, absent.clone()), stream).await;

            // Assert
            assert!(served.is_ok(), "{name}: {served:?}");
            assert_eq!(chain.wire_tools(0).await, ["shell"], "{name}");
            assert_eq!(chain.router.metrics.probe_attempts_total(), 0, "{name}");
            assert!(meta.cleared_capabilities.is_empty(), "{name}");
            let entry = chain.entry(FORCED).expect("the refusal stays");
            assert_eq!(entry.verdict, EntryVerdict::Negative, "{name}");
        }
    }
}

/// The body `lane` receives for a Chat client's `choice` among three tools.
async fn body_for(lane: Lane, choice: Option<&Value>, stream: bool) -> Value {
    let chain = start(&[(lane, OPEN)], stream).await;
    let tools = ["shell", "look", "other"].map(function_tool).to_vec();
    let mut req = request(RequestProvenance::OpenaiIngress, tools);
    req.tool_choice = choice.cloned();
    let (served, _) = send(&chain, req, stream).await;
    assert!(served.is_ok(), "{lane:?} {choice:?}: {served:?}");
    let received = chain.servers[0].received_requests().await;
    serde_json::from_slice(&received.expect("recording")[0].body).expect("JSON body")
}

/// The rest of the body is that of the plain choice too. OpenAI's own format is
/// sent the list, and Gemini the names of one that demands a call.
#[tokio::test]
async fn whole_and_streamed_a_list_is_sent_as_the_plain_choice_or_in_the_formats_own_form() {
    let named = |name: &str| json!({"type": "function", "function": {"name": name}});
    let rows = [
        ("required", vec!["shell", "look"], Some(json!("required"))),
        ("required", vec!["shell"], Some(named("shell"))),
        ("auto", vec!["shell", "look"], None),
        ("auto", vec!["shell"], None),
    ];
    for lane in [
        Lane::Anthropic,
        Lane::Invoke,
        Lane::Converse,
        Lane::ConverseOther,
        Lane::Chat,
        Lane::Gemini,
        Lane::ResponsesMantle,
        Lane::Responses,
    ] {
        for (mode, names, plain) in &rows {
            let entries: Vec<Value> = names.iter().map(|name| named(name)).collect();
            let listed = json!({"type": "allowed_tools",
                                "allowed_tools": {"mode": mode, "tools": entries}});
            for stream in [false, true] {
                let mut want = body_for(lane, plain.as_ref(), stream).await;
                match lane {
                    Lane::Responses => {
                        let flat = names.iter().map(|n| json!({"type": "function", "name": n}));
                        want["tool_choice"] = list(mode, flat.collect());
                    }
                    Lane::Gemini if *mode == "auto" => {
                        want["toolConfig"] = json!({"functionCallingConfig": {"mode": "AUTO"}});
                    }
                    Lane::Gemini => {
                        want["toolConfig"] = json!({"functionCallingConfig":
                            {"mode": "ANY", "allowedFunctionNames": names}});
                    }
                    _ => {}
                }

                let sent = body_for(lane, Some(&listed), stream).await;

                assert_eq!(sent, want, "{lane:?} {listed} stream={stream}");
            }
        }
    }
}
