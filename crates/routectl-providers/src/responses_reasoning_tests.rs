//! What counts as a lost reasoning control, judged against the display the
//! body ships, and which requests carry a remainder at all.

use routectl_core::RequestProvenance;
use serde_json::json;

use super::test_support::{remainder_strips, request_edits, responses_request, tapped};
use super::{account_reasoning_remainder, reasoning_remainder};

#[test]
fn a_summary_counts_as_lost_only_when_the_body_does_not_carry_it() {
    let rows = [
        (
            "auto shipped summarized",
            json!({"summary": "auto"}),
            Some("summarized"),
            false,
        ),
        (
            "concise shipped summarized",
            json!({"summary": "concise"}),
            Some("summarized"),
            false,
        ),
        (
            "legacy spelling shipped summarized",
            json!({"generate_summary": "detailed"}),
            Some("summarized"),
            false,
        ),
        (
            "auto with no display shipped",
            json!({"summary": "auto"}),
            None,
            true,
        ),
        (
            "auto under another display",
            json!({"summary": "auto"}),
            Some("omitted"),
            true,
        ),
        (
            "none with no summarized display",
            json!({"summary": "none"}),
            None,
            false,
        ),
        (
            "none beside a summarized display",
            json!({"summary": "none"}),
            Some("summarized"),
            true,
        ),
        (
            "an unknown summary value",
            json!({"summary": "verbose"}),
            Some("summarized"),
            true,
        ),
        (
            "context beside a shipped summary",
            json!({"summary": "auto", "context": "all_turns"}),
            Some("summarized"),
            true,
        ),
        ("mode alone", json!({"mode": "pro"}), None, true),
        (
            "an unknown sub-key",
            json!({"future_knob": 1}),
            Some("summarized"),
            true,
        ),
    ];
    for (name, reasoning, display, lost) in rows {
        // Arrange
        let req = responses_request("claude-x", &reasoning, &json!({}));

        // Act
        let counted = account_reasoning_remainder(&req, display);

        // Assert
        assert_eq!(counted, lost, "{name}");
    }
}

#[test]
fn only_a_responses_request_carries_a_remainder() {
    for (provenance, expected) in [
        (RequestProvenance::ResponsesIngress, true),
        (RequestProvenance::AnthropicIngress, false),
        (RequestProvenance::OpenaiIngress, false),
        (RequestProvenance::Library, false),
    ] {
        // Arrange
        let mut req = responses_request("claude-x", &json!({"context": "all_turns"}), &json!({}));
        req.routectl_internal.provenance = provenance;
        let (req, tap) = tapped(&req);

        // Act
        let carried = reasoning_remainder(&req).is_some();
        let counted = account_reasoning_remainder(&req, None);

        // Assert
        assert_eq!(carried, expected, "{provenance:?}");
        assert_eq!(counted, expected, "{provenance:?}");
        assert_eq!(
            remainder_strips(&request_edits(&tap)),
            usize::from(expected),
            "{provenance:?}"
        );
    }
}
