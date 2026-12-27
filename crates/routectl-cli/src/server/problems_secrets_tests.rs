//! A marker planted at every place a client or a provider writes, one place
//! and one request at a time through the running daemon, and looked for in
//! everything the problem list adds: the panel's bytes, the `Debug` text of
//! its types and the log.

use std::collections::BTreeSet;
use std::sync::Arc;

use parking_lot::Mutex;
use routectl_core::wire_check::IngressDialect;
use routectl_core::wire_check::outline_bodies::body_of;
use routectl_core::wire_check::outline_planting::{MARK, MARKERS, PLANTS, Plant, places, planted};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::{Value, json};

use super::observation_reconcile_daemon_tests::WAIT;
use super::problems_rig_tests::{
    ALIAS, Answer, Client, Rig, Target, Wire, chat_chunk, chunked, events, head,
};

/// The traces that show whole bodies on purpose.
const BODY_TRACES: [&str; 4] = [
    "ingress request body",
    "outgoing request body",
    "upstream success body",
    "egress response body",
];

const fn dialect(client: Client) -> IngressDialect {
    match client {
        Client::Messages => IngressDialect::Anthropic,
        Client::Chat => IngressDialect::Chat,
        Client::Responses => IngressDialect::Responses,
    }
}

/// Wait until the list has counted `count` rows' sightings, and how many it
/// has then: a request can add to several rows, all at once.
async fn counted(rig: &Rig, count: u64, case: &str) -> u64 {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let seen = rig.store.snapshot().rows.iter().map(|row| row.count).sum();
        if seen >= count {
            return seen;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{case}: never listed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}

/// Distinct lines of the panel's bytes and of the list's `Debug` text that
/// hold the marker.
async fn marked(rig: &Rig) -> BTreeSet<String> {
    let panel = rig.panel().await.to_string();
    let debug = format!("{:?} {:?}", rig.store, rig.store.snapshot());
    assert!(
        debug.contains("RowKey"),
        "the rows are in the text searched"
    );
    [panel, debug]
        .iter()
        .flat_map(|text| text.split("\\n"))
        .filter(|line| line.contains(MARK))
        .map(str::to_owned)
        .collect()
}

/// Columns of the usage rows that hold the marker.
fn marked_columns(rig: &Rig) -> BTreeSet<String> {
    let db = routectl_usage::open_readonly(&rig.daemon.usage_db).expect("read-only open");
    let mut query = db
        .conn()
        .prepare("SELECT * FROM requests")
        .expect("prepare");
    let names: Vec<String> = query.column_names().map(str::to_owned).collect();
    let mut rows = query.query([]).expect("query");
    let mut marked = BTreeSet::new();
    while let Some(row) = rows.next().expect("a row") {
        for (at, name) in names.iter().enumerate() {
            if format!("{:?}", row.get_ref(at).expect("a column")).contains(MARK)
                || row
                    .get::<_, String>(at)
                    .is_ok_and(|text| text.contains(MARK))
            {
                marked.insert(name.clone());
            }
        }
    }
    marked
}

/// How the log lines begin that quote a client or a provider and are not the
/// list's.
const QUOTING_LINES: [&str; 24] = [
    "routectl_cli::handlers::ingress_handle: response normalization failed; suppressed in HTTP response",
    "routectl_cli::handlers::ingress_handle: upstream error sanitized in HTTP response",
    "routectl_cli::handlers::request_finished_log: request finished",
    "routectl_cli::ingress::anthropic::parse: anthropic ingress: thinking.display not modeled by reasoning",
    "routectl_cli::ingress::anthropic::parse: anthropic ingress: unrecognized thinking.type; canonical rea",
    "routectl_cli::ingress::anthropic::stream: anthropic ingress: dropping second finish_reason",
    "routectl_cli::ingress::openai_responses::parse: openai-responses ingress: preserving unmodeled input item ki",
    "routectl_core::log_safe: stream summary",
    "routectl_core::log_safe: structural summary",
    "routectl_core::log_safe: upstream error body",
    "routectl_providers::anthropic_api::sse: anthropic SSE: unknown top-level event; sink-draining",
    "routectl_providers::anthropic_api::sse_opaque: anthropic SSE: opaque block closed",
    "routectl_providers::anthropic_api::sse_unknown: anthropic SSE: opening forward-compat opaque content block",
    "routectl_providers::anthropic_api::types_sse: anthropic SSE event: known tag failed typed deserialize; pre",
    "routectl_providers::openai_compat::request: openai-compat egress: client extras this wire has no slot fo",
    "routectl_providers::openai_compat::request: openai-compat egress: tool cache_control dropped (Anthropic-",
    "routectl_providers::openai_compat::wire_lift: openai-compat egress: dropping unrepresentable shape",
    "routectl_providers::openai_compat::wire_lift::content: openai-compat egress: forwarding an unmodeled content block",
    "routectl_providers::openai_compat::wire_lift::response_format: openai-compat egress: dropping unrecognized output format ty",
    "routectl_providers::openai_compat::wire_lift::tool_choice: openai-compat egress: unrecognized tool_choice shape dropped",
    "routectl_providers::upstream_log: upstream error",
    "routectl_router::router::dispatch: router failure class decision",
    "routectl_router::router::dispatch_loop: chain exhausted; no fallback target available; request will",
    "routectl_router::router::dispatch_loop: retry decision",
];

/// Columns of a usage row that quote one and are not the list's.
const QUOTING_COLUMNS: [&str; 4] = ["alias", "requested_model", "session_id", "finish_reason"];

/// No log line and no usage column beyond the known ones holds the marker,
/// once the row of `last` is written.
async fn assert_no_new_mark(rig: &Rig, lines: &[CapturedEvent], last: &str, case: &str) {
    rig.daemon.await_row(last).await;
    let (quoting, _) = marked_lines(lines);
    let is_new = |known: &[&str], found: &str| !known.iter().any(|k| found.starts_with(k));
    let lines: Vec<_> = quoting
        .iter()
        .filter(|l| is_new(&QUOTING_LINES, l))
        .collect();
    let columns = marked_columns(rig);
    let columns: Vec<_> = columns
        .iter()
        .filter(|c| is_new(&QUOTING_COLUMNS, c))
        .collect();
    assert!(
        lines.is_empty() && columns.is_empty(),
        "{case}: {lines:#?} {columns:?}"
    );
}

/// The messages of routectl's own lines that hold the marker, body traces
/// aside; and whether a body trace held it.
fn marked_lines(lines: &[CapturedEvent]) -> (BTreeSet<String>, bool) {
    let marked = lines
        .iter()
        .filter(|line| line.target.starts_with("routectl"))
        .filter(|line| format!("{line:?}").contains(MARK));
    let (bodies, others): (Vec<_>, Vec<_>) =
        marked.partition(|line| BODY_TRACES.contains(&line.message.as_str()));
    let others = others
        .iter()
        .map(|line| format!("{}: {}", line.target, line.message))
        .collect();
    (others, !bodies.is_empty())
}

#[tokio::test]
async fn nothing_a_client_writes_reaches_the_list_except_a_plain_setting_name() {
    for client in Client::ALL {
        let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unreadable)]).await;
        let mut body = body_of(dialect(client));
        body["model"] = json!(ALIAS);
        body["stream"] = json!(false);
        let (mut listed, mut seen, mut shown) = (0, 0, 0);
        let mut named = BTreeSet::new();
        let mut last = String::new();
        let ((), lines) = with_capture(async {
            for (at, place) in places(&body).iter().enumerate() {
                for (turn, plant) in PLANTS.into_iter().enumerate() {
                    let marker = MARKERS[(at + turn) % MARKERS.len()];
                    let Some(body) = planted(&body, place, plant, marker) else {
                        continue;
                    };
                    let answer = rig.post(client, marker_id(at, turn).as_str(), &body);
                    let answer = answer.send().await.expect("an answer");
                    let status = answer.status().as_u16();
                    answer.bytes().await.expect("a body");
                    if status != 502 {
                        continue;
                    }
                    listed += 1;
                    last = marker_id(at, turn);
                    seen = counted(&rig, seen + 1, place).await;

                    let found = marked(&rig).await;

                    let is_name = place.is_empty() && plant == Plant::NewMember
                        || place.matches('/').count() == 1 && plant == Plant::Name;
                    let is_plain = MARKERS[..2].contains(&marker);
                    // A row keeps the outline of an earlier request that did
                    // name a setting so, so only a new line counts.
                    let new: Vec<_> = found.difference(&named).cloned().collect();
                    if is_name && is_plain {
                        shown += 1;
                        assert!(new.len() <= 1, "{client:?} {place} {plant:?}: {new:?}");
                        assert!(!found.is_empty(), "{client:?} {place} {plant:?}");
                        named.extend(new);
                    } else {
                        assert!(new.is_empty(), "{client:?} {place} {plant:?}: {new:?}");
                    }
                }
            }
        })
        .await;
        assert!(listed > 100 && shown > 0, "{client:?}: {listed} {shown}");
        assert!(marked_lines(&lines).1, "the traced bodies hold the marker");
        assert_no_new_mark(&rig, &lines, &last, &format!("{client:?}")).await;
    }
}

fn marker_id(at: usize, turn: usize) -> String {
    format!("r-{at}-{turn}")
}

#[tokio::test]
async fn no_header_a_client_sends_reaches_the_list() {
    let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unreadable)]).await;
    let client = Client::Messages;
    let mut count = 0;
    for marker in &MARKERS[..2] {
        for agent in ["claude-cli/", "codex_cli_rs/", ""] {
            let request = rig
                .post(client, marker, &client.body(false))
                .header("user-agent", format!("{agent}{marker} (x)"));
            let request = [
                "anthropic-beta",
                "x-session-id",
                "x-claude-code-session-id",
                "origin",
            ]
            .into_iter()
            .fold(request, |request, name| request.header(name, *marker));

            request
                .send()
                .await
                .expect("an answer")
                .bytes()
                .await
                .expect("a body");
            count = counted(&rig, count + 1, agent).await;

            assert_eq!(marked(&rig).await, BTreeSet::new(), "{agent}{marker}");
        }
    }
}

/// Every request here is listed whatever its reply holds: `client` loses
/// something on `wire`, or the wire check misses a member.
#[tokio::test]
async fn nothing_a_provider_writes_reaches_the_list() {
    let rows = [
        (Wire::Chat, Client::Chat),
        (Wire::Messages, Client::Messages),
        (Wire::Chat, Client::Messages),
        (Wire::Messages, Client::Chat),
    ];
    for (wire, client) in rows {
        for streamed in [false, true] {
            let answer = Arc::new(Mutex::new(String::new()));
            let target = Target::new(wire, Answer::Shared(Arc::clone(&answer)));
            let is_lossy = client.lossy_wire() == wire;
            let lost = (!is_lossy).then_some("/temperature");
            let rig = Rig::tapped(&[target], lost).await;
            let mut body = if is_lossy {
                client.lossy_body(streamed)
            } else {
                client.body(streamed)
            };
            body["temperature"] = json!(0.5);

            let ((sent, last), lines) = with_capture(plant_replies(
                &rig,
                wire,
                (client, &body),
                is_lossy,
                &answer,
            ))
            .await;

            let case = format!("{wire:?} {client:?} streamed={streamed}");
            assert!(sent > 40, "{case}: {sent}");
            assert_eq!(rig.calls(), [sent], "{case}: every reply was read");
            assert_no_new_mark(&rig, &lines, &last, &case).await;
        }
    }
}

/// A healthy reply of some text and one tool call, streamed as its events.
fn reply_with_a_call(wire: Wire, streamed: bool) -> Value {
    let chat = json!([{"index": 0, "id": "call_1", "type": "function",
        "function": {"name": "lookup", "arguments": "{\"q\":\"a\"}"}}]);
    let block = json!({"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {}});
    if !streamed {
        let mut reply: Value = serde_json::from_str(&wire.whole()).expect("JSON");
        match wire {
            Wire::Chat => reply["choices"][0]["message"]["tool_calls"] = chat,
            Wire::Messages => reply["content"].as_array_mut().expect("blocks").push(block),
        }
        return reply;
    }
    let mut events = wire.opening();
    match wire {
        Wire::Chat => events.push(chat_chunk(&json!({"tool_calls": chat}), None)),
        Wire::Messages => events.extend([
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": block}),
            json!({"type": "content_block_delta", "index": 1,
                   "delta": {"type": "input_json_delta", "partial_json": "{\"q\":\"a\"}"}}),
            json!({"type": "content_block_stop", "index": 1}),
        ]),
    }
    let ending = wire.ending();
    // The text block is closed above already.
    let closed = usize::from(matches!(wire, Wire::Messages));
    events.extend(ending.into_iter().skip(closed));
    json!(events)
}

/// Send `body` once per place of the provider's reply, and of its refusal
/// when `with_refusals`, with a marker planted there; how often,
/// and the id of the last.
async fn plant_replies(
    rig: &Rig,
    wire: Wire,
    (client, body): (Client, &Value),
    with_refusals: bool,
    answer: &Mutex<String>,
) -> (usize, String) {
    let streamed = body["stream"] == json!(true);
    let reply = reply_with_a_call(wire, streamed);
    let refusal = json!({"type": "error", "request_id": "req_1",
        "error": {"type": "api_error", "message": "m", "code": "c", "param": "p"}});
    let (mut sent, mut seen, mut last) = (0, 0, String::new());
    for (kind, base) in [("reply", reply), ("refusal", refusal)] {
        if kind == "refusal" && !with_refusals {
            continue;
        }
        for (at, place) in places(&base).iter().enumerate() {
            for (turn, plant) in PLANTS.into_iter().enumerate() {
                let marker = MARKERS[(at + turn) % MARKERS.len()];
                let Some(planted) = planted(&base, place, plant, marker) else {
                    continue;
                };
                let text = match (kind, planted.as_array()) {
                    ("reply", Some(items)) => {
                        // Broken at the end, with the marker there too.
                        let body = events(items) + "data: {\"" + marker + "\n\n";
                        head(200, "text/event-stream", None) + &chunked(&body) + "0\r\n\r\n"
                    }
                    _ => {
                        let body = planted.to_string();
                        let status = if kind == "reply" { 200 } else { 500 };
                        head(status, "application/json", Some(body.len())) + &body
                    }
                };
                *answer.lock() = text;
                let case = format!("{kind} {place} {plant:?} {marker}");
                last = format!("{kind}-{at}-{turn}");
                let request = rig.post(client, &last, body);
                let reply = request.send().await.expect("an answer").bytes().await;
                // A stream may be cut; what the client got is not at issue.
                drop(reply);
                sent += 1;
                seen = counted(rig, seen + 1, &case).await;

                assert_eq!(marked(rig).await, BTreeSet::new(), "{case}");
            }
        }
    }
    (sent, last)
}

/// A member the client named, lost on the way: its place is shown as the key
/// rule of the wire check shows it, whatever it was called.
#[tokio::test]
async fn a_changed_place_the_client_named_is_shown_masked() {
    let rows = [
        ("/metadata/sk_live_zq7x", "/metadata/*"),
        ("/logit_bias/sk_live_zq7x", "/logit_bias/*"),
    ];
    for (lost, shown) in rows {
        let rig = Rig::tapped(&[Target::new(Wire::Chat, Answer::Healthy)], Some(lost)).await;
        let mut body = Client::Chat.body(false);
        let member = lost.split('/').nth(1).expect("a member");
        body[member] = json!({"sk_live_zq7x": 1, "kept": 1});

        rig.send(Client::Chat, "r", &body).await;

        let panel = rig.panel_with(1).await;
        assert_eq!(panel["data"]["problems"][0]["paths"], json!([shown]));
        assert_eq!(marked(&rig).await, BTreeSet::new(), "{lost}");
    }
}
