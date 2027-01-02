//! A tool that is no function reaches a Claude body only from a client of
//! Claude's format. From any other client the target is not sent it, so its
//! answer says nothing about the tool, while a restriction on the tool still
//! moves the turn, as on Bedrock Converse.

use super::*;

const CLAUDE_LANES: [Lane; 3] = [Lane::Anthropic, Lane::Invoke, Lane::Converse];

fn bash() -> ToolDef {
    ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}))
}

fn computer() -> ToolDef {
    ToolDef::Other(json!({"type": "computer_20250124", "name": "computer",
                          "display_width_px": 800, "display_height_px": 600}))
}

fn turn(from: RequestProvenance, tool: ToolDef) -> ChatRequest {
    request(from, vec![function_tool("shell"), tool])
}

const CLIENTS: [(RequestProvenance, bool); 3] = [
    (RequestProvenance::AnthropicIngress, true),
    (RequestProvenance::ResponsesIngress, false),
    (RequestProvenance::OpenaiIngress, false),
];

#[tokio::test]
async fn a_success_settles_a_lapsed_restriction_only_on_a_tool_that_was_sent() {
    for (key, tool) in [("bash", bash()), ("computer_use", computer())] {
        for lane in CLAUDE_LANES {
            for (from, is_sent) in CLIENTS {
                let row = format!("{key} {lane:?} {from:?}");
                let lapsed = [(lane, Restriction::Lapsed)];
                let chain = Chain::restricting(key, &lapsed, vec![lane.answer()]).await;

                let out = chain.complete(turn(from, tool.clone())).await;

                assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                assert_eq!(chain.wire_tools(0).await.len(), 1 + usize::from(is_sent));
                let entry = chain.entry(key);
                let is_resident = entry
                    .as_ref()
                    .is_some_and(|e| e.verdict == EntryVerdict::Negative);
                assert_eq!(is_resident, !is_sent, "{row}: {entry:?}");
                assert!(!entry.is_some_and(|e| is_resident && e.in_flight), "{row}");
            }
        }
    }
}

#[tokio::test]
async fn a_rejection_naming_a_tool_teaches_only_where_the_tool_was_sent() {
    for (from, is_sent) in CLIENTS {
        let rejection = ResponseTemplate::new(400)
            .insert_header("x-amzn-errortype", "ValidationException")
            .set_body_json(json!({
                "message": "tool type 'bash_20250124' is not supported for this model"}));
        let open = [(Lane::Invoke, Restriction::None)];
        let chain = Chain::restricting("bash", &open, vec![rejection]).await;

        let out = chain.complete(turn(from, bash())).await;

        assert!(out.result.is_err(), "{from:?}");
        assert_eq!(chain.hits().await, [1], "{from:?}");
        assert_eq!(chain.entry("bash").is_some(), is_sent, "{from:?}");
    }
}

#[tokio::test]
async fn a_restriction_on_a_tool_moves_the_turn_whether_or_not_the_target_is_sent_it() {
    for lane in CLAUDE_LANES {
        for restriction in [Restriction::Configured, Restriction::Learned] {
            for (from, _) in CLIENTS {
                let lanes = [(lane, restriction), (Lane::Responses, Restriction::None)];
                let answers = vec![lane.answer(), Lane::Responses.answer()];
                let chain = Chain::restricting("bash", &lanes, answers).await;

                let out = chain.complete(turn(from, bash())).await;

                let row = format!("{lane:?} {restriction:?} {from:?}");
                assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                assert_eq!(chain.hits().await, [0, 1], "{row}");
            }
        }
    }
}
