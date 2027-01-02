//! A marker planted at every place a client writes, one place and one request
//! at a time through the running daemon, and looked for in everything the
//! problem list adds: the panel's bytes, the `Debug` text of its types, the log
//! and the usage row. At every place one marker passes for a plain name and one
//! does not.

use std::collections::BTreeSet;

use routectl_core::wire_check::IngressDialect;
use routectl_core::wire_check::outline_bodies::body_of;
use routectl_core::wire_check::outline_planting::{MARK, MARKERS, PLANTS, Plant, places, planted};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::json;

use super::observation_reconcile_daemon_tests::WAIT;
use super::problems_rig_tests::{ALIAS, Answer, Client, Rig, Target, Wire};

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

/// Wait until the request sent since the list was cleared is in it.
pub(super) async fn listed_now(rig: &Rig, case: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while rig.store.snapshot().rows.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{case}: never listed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}

/// The panel's bytes and the `Debug` text of the list behind it.
async fn searched(rig: &Rig) -> [String; 2] {
    let panel = rig.panel().await.to_string();
    let debug = format!("{:?} {:?}", rig.store, rig.store.snapshot());
    assert!(
        debug.contains("RowKey"),
        "the rows are in the text searched"
    );
    [panel, debug]
}

/// The marker shows in the paths `expected` and nowhere else.
pub(super) async fn assert_shown(rig: &Rig, expected: &BTreeSet<String>, case: &str) {
    let rows = rig.store.snapshot().rows;
    let paths = rows.iter().flat_map(|row| &row.paths);
    let shown: BTreeSet<String> = paths
        .map(|path| path.as_str().to_owned())
        .filter(|path| path.contains(MARK))
        .collect();
    assert_eq!(&shown, expected, "{case}");
    for text in searched(rig).await {
        let rest = expected
            .iter()
            .fold(text, |text, path| text.replace(&format!("\"{path}\""), ""));
        assert!(!rest.contains(MARK), "{case}: {rest}");
    }
}

/// The two markers for a place: the plain one, and one of the others in turn.
pub(super) fn markers(turn: usize) -> [&'static str; 2] {
    let others = &MARKERS[2..];
    [MARKERS[turn % 2], others[turn % others.len()]]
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
const QUOTING_LINES: [&str; 31] = [
    "routectl_providers::anthropic_api::response: unknown content block type in response dropped",
    "routectl_providers::bedrock: bedrock upstream 5xx",
    "routectl_providers::openai_responses: openai-responses: dropping unmodeled output items",
    "routectl_providers::openai_responses::response: openai-responses: forward-compat output_item preserved",
    "routectl_providers::openai_responses::sse: openai-responses: dropping unmodeled output item",
    "routectl_providers::openai_responses::sse: openai-responses: skipping unknown stream event",
    "routectl_router::wire_check: wire check found an unexplained difference",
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
const QUOTING_COLUMNS: [&str; 7] = [
    "alias",
    "requested_model",
    "session_id",
    "finish_reason",
    "quota_claim",
    "quota_status",
    "quota_extras",
];

/// No log line and no usage column beyond the known ones holds the marker,
/// once the row of `last` is written.
pub(super) async fn assert_no_new_mark(rig: &Rig, lines: &[CapturedEvent], last: &str, case: &str) {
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

/// A place with its positions left out.
fn place_kind(place: &str) -> String {
    let segments = place.split('/').map(|segment| {
        let is_position = !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_digit());
        if is_position { "#" } else { segment }
    });
    segments.collect::<Vec<_>>().join("/")
}

type Refused = (Client, Plant, &'static [&'static str]);

/// The plantings routectl answers with a 4xx of its own, which is never listed:
/// the marker is no value the format has there. The same places are covered by
/// the plantings that leave the request readable.
const REFUSED: [Refused; 8] = [
    // a member no request can do without.
    (
        Client::Chat,
        Plant::Name,
        &[
            "/messages",
            "/messages/#/content/#/type",
            "/messages/#/role",
            "/model",
            "/tools/#/custom",
            "/tools/#/custom/name",
            "/tools/#/type",
        ],
    ),
    // text where the format has a number, a flag, an object or a list.
    (
        Client::Chat,
        Plant::Value,
        &[
            "/max_completion_tokens",
            "/messages",
            "/messages/#",
            "/messages/#/content/#",
            "/messages/#/tool_calls",
            "/stream",
            "/temperature",
            "/tools",
            "/tools/#",
            "/tools/#/custom",
        ],
    ),
    // a list where the format has something else.
    (
        Client::Chat,
        Plant::Wrapped,
        &[
            "/max_completion_tokens",
            "/messages",
            "/messages/#",
            "/messages/#/content",
            "/messages/#/content/#",
            "/messages/#/content/#/type",
            "/messages/#/name",
            "/messages/#/reasoning_content",
            "/messages/#/refusal",
            "/messages/#/role",
            "/messages/#/tool_call_id",
            "/model",
            "/stop",
            "/stop/#",
            "/stream",
            "/temperature",
            "/tools",
            "/tools/#",
            "/tools/#/custom",
            "/tools/#/custom/name",
            "/tools/#/type",
            "/user",
        ],
    ),
    // a member no request can do without.
    (
        Client::Messages,
        Plant::Name,
        &[
            "/messages",
            "/messages/#/content/#/cache_control/type",
            "/messages/#/content/#/type",
            "/messages/#/role",
            "/model",
            "/system/#/cache_control/type",
            "/system/#/text",
            "/tools/#/cache_control/type",
            "/tools/#/name",
        ],
    ),
    // text where the format has a number, a flag, an object or a list.
    (
        Client::Messages,
        Plant::Value,
        &[
            "/max_tokens",
            "/messages",
            "/messages/#",
            "/messages/#/content/#",
            "/messages/#/content/#/cache_control",
            "/stream",
            "/system/#",
            "/system/#/cache_control",
            "/tools",
            "/tools/#",
            "/tools/#/cache_control",
            "/tools/#/strict",
        ],
    ),
    // a list where the format has something else.
    (
        Client::Messages,
        Plant::Wrapped,
        &[
            "/max_tokens",
            "/messages",
            "/messages/#",
            "/messages/#/content",
            "/messages/#/content/#",
            "/messages/#/content/#/cache_control",
            "/messages/#/content/#/cache_control/type",
            "/messages/#/content/#/type",
            "/messages/#/role",
            "/model",
            "/stream",
            "/system",
            "/system/#",
            "/system/#/cache_control",
            "/system/#/cache_control/ttl",
            "/system/#/cache_control/type",
            "/system/#/text",
            "/system/#/type",
            "/thinking/display",
            "/tools",
            "/tools/#",
            "/tools/#/cache_control",
            "/tools/#/cache_control/type",
            "/tools/#/description",
            "/tools/#/name",
            "/tools/#/strict",
            "/tools/#/type",
        ],
    ),
    // No model named.
    (Client::Responses, Plant::Name, &["/model"]),
    // No model named.
    (Client::Responses, Plant::Wrapped, &["/model"]),
];

/// Whether the outline shows `marker`: the name of a top-level setting, and
/// only a plain one.
fn is_shown_setting(place: &str, plant: Plant, marker: &str) -> bool {
    let is_name = match plant {
        Plant::Name => place.matches('/').count() == 1,
        Plant::NewMember => place.is_empty(),
        Plant::Value | Plant::Wrapped => false,
    };
    is_name && MARKERS[..2].contains(&marker)
}

#[tokio::test]
async fn nothing_a_client_writes_reaches_the_list_except_a_plain_setting_name() {
    for client in Client::ALL {
        let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unreadable)]).await;
        let mut body = body_of(dialect(client));
        body["model"] = json!(ALIAS);
        body["stream"] = json!(false);
        let (mut sent, mut listed, mut shown, mut turn) = (0, 0, 0, 0);
        let mut refused = BTreeSet::new();
        let mut last = String::new();
        let ((), lines) = with_capture(async {
            for place in places(&body) {
                for plant in PLANTS {
                    turn += 1;
                    for marker in markers(turn) {
                        let Some(body) = planted(&body, &place, plant, marker) else {
                            continue;
                        };
                        sent += 1;
                        rig.store.clear();
                        let id = format!("r-{sent}");
                        let answer = rig.post(client, &id, &body).send().await;
                        let answer = answer.expect("an answer");
                        let status = answer.status().as_u16();
                        answer.bytes().await.expect("a body");
                        if status != 502 {
                            assert!([400, 404].contains(&status), "{place} {plant:?}: {status}");
                            refused.insert((plant, place_kind(&place)));
                            continue;
                        }
                        listed += 1;
                        last = id;
                        let case = format!("{client:?} {place} {plant:?} {marker}");
                        listed_now(&rig, &case).await;

                        let rows = rig.store.snapshot().rows;
                        if is_shown_setting(&place, plant, marker) {
                            shown += 1;
                            for row in rows {
                                let (outline, _) = row.outline.expect("an outline");
                                assert_eq!(outline.as_str().matches(MARK).count(), 1, "{case}");
                                assert_eq!(row.paths, [], "{case}");
                            }
                        } else {
                            assert_shown(&rig, &BTreeSet::new(), &case).await;
                        }
                    }
                }
            }
        })
        .await;

        let expected: BTreeSet<(Plant, String)> = REFUSED
            .iter()
            .filter(|(refusing, _, _)| *refusing == client)
            .flat_map(|(_, plant, places)| places.iter().map(|p| (*plant, (*p).to_owned())))
            .collect();
        assert_eq!(refused, expected, "{client:?}: refused");
        assert!(
            listed > 400 && shown > 10,
            "{client:?}: {sent} {listed} {shown}"
        );
        assert!(marked_lines(&lines).1, "the traced bodies hold the marker");
        assert_no_new_mark(&rig, &lines, &last, &format!("{client:?}")).await;
    }
}

#[tokio::test]
async fn no_header_a_client_sends_reaches_the_list() {
    let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unreadable)]).await;
    let client = Client::Messages;
    for marker in &MARKERS[..2] {
        for agent in ["claude-cli/", "codex_cli_rs/", ""] {
            rig.store.clear();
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

            let answer = request.send().await.expect("an answer");
            answer.bytes().await.expect("a body");

            let case = format!("{agent}{marker}");
            listed_now(&rig, &case).await;
            assert_shown(&rig, &BTreeSet::new(), &case).await;
        }
    }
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
        assert_shown(&rig, &BTreeSet::new(), lost).await;
    }
}
