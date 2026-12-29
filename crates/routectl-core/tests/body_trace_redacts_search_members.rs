//! Emit-path coverage for a search's place, cited text and encrypted index in
//! the four body traces. A dedicated binary so the process-frozen
//! prompt-redaction toggle can be pinned ON.

use routectl_core::{
    trace_egress_body, trace_ingress_body, trace_outgoing_body, trace_upstream_success_body,
};
use routectl_testkit::capture_events;
use serde_json::{Value, json};

const SENTINEL: &str = "SENTINEL-SEARCH-TEXT-4d7e";

/// A body in each client format that holds every member: what its search is
/// given, and what a reply to it names.
fn bodies() -> [(&'static str, Value); 3] {
    let place = json!({"type": "approximate", "city": SENTINEL});
    let cited = json!({"type": "new_block", "cited_text": SENTINEL, "encrypted_index": SENTINEL,
        "citation": {"type": "new_location", "title": SENTINEL}});
    [
        (
            "anthropic",
            json!({"model": "visible-model", "content": [cited],
                "tools": [{"type": "web_search_20250305", "name": "web_search", "max_uses": 5,
                    "user_location": place}]}),
        ),
        (
            "openai-responses",
            json!({"model": "visible-model", "output": [cited],
                "tools": [{"type": "web_search", "name": "web_search", "max_uses": 5,
                    "user_location": place}]}),
        ),
        (
            "openai",
            json!({"model": "visible-model", "choices": [{"index": 0, "delta": cited}],
                "tools": [{"type": "function", "name": "web_search", "max_uses": 5}],
                "web_search_options": {"near": SENTINEL, "user_location":
                    {"type": "approximate", "approximate": {"city": SENTINEL}}}}),
        ),
    ]
}

#[test]
fn body_traces_hide_the_search_members_and_keep_structure() {
    // SAFETY: the only test in this binary, so no other thread touches the
    // environment concurrently.
    unsafe { std::env::set_var("ROUTECTL_LOG_REDACT_PROMPTS", "1") };
    for (format, body) in bodies() {
        let before = body.clone();

        let events = capture_events(|| {
            trace_ingress_body(format, &body);
            trace_outgoing_body("kind", "prov-1", &body);
            trace_upstream_success_body("kind", "prov-1", &body);
            trace_egress_body(format, &body);
        });

        let messages: Vec<&str> = events.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            [
                "ingress request body",
                "outgoing request body",
                "upstream success body",
                "egress response body",
            ],
            "{format}"
        );
        for event in &events {
            let traced = event.field("body").expect("body field");
            let row = format!("{format}, {}", event.message);
            assert!(!traced.contains(SENTINEL), "{row}: {traced}");
            for visible in [
                "visible-model",
                "web_search",
                "\"max_uses\":5",
                "approximate",
                "new_block",
            ] {
                assert!(traced.contains(visible), "{row} lost {visible}: {traced}");
            }
        }
        assert_eq!(body, before, "{format}");
    }
}
