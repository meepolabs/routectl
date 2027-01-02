//! The identity line in the `system` a Claude Code request is sent with on
//! the login lane, asserted on the bytes the upstream receives from complete,
//! stream and count_tokens, and on what the wire check says about them.

use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, LaneClass, Leg, WireTap, diff};
use routectl_core::{ChatRequest, RequestProvenance};
use serde_json::{Value, json};

use super::wire_tap_tests::{
    SendPath, bearer_on_anthropic_host, cloak_lane_provider, sent_bytes_on,
};
use super::*;

const LINE: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

const KNOWN_LINES: [&str; 3] = [
    LINE,
    "You are a Claude agent, built on Anthropic's Claude Agent SDK.",
    "You are Claude Code, Anthropic's official CLI for Claude, running within the Claude Agent SDK.",
];

const BILLING: &str = "x-anthropic-billing-header: cc_version=1; cch=abcde;";

const PATHS: [SendPath; 3] = [SendPath::Complete, SendPath::Stream, SendPath::CountTokens];

fn line_block() -> Value {
    json!({"type": "text", "text": LINE})
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn cached_block(text: &str) -> Value {
    json!({"type": "text", "text": text, "cache_control": {"type": "ephemeral", "ttl": "1h"}})
}

/// The body a client sends on `path`, with `system` when given.
fn client_body(system: Option<Value>, path: SendPath) -> Value {
    let mut body = json!({
        "model": "claude-x",
        "messages": [{"role": "user", "content": "state?"}],
    });
    if !matches!(path, SendPath::CountTokens) {
        body["max_tokens"] = json!(3072);
    }
    if matches!(path, SendPath::Stream) {
        body["stream"] = json!(true);
    }
    if let Some(system) = system {
        body["system"] = system;
    }
    body
}

/// `client` as a Claude Code request the Anthropic ingress admitted.
fn claude_code_request(client: &Value) -> (ChatRequest, WireTap) {
    let tap = WireTap::default();
    let mut req: ChatRequest =
        serde_json::from_value(client.clone()).expect("fixture is a canonical request");
    req.routectl_internal.provenance = RequestProvenance::AnthropicIngress;
    req.routectl_internal.claude_code_headers =
        vec![("x-claude-code-session-id".into(), "s".into())];
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

/// The bytes and declared edits of `client` sent on the login lane.
async fn sent(client: &Value, path: SendPath) -> (Vec<u8>, Vec<DeclaredEdit>) {
    let (req, tap) = claude_code_request(client);
    let bytes = sent_bytes_on(cloak_lane_provider, req, path).await;
    (bytes, tap.take_request().edits(Leg::Request).to_vec())
}

/// The bytes of `client` from a bearer without the client identity, where no
/// cloak transform runs.
async fn sent_uncloaked(client: &Value, path: SendPath) -> Vec<u8> {
    let (req, _) = claude_code_request(client);
    sent_bytes_on(|server| bearer_on_anthropic_host(server, false), req, path).await
}

fn parsed(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("the wire body parses")
}

/// The wire check's findings on `system`, as `(path, class label)`.
fn system_findings(client: &Value, wire: &Value, edits: &[DeclaredEdit]) -> Vec<(String, String)> {
    let outcome = diff(client, wire, LaneClass::Fidelity, edits);
    assert!(!outcome.truncated);
    outcome
        .findings
        .iter()
        .map(|f| (f.path.as_str().to_string(), f.class.label().to_string()))
        .filter(|(path, _)| path.starts_with("/system"))
        .collect()
}

fn cloak_edits(edits: &[DeclaredEdit]) -> Vec<(EditKind, &str)> {
    edits
        .iter()
        .filter(|edit| edit.site() == EditSite::Cloak)
        .map(|edit| (edit.kind(), edit.path()))
        .collect()
}

/// A case name, the client's `system`, and the `system` the upstream gets.
type AddedLineRow = (String, Option<Value>, Value);

/// What can stand before a line: the text is then no longer exactly the line.
const BEFORE_THE_LINE: [(&str, &str); 7] = [
    ("newline", "\n"),
    ("space", " "),
    ("tab", "\t"),
    ("CRLF", "\r\n"),
    ("no-break space", "\u{a0}"),
    ("byte-order mark", "\u{feff}"),
    ("zero-width space", "\u{200b}"),
];

/// A known line with something before it, as a block, a cached block and a
/// string.
fn rows_with_something_before_the_line() -> impl Iterator<Item = AddedLineRow> {
    BEFORE_THE_LINE.into_iter().flat_map(|(name, before)| {
        let text = format!("{before}{LINE}");
        let (plain, cached) = (text_block(&text), cached_block(&text));
        [
            ("block", json!([plain]), plain.clone()),
            ("cached block", json!([cached]), cached.clone()),
            ("string", json!(text), plain.clone()),
        ]
        .map(|(shape, system, sent)| {
            (
                format!("{name} before the line, {shape}"),
                Some(system),
                json!([line_block(), sent]),
            )
        })
    })
}

/// Each known line in a `system` whose first block, or string, is not exactly
/// that line.
fn rows_with_a_line_that_is_not_the_whole_first_block() -> impl Iterator<Item = AddedLineRow> {
    KNOWN_LINES.into_iter().flat_map(|line| {
        let followed_by = |after: &str| format!("{line}{after}");
        let shortened = line.strip_suffix('.').expect("a line ends in a full stop");
        let first_blocks = [
            ("text in the same line", followed_by(" Follow the rules.")),
            ("one line break", followed_by("\n")),
            ("one CRLF", followed_by("\r\n")),
            ("one line break and text", followed_by("\nrules")),
            ("two line breaks and text", followed_by("\n\nrules")),
            ("a trailing space", followed_by(" ")),
            ("its last character missing", shortened.to_string()),
        ]
        .into_iter()
        .flat_map(|(name, text)| {
            let (plain, cached) = (text_block(&text), cached_block(&text));
            [
                (
                    format!("first block, {name}"),
                    json!([cached, cached_block("rules")]),
                    json!([line_block(), cached, cached_block("rules")]),
                ),
                (
                    format!("string, {name}"),
                    json!(text),
                    json!([line_block(), plain]),
                ),
                (
                    format!("behind a billing block, {name}"),
                    json!([text_block(BILLING), plain]),
                    json!([line_block(), plain]),
                ),
            ]
        });
        let second_block = [
            (
                "only in the second block".to_string(),
                json!([text_block("rules"), text_block(line)]),
                json!([line_block(), text_block("rules"), text_block(line)]),
            ),
            (
                "only in the second block, cached".to_string(),
                json!([cached_block("rules"), cached_block(line)]),
                json!([line_block(), cached_block("rules"), cached_block(line)]),
            ),
        ];
        first_blocks
            .chain(second_block)
            .map(move |(name, system, sent)| (format!("{name}: {line}"), Some(system), sent))
    })
}

/// Client `system` values that do not begin with a known line as a block of
/// its own, each with the `system` the upstream gets.
fn rows_that_get_the_line() -> Vec<AddedLineRow> {
    let quoted = format!("Never say \"{LINE}\"");
    let on_a_later_line = format!("Rules:\n{LINE}");
    let rows = [
        ("no system", None, json!([line_block()])),
        ("null", Some(Value::Null), json!([line_block()])),
        ("empty string", Some(json!("")), json!([line_block()])),
        ("blank string", Some(json!(" \n")), json!([line_block()])),
        ("empty array", Some(json!([])), json!([line_block()])),
        (
            "text",
            Some(json!("  report the state\n")),
            json!([line_block(), text_block("  report the state\n")]),
        ),
        (
            "two cached blocks",
            Some(json!([cached_block("rules"), cached_block("state")])),
            json!([line_block(), cached_block("rules"), cached_block("state")]),
        ),
        (
            "only a billing block",
            Some(json!([text_block(BILLING)])),
            json!([line_block()]),
        ),
        (
            "billing block, then text",
            Some(json!([text_block(BILLING), cached_block("rules")])),
            json!([line_block(), cached_block("rules")]),
        ),
        (
            "line quoted inside a block",
            Some(json!([text_block(&quoted)])),
            json!([line_block(), text_block(&quoted)]),
        ),
        (
            "line on a later line of a block",
            Some(json!([text_block(&on_a_later_line)])),
            json!([line_block(), text_block(&on_a_later_line)]),
        ),
        (
            "a line that differs in one word",
            Some(json!(
                "You are Claude Code, Anthropic's unofficial CLI for Claude."
            )),
            json!([
                line_block(),
                text_block("You are Claude Code, Anthropic's unofficial CLI for Claude.")
            ]),
        ),
    ];
    rows.map(|(name, system, sent)| (name.to_string(), system, sent))
        .into_iter()
        .chain(rows_with_something_before_the_line())
        .chain(rows_with_a_line_that_is_not_the_whole_first_block())
        .collect()
}

#[tokio::test]
async fn a_request_whose_first_block_is_not_exactly_a_known_line_gets_one_ahead_of_it() {
    for (name, system, expected) in rows_that_get_the_line() {
        for path in PATHS {
            let client = client_body(system.clone(), path);

            let (bytes, _) = sent(&client, path).await;

            let mut rest_as_sent = parsed(&sent_uncloaked(&client, path).await);
            rest_as_sent["system"] = expected.clone();
            assert_eq!(parsed(&bytes), rest_as_sent, "{name} {path:?}");
        }
    }
}

#[tokio::test]
async fn the_added_line_leaves_no_undeclared_difference_on_system() {
    for (name, system, _) in rows_that_get_the_line() {
        for path in PATHS {
            let client = client_body(system.clone(), path);

            let (bytes, edits) = sent(&client, path).await;

            let wire = parsed(&bytes);
            assert_eq!(
                system_findings(&client, &wire, &edits),
                [],
                "{name} {path:?}: {wire}"
            );
            assert_ne!(
                system_findings(&client, &wire, &[]),
                [],
                "{name} {path:?}: the positive control"
            );
        }
    }
}

#[tokio::test]
async fn a_request_whose_first_block_is_exactly_a_known_line_goes_out_as_sent() {
    for line in KNOWN_LINES {
        let rows = [
            (
                "first block",
                json!([text_block(line), text_block("rules")]),
            ),
            (
                "first block, cached",
                json!([cached_block(line), cached_block("rules")]),
            ),
            ("only block", json!([text_block(line)])),
            ("string", json!(line)),
            (
                "behind a billing block",
                json!([text_block(BILLING), text_block(line), text_block("rules")]),
            ),
            (
                "behind a billing block, cached",
                json!([
                    text_block(BILLING),
                    cached_block(line),
                    cached_block("rules")
                ]),
            ),
        ];
        for (name, system) in rows {
            for path in PATHS {
                let client = client_body(Some(system.clone()), path);

                let (bytes, edits) = sent(&client, path).await;

                assert_eq!(
                    String::from_utf8_lossy(&bytes),
                    String::from_utf8_lossy(&sent_uncloaked(&client, path).await),
                    "{name} {path:?}: {line}"
                );
                assert!(
                    !cloak_edits(&edits)
                        .iter()
                        .any(|(kind, _)| *kind == EditKind::Add),
                    "{name} {path:?}: {edits:?}"
                );
            }
        }
    }
}

/// Claude accepts four cache markers and the client may use them all.
#[tokio::test]
async fn the_added_line_has_no_marker_and_the_clients_four_stay_in_place() {
    let marker = json!({"type": "ephemeral", "ttl": "1h"});
    let goes_on = cached_block(&format!("{LINE}\n\nrules"));
    for path in PATHS {
        let mut client = client_body(Some(json!([goes_on, cached_block(LINE)])), path);
        client["tools"] = json!([{
            "name": "mcp__lookup",
            "input_schema": {"type": "object"},
            "cache_control": marker,
        }]);
        client["messages"][0]["content"] = json!([cached_block("state?")]);

        let (bytes, _) = sent(&client, path).await;

        let wire = parsed(&bytes);
        assert_eq!(wire["system"][0], line_block(), "{path:?}");
        for place in [
            "/system/1/cache_control",
            "/system/2/cache_control",
            "/tools/0/cache_control",
            "/messages/0/content/0/cache_control",
        ] {
            assert_eq!(wire.pointer(place), Some(&marker), "{path:?} {place}");
        }
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(text.matches("cache_control").count(), 4, "{path:?}: {text}");
    }
}

/// A case name, the client's `system`, the damage done to the sent `system`
/// array, and the findings expected as `(path, class label)`.
type LossRow = (
    &'static str,
    Option<Value>,
    fn(&mut Vec<Value>),
    &'static [(&'static str, &'static str)],
);

/// A case name, the client's string, and the change made to the assembled body
/// before the step.
type StringLossRow = (&'static str, String, fn(&mut Value));

/// A client block that is lost, or a block nobody declared, is still reported
/// beside the added line.
#[tokio::test]
async fn a_real_loss_beside_the_added_line_is_still_reported() {
    let two_blocks = json!([cached_block("rules"), cached_block("state")]);
    let line_second = json!([text_block("rules"), text_block(LINE)]);
    let line_goes_on = json!([cached_block(&format!("{LINE}\n\nrules"))]);
    let rows: [LossRow; 8] = [
        (
            "first client block lost",
            Some(two_blocks.clone()),
            |system| {
                system.remove(1);
            },
            &[("/system/0", "missing")],
        ),
        (
            "last client block lost",
            Some(two_blocks.clone()),
            |system| {
                system.remove(2);
            },
            &[("/system/1", "missing")],
        ),
        (
            "marker of the last client block lost",
            Some(two_blocks),
            |system| system[2] = text_block("state"),
            &[("/system/1/cache_control", "missing")],
        ),
        (
            "whole client system lost",
            Some(json!([cached_block("rules")])),
            |system| system.truncate(1),
            &[("/system/0", "missing")],
        ),
        (
            "a second block nobody declared",
            None,
            |system| system.push(text_block("x")),
            &[("/system/1", "added")],
        ),
        (
            "the client's own line in the second block lost",
            Some(line_second.clone()),
            |system| {
                system.remove(2);
            },
            &[("/system/1", "missing")],
        ),
        (
            "the block ahead of the client's own line lost",
            Some(line_second),
            |system| {
                system.remove(1);
            },
            &[("/system/0", "missing")],
        ),
        (
            "text after the line in the first client block lost",
            Some(line_goes_on),
            |system| system[1]["text"] = json!(LINE),
            &[("/system/0/text", "changed")],
        ),
    ];
    for (name, system, damage, expected) in rows {
        let client = client_body(system, SendPath::Complete);
        let (bytes, edits) = sent(&client, SendPath::Complete).await;
        let mut wire = parsed(&bytes);
        assert_eq!(wire["system"][0], line_block(), "{name}: premise");

        damage(wire["system"].as_array_mut().expect("system is an array"));

        let found = system_findings(&client, &wire, &edits);
        let found: Vec<(&str, &str)> = found
            .iter()
            .map(|(path, class)| (path.as_str(), class.as_str()))
            .collect();
        assert_eq!(found, expected, "{name}: {wire}");
    }

    let state = || "report the state".to_string();
    let string_rows: [StringLossRow; 4] = [
        ("string shortened before the step", state(), |body| {
            body["system"] = json!("report");
        }),
        ("string lost before the step", state(), |body| {
            body["system"] = Value::Null;
        }),
        (
            "a block beside the string before the step",
            state(),
            |body| {
                body["system"] = json!([text_block("report the state"), text_block("x")]);
            },
        ),
        (
            "text after the line in a string lost before the step",
            format!("{LINE}\n\nrules"),
            |body| body["system"] = json!(format!("{LINE}\n\n")),
        ),
    ];
    for (name, system, damage) in string_rows {
        let client = client_body(Some(json!(system)), SendPath::Complete);
        let (intact, edits) = cloaked_after(&client, |_| {});
        assert_eq!(
            system_findings(&client, &intact, &edits),
            [],
            "{name}: control"
        );

        let (wire, edits) = cloaked_after(&client, damage);

        assert_eq!(wire["system"][0], line_block(), "{name}: premise");
        assert_eq!(
            system_findings(&client, &wire, &edits),
            [("/system".to_string(), "changed".to_string())],
            "{name}: {wire}"
        );
    }
}

/// `client` as a request of a client that is not Claude Code.
fn other_client_request(client: &Value) -> (ChatRequest, WireTap) {
    let (mut req, tap) = claude_code_request(client);
    req.routectl_internal.claude_code_headers.clear();
    (req, tap)
}

/// What a client without a usable `system` sends.
fn rows_without_a_system() -> [(&'static str, Option<Value>); 5] {
    [
        ("no system", None),
        ("null", Some(Value::Null)),
        ("empty string", Some(json!(""))),
        ("blank string", Some(json!(" \n"))),
        ("empty array", Some(json!([]))),
    ]
}

fn reported(client: &Value, wire: &Value, edits: &[DeclaredEdit]) -> Vec<String> {
    system_findings(client, wire, edits)
        .into_iter()
        .map(|(path, class)| format!("{class} {path}"))
        .collect()
}

#[tokio::test]
async fn the_line_sent_for_another_client_leaves_no_undeclared_difference_on_system() {
    let own_systems = [
        ("string", Some(json!("rules"))),
        (
            "blocks",
            Some(json!([text_block("rules"), text_block("more")])),
        ),
    ];
    for (name, system) in rows_without_a_system().into_iter().chain(own_systems) {
        for path in PATHS {
            let client = client_body(system.clone(), path);
            let (req, tap) = other_client_request(&client);

            let wire = parsed(&sent_bytes_on(cloak_lane_provider, req, path).await);

            let edits = tap.take_request().edits(Leg::Request).to_vec();
            assert_eq!(wire["system"], json!([line_block()]), "{name} {path:?}");
            assert_eq!(
                reported(&client, &wire, &edits),
                Vec::<String>::new(),
                "{name} {path:?}"
            );
            assert_ne!(
                reported(&client, &wire, &[]),
                Vec::<String>::new(),
                "{name} {path:?}: the positive control"
            );
        }
    }
}

/// The line is declared at its own place only: whatever else stands in the
/// sent `system`, or took the line's client neighbor away, is reported.
#[tokio::test]
async fn an_undeclared_change_beside_the_line_sent_for_another_client_is_reported() {
    for (name, system) in rows_without_a_system() {
        let client = client_body(system, SendPath::Complete);
        let (req, tap) = other_client_request(&client);
        let bytes = sent_bytes_on(cloak_lane_provider, req, SendPath::Complete).await;
        let edits = tap.take_request().edits(Leg::Request).to_vec();
        let mut wire = parsed(&bytes);

        wire["system"] = json!([line_block(), text_block("x")]);

        assert_eq!(
            reported(&client, &wire, &edits),
            ["added /system/1"],
            "{name}"
        );
    }
}

fn system_turn(content: Value) -> Value {
    json!({"role": "system", "content": content})
}

/// A client without a `system`, whose messages begin with `turns`.
fn led_by(turns: &[Value], system: Option<Value>) -> Value {
    let mut client = client_body(system, SendPath::Complete);
    let user = json!({"role": "user", "content": "state?"});
    client["messages"] = turns.iter().cloned().chain([user]).collect();
    client
}

/// Every finding of the wire check, as `<class> <path>`.
fn all_reported(client: &Value, wire: &Value, edits: &[DeclaredEdit]) -> Vec<String> {
    let outcome = diff(client, wire, LaneClass::Fidelity, edits);
    assert!(!outcome.truncated);
    let findings = outcome.findings.iter();
    findings
        .map(|f| format!("{} {}", f.class.label(), f.path.as_str()))
        .collect()
}

/// Without a client `system`, the text of the leading system turns is lifted
/// into the field, whichever way the client left it empty.
#[test]
fn a_lifted_system_turn_beside_the_added_line_is_no_finding_when_its_text_is_whole() {
    let marked = system_turn(json!([cached_block("rules")]));
    let rows: [(&str, Vec<Value>, &str, &[&str]); 4] = [
        ("one turn", vec![system_turn(json!("rules"))], "rules", &[]),
        (
            "several turns",
            vec![system_turn(json!("rules")), system_turn(json!("more"))],
            "rules\nmore",
            &[],
        ),
        (
            "a turn of blocks",
            vec![system_turn(json!([
                text_block("rules"),
                text_block("more")
            ]))],
            "rules\nmore",
            &[],
        ),
        // The lifted text cannot keep the marker, so the turn stays reported.
        (
            "a turn with a cache marker",
            vec![marked],
            "rules",
            &["missing /messages/0"],
        ),
    ];
    for (name, turns, text, expected) in rows {
        for system in [None, Some(Value::Null), Some(json!("")), Some(json!(" "))] {
            let client = led_by(&turns, system.clone());

            let (wire, edits) = cloaked_after(&client, |_| {});

            assert_eq!(wire["system"], json!([line_block(), text_block(text)]));
            assert_eq!(
                all_reported(&client, &wire, &edits),
                expected,
                "{name}, {system:?}"
            );
        }
    }
}

/// A case name and the change made to the assembled body before the step.
type DamageRow = (&'static str, fn(&mut Value));

/// How the lifted text can go wrong between the lift and the cloak.
const LIFTED_TEXT_DAMAGE: [DamageRow; 5] = [
    ("shortened", |body| body["system"] = json!("rules")),
    ("extended", |body| {
        body["system"] = json!("rules\nmore\nx");
    }),
    ("reordered", |body| body["system"] = json!("more\nrules")),
    ("lost", |body| {
        body.as_object_mut().and_then(|body| body.remove("system"));
    }),
    ("emptied", |body| body["system"] = json!("")),
];

#[test]
fn lifted_text_that_is_not_whole_is_reported_for_every_client() {
    let turns = [system_turn(json!("rules")), system_turn(json!("more"))];
    let extra_rows: [DamageRow; 2] = [
        ("a member beside the text", |body| {
            body["system"] = json!([cached_block("rules\nmore")]);
        }),
        ("a block beside the text", |body| {
            body["system"] = json!([text_block("rules\nmore"), text_block("x")]);
        }),
    ];
    for (system, expected) in [
        (None, "added /system"),
        (Some(Value::Null), "changed /system"),
        (Some(json!(" ")), "changed /system"),
    ] {
        let client = led_by(&turns, system);
        for (name, damage) in LIFTED_TEXT_DAMAGE.into_iter().chain(extra_rows) {
            let (wire, edits) = cloaked_after(&client, damage);

            assert_eq!(wire["system"][0], line_block(), "{name}: premise");
            assert_eq!(reported(&client, &wire, &edits), [expected], "{name}");
        }
        for (name, damage) in LIFTED_TEXT_DAMAGE {
            let (req, tap) = other_client_request(&client);

            let wire = cloak_after(&req, damage);

            let edits = tap.take_request().edits(Leg::Request).to_vec();
            assert_eq!(wire["system"], json!([line_block()]), "{name}: premise");
            assert_eq!(
                reported(&client, &wire, &edits),
                [expected],
                "{name}, another client"
            );
        }
    }
}

/// A client with a `system` of its own keeps its leading turns in place, so
/// text equal to theirs is its own block and none is declared added.
#[test]
fn a_client_block_equal_to_a_leading_turn_is_not_declared_added() {
    let mut client = client_body(Some(json!([text_block("rules")])), SendPath::Complete);
    client["messages"] = json!([
        {"role": "system", "content": "rules"},
        {"role": "user", "content": "state?"}
    ]);

    let (wire, edits) = cloaked_after(&client, |_| {});

    assert_eq!(wire["system"], json!([line_block(), text_block("rules")]));
    assert_eq!(reported(&client, &wire, &edits), Vec::<String>::new());
}

/// The body the cloak step makes of `client` when `damage` changed the
/// assembled body before the step ran, and the declared edits.
fn cloaked_after(client: &Value, damage: fn(&mut Value)) -> (Value, Vec<DeclaredEdit>) {
    let (req, tap) = claude_code_request(client);
    let body = cloak_after(&req, damage);
    (body, tap.take_request().edits(Leg::Request).to_vec())
}

/// The body the cloak step makes of `req` when `damage` changed the assembled
/// body before the step ran.
fn cloak_after(req: &ChatRequest, damage: fn(&mut Value)) -> Value {
    let mut cfg = AnthropicApiConfig::new("identity-line-test", "oat-token");
    cfg.base_url = "https://api.anthropic.com".into();
    cfg.auth_kind = AuthKind::OauthBearer;
    cfg.client_identity = true;
    let provider = AnthropicApiProvider::new(cfg);
    let mut body = provider.normalize_request(req).expect("assembles");
    damage(&mut body);
    provider.cloak_body(&mut body, req, None).expect("cloaks");
    body
}

/// Off the login lane, and with the cloak switched off, no line is added.
#[tokio::test]
async fn a_lane_without_the_cloak_adds_no_line() {
    type Adjust = fn(&mut AnthropicApiProvider);
    let rows: [(&str, bool, Adjust); 3] = [
        ("cloak mode never", true, |p| {
            p.cfg.cloak.mode = CloakMode::Never;
        }),
        ("bearer without the identity", false, |_| {}),
        ("api key", false, |p| p.cfg.auth_kind = AuthKind::ApiKey),
    ];
    for (name, client_identity, adjust) in rows {
        for system in [
            None,
            Some(json!("rules")),
            Some(json!([cached_block("rules")])),
        ] {
            for path in PATHS {
                let client = client_body(system.clone(), path);
                let (req, _) = claude_code_request(&client);

                let bytes = sent_bytes_on(
                    |server| {
                        let mut provider = bearer_on_anthropic_host(server, client_identity);
                        adjust(&mut provider);
                        provider
                    },
                    req,
                    path,
                )
                .await;

                assert_eq!(
                    parsed(&bytes).get("system"),
                    system.as_ref(),
                    "{name} {path:?}"
                );
            }
        }
    }
}

/// The forwarded leg exists on the https host only, which no plain stub can
/// stand in for, so the row asserts the step on the assembled body.
#[test]
fn the_forwarded_leg_adds_no_line() {
    let client = client_body(Some(json!([cached_block("rules")])), SendPath::Complete);
    for (is_forwarded, blocks) in [(true, 1), (false, 2)] {
        let mut cfg = AnthropicApiConfig::new("identity-line-test", "oat-token");
        cfg.base_url = "https://api.anthropic.com".into();
        cfg.auth_kind = AuthKind::OauthBearer;
        cfg.client_identity = true;
        cfg.use_forwarded_bearer = is_forwarded;
        let provider = AnthropicApiProvider::new(cfg);
        let (mut req, _) = claude_code_request(&client);
        req.routectl_internal.forwarded_bearer = Some(routectl_core::ForwardedBearer::new(
            "sk-ant-oat01-forwarded".into(),
        ));
        let mut body = provider.normalize_request(&req).expect("assembles");

        provider.cloak_body(&mut body, &req, None).expect("cloaks");

        let system = body["system"].as_array().expect("system is an array");
        assert_eq!(system.len(), blocks, "forwarded {is_forwarded}: {body}");
    }
}
