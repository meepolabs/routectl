//! The Chat ingress declares exactly the edits its system-message lift
//! makes to the body the openai-compat egress sends back: the egress lowers
//! the lifted prompt into one leading system message.

use axum::http::HeaderMap;
use routectl_core::wire_check::{EditKind, EditSite};
use serde_json::{Value, json};

use crate::alloc_probe::count_allocs;
use crate::ingress::IngressAdapter;
use crate::ingress::openai::{OpenAiIngress, system_lift_edits};

fn lift_edits(body: Value) -> Vec<(String, EditKind)> {
    OpenAiIngress
        .parse_request_value(&HeaderMap::new(), body)
        .expect("parses")
        .routectl_internal
        .declared_edits
        .iter()
        .filter(|e| e.site() == EditSite::SystemMessageLift)
        .map(|e| (e.path().to_string(), e.kind()))
        .collect()
}

fn system(text: &str) -> Value {
    json!({"role": "system", "content": text})
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

/// One row: its name, the client's messages, and the edits expected.
type LiftRow = (&'static str, Vec<Value>, Vec<(&'static str, EditKind)>);

#[test]
fn the_system_lift_declares_exactly_the_edit_the_round_trip_makes() {
    use EditKind::{Add, Remove, Rewrite};

    let parts_system = json!({"role": "system",
                              "content": [{"type": "text", "text": "be brief"}]});
    let rows: [LiftRow; 6] = [
        (
            "one leading text system",
            vec![system("a"), user("hi")],
            vec![],
        ),
        (
            "one leading parts system",
            vec![parts_system, user("hi")],
            vec![("/messages/0/content", Rewrite)],
        ),
        (
            "one system mid-conversation",
            vec![user("hi"), system("a"), user("again")],
            vec![("/messages/0", Add), ("/messages/1", Remove)],
        ),
        (
            "two systems, first leading",
            vec![system("a"), user("hi"), system("b")],
            vec![("/messages/0/content", Rewrite), ("/messages/2", Remove)],
        ),
        (
            "two systems, none leading",
            vec![user("hi"), system("a"), system("b")],
            vec![
                ("/messages/0", Add),
                ("/messages/1", Remove),
                ("/messages/2", Remove),
            ],
        ),
        ("no system", vec![user("hi")], vec![]),
    ];

    for (name, messages, want) in rows {
        let body = json!({"model": "m", "messages": messages});
        let want: Vec<(String, EditKind)> =
            want.into_iter().map(|(p, k)| (p.to_string(), k)).collect();
        assert_eq!(lift_edits(body), want, "{name}");
    }
}

#[test]
fn a_body_with_a_top_level_system_declares_no_lift() {
    let body = json!({"model": "m", "system": "primary",
                      "messages": [system("a"), user("hi")]});

    assert_eq!(lift_edits(body), []);
}

/// Declaring the lift runs on every Chat request before admission is known,
/// so a request whose lift declares nothing allocates nothing for it. The
/// mid-conversation row is the control: it declares an owned path, so the
/// probe sees its allocations.
#[test]
fn a_lift_that_declares_nothing_allocates_nothing() {
    let rows: [(&str, Vec<Value>, bool); 3] = [
        ("no system", vec![user("hi"), user("again")], false),
        (
            "one leading text system",
            vec![system("a"), user("hi")],
            false,
        ),
        (
            "one system mid-conversation",
            vec![user("hi"), system("a"), user("again")],
            true,
        ),
    ];
    for (name, messages, allocates) in rows {
        let body = json!({"model": "m", "messages": messages});
        let mut req: routectl_core::ChatRequest = serde_json::from_value(body).expect("parses");
        let lifted = crate::ingress::lift_system_messages(&mut req);

        let (edits, allocs) = count_allocs(|| system_lift_edits(false, &lifted));

        assert_eq!(edits.is_empty(), !allocates, "{name}");
        assert_eq!(allocs > 0, allocates, "{name}: {allocs} allocations");
    }
}

fn image_part() -> Value {
    json!({"type": "image_url", "image_url": {"url": "https://example.com/a.png"}})
}

fn unknown_part() -> Value {
    json!({"type": "future_block", "payload": {"k": 1}})
}

fn parse(body: Value) -> routectl_core::ChatRequest {
    OpenAiIngress
        .parse_request_value(&HeaderMap::new(), body)
        .expect("parses")
}

fn role_edits(req: &routectl_core::ChatRequest) -> Vec<(String, EditKind)> {
    req.routectl_internal
        .declared_edits
        .iter()
        .filter(|e| e.site() == EditSite::SystemMessageLift)
        .map(|e| (e.path().to_string(), e.kind()))
        .collect()
}

/// A system-voice turn carrying a non-text part is not lifted: `system`
/// holds text only, so the whole turn stays in place with every part, for
/// each egress to forward or count.
#[test]
fn a_system_turn_with_a_non_text_part_stays_in_place_with_every_part() {
    let rows = [
        ("system, image part", "system", image_part()),
        ("system, unknown part", "system", unknown_part()),
        ("developer, image part", "developer", image_part()),
        ("developer, unknown part", "developer", unknown_part()),
    ];
    for (name, role, part) in rows {
        let turn = json!({"role": role,
                          "content": [{"type": "text", "text": "look"}, part.clone()]});
        let body = json!({"model": "m", "messages": [user("hi"), turn]});

        let req = parse(body);

        assert!(req.system.is_none(), "{name}: nothing lifted");
        assert_eq!(req.messages.len(), 2, "{name}");
        let kept = serde_json::to_value(&req.messages[1]).expect("serializes");
        assert_eq!(kept["role"], "system", "{name}");
        assert_eq!(
            kept["content"],
            json!([{"type": "text", "text": "look"}, part]),
            "{name}: every part kept, in order"
        );
    }
}

/// Text-only system turns still lift beside a kept one, and the declaration
/// names only what moved: the kept turn is not an edit, and a kept developer
/// turn declares the role rewrite the egress will send.
#[test]
fn the_lift_declares_only_the_turns_it_moved() {
    use EditKind::{Add, Remove, Rewrite};

    let image_turn = |role: &str| json!({"role": role, "content": [image_part()]});
    let rows: [LiftRow; 3] = [
        (
            "kept system mid-conversation",
            vec![user("hi"), image_turn("system")],
            vec![],
        ),
        (
            "kept developer mid-conversation",
            vec![user("hi"), image_turn("developer")],
            vec![("/messages/1/role", Rewrite)],
        ),
        (
            "lifted text system beside a kept one",
            vec![user("hi"), system("a"), image_turn("system"), system("b")],
            vec![
                ("/messages/0", Add),
                ("/messages/1", Remove),
                ("/messages/3", Remove),
            ],
        ),
    ];
    for (name, messages, want) in rows {
        let req = parse(json!({"model": "m", "messages": messages}));
        let want: Vec<(String, EditKind)> =
            want.into_iter().map(|(p, k)| (p.to_string(), k)).collect();
        assert_eq!(role_edits(&req), want, "{name}");
    }
}

#[test]
fn the_ingress_records_the_client_index_of_each_message_left_after_the_lift() {
    let rows: [(&str, Value, Vec<usize>); 4] = [
        (
            "no system",
            json!({"model": "m", "messages": [user("a"), user("b")]}),
            vec![0, 1],
        ),
        (
            "leading and mid-conversation systems",
            json!({"model": "m",
                   "messages": [system("a"), user("b"), system("c"), user("d")]}),
            vec![1, 3],
        ),
        (
            "a system that stays in place",
            json!({"model": "m",
                   "messages": [user("a"),
                                {"role": "system", "content": [image_part()]},
                                user("b")]}),
            vec![0, 1, 2],
        ),
        (
            "top-level system with a system turn",
            json!({"model": "m", "system": "primary",
                   "messages": [system("a"), user("b")]}),
            vec![1],
        ),
    ];

    for (name, body, want) in rows {
        let req = parse(body);
        assert_eq!(req.routectl_internal.chat_message_indices, want, "{name}");
        assert_eq!(req.messages.len(), want.len(), "{name}");
    }
}

/// The member removals anthropic-api declares for the Chat `client` body, whose
/// marker members it withholds, and the marker findings left when the
/// client body, minus the member at `withheld`, is diffed with only those
/// declarations (or none, with `declare` false).
fn marker_member_outcome(
    client: &Value,
    withheld: &str,
    declare: bool,
) -> (Vec<String>, Vec<String>) {
    use routectl_core::Provider;
    use routectl_core::wire_check::{LaneClass, Leg, WireTap, diff};
    use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};

    let mut req = parse(client.clone());
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let sent = AnthropicApiProvider::new(AnthropicApiConfig::new("anthropic:test", "k"))
        .normalize_request(&req)
        .expect("anthropic-api body");
    assert!(
        !sent.to_string().contains("scope"),
        "premise: the member is withheld: {sent}"
    );
    let member_strips: Vec<_> = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.site() == EditSite::CacheMarkerMemberStrip)
        .cloned()
        .collect();
    let (parent, member) = withheld.rsplit_once('/').expect("a member pointer");
    let mut without = client.clone();
    without
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .expect("the marker is an object")
        .remove(member)
        .expect("the client marker carries the member");
    let edits = if declare {
        member_strips.clone()
    } else {
        Vec::new()
    };
    let findings = diff(client, &without, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_string())
        .collect();
    let declared = member_strips.iter().map(|e| e.path().to_string()).collect();
    (declared, findings)
}

fn system_then_marked_user() -> Value {
    json!({"model": "claude-sonnet-4-5", "max_tokens": 64, "messages": [
        system("rules"),
        {"role": "user", "content": [
            {"type": "text", "text": "a"},
            {"type": "text", "text": "b",
             "cache_control": {"type": "ephemeral", "scope": "global"}},
        ]},
    ]})
}

const CLIENT_SCOPE: &str = "/messages/1/content/1/cache_control/scope";

#[test]
fn a_withheld_marker_member_after_a_lifted_system_turn_is_declared_at_its_client_index() {
    // Arrange
    let client = system_then_marked_user();

    // Act
    let (declared, findings) = marker_member_outcome(&client, CLIENT_SCOPE, true);

    // Assert
    assert_eq!(declared, [CLIENT_SCOPE]);
    assert!(findings.is_empty(), "{findings:?}");
}

/// Positive control for the row above: without the declaration the diff
/// reports the withheld member at that client path.
#[test]
fn an_undeclared_withheld_marker_member_is_reported_at_its_client_index() {
    let client = system_then_marked_user();

    let (_, findings) = marker_member_outcome(&client, CLIENT_SCOPE, false);

    assert_eq!(findings, [CLIENT_SCOPE]);
}
