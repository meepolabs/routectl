use std::collections::HashSet;

use routectl_core::wire_check::EgressKind;

use super::{Place, ROWS, Row, conversation_id, mint_fallback_id, row_for, sha256_hex};

const SESSION: &str = "codex-session-7f3e";
// printf '%s' codex-session-7f3e | sha256sum
const SESSION_SHA256: &str = "ad367646d8e3c2f215ee1396873c3992be45b0a036aa495163318406205e90a2";

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Collects every failing case by name before asserting, so a red run
/// names each input that broke rather than only the first.
fn assert_no_failures(failures: &[String]) {
    assert!(
        failures.is_empty(),
        "failing cases:\n{}",
        failures.join("\n")
    );
}

#[test]
fn row_for_selects_each_row_on_realistic_base_urls() {
    struct Case {
        name: &'static str,
        base_url: &'static str,
        kind: EgressKind,
        place: Place,
        required: bool,
        yields_to_body_fields: &'static [&'static str],
        yields_to_headers: &'static [&'static str],
    }
    let opencode = |name, base_url| Case {
        name,
        base_url,
        kind: EgressKind::OpenaiCompat,
        place: Place::Header("x-opencode-session"),
        required: true,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    };
    let prompt_cache_key = |name, base_url, kind| Case {
        name,
        base_url,
        kind,
        place: Place::BodyField("prompt_cache_key"),
        required: false,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    };
    let cases = [
        opencode("opencode go zen", "https://opencode.ai/zen/go/v1"),
        opencode(
            "opencode go inference",
            "https://opencode.ai/inference/go/openai/v1",
        ),
        prompt_cache_key(
            "codex chatgpt",
            "https://chatgpt.com/backend-api/codex",
            EgressKind::OpenaiResponses,
        ),
        prompt_cache_key(
            "openai api responses",
            "https://api.openai.com/v1",
            EgressKind::OpenaiResponses,
        ),
        prompt_cache_key(
            "openai api chat",
            "https://api.openai.com/v1",
            EgressKind::OpenaiCompat,
        ),
        Case {
            name: "openrouter chat",
            base_url: "https://openrouter.ai/api/v1",
            kind: EgressKind::OpenaiCompat,
            place: Place::BodyField("session_id"),
            required: false,
            yields_to_body_fields: &["prompt_cache_key"],
            yields_to_headers: &["x-session-id"],
        },
    ];

    let failures: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let got = row_for(case.base_url, case.kind).map(|row| {
                (
                    row.kind,
                    row.place,
                    row.required,
                    row.yields_to_body_fields,
                    row.yields_to_headers,
                )
            });
            let expected = (
                case.kind,
                case.place,
                case.required,
                case.yields_to_body_fields,
                case.yields_to_headers,
            );
            (got != Some(expected)).then(|| format!("{}: got {got:?}", case.name))
        })
        .collect();

    assert_no_failures(&failures);
}

#[test]
fn row_for_returns_none_without_a_row() {
    let cases: &[(&str, &str, EgressKind)] = &[
        (
            "deepseek",
            "https://api.deepseek.com/v1",
            EgressKind::OpenaiCompat,
        ),
        ("xai chat", "https://api.x.ai/v1", EgressKind::OpenaiCompat),
        (
            "xai responses",
            "https://api.x.ai/v1",
            EgressKind::OpenaiResponses,
        ),
        (
            "bedrock mantle host",
            "https://bedrock-mantle.us-east-1.api.aws/v1",
            EgressKind::OpenaiCompatMantle,
        ),
        (
            "plain http",
            "http://opencode.ai/zen/go/v1",
            EgressKind::OpenaiCompat,
        ),
        (
            "explicit port",
            "https://opencode.ai:8443/zen/go/v1",
            EgressKind::OpenaiCompat,
        ),
        (
            "trailing dot",
            "https://opencode.ai./zen/go/v1",
            EgressKind::OpenaiCompat,
        ),
        (
            "subdomain",
            "https://api.opencode.ai/zen/go/v1",
            EgressKind::OpenaiCompat,
        ),
        (
            "lookalike suffix",
            "https://opencode.ai.example.com/v1",
            EgressKind::OpenaiCompat,
        ),
        (
            "userinfo",
            "https://user@opencode.ai/zen/go/v1",
            EgressKind::OpenaiCompat,
        ),
        (
            "opencode as responses",
            "https://opencode.ai/zen/go/v1",
            EgressKind::OpenaiResponses,
        ),
        (
            "chatgpt as chat",
            "https://chatgpt.com/backend-api/codex",
            EgressKind::OpenaiCompat,
        ),
        (
            "openrouter as responses",
            "https://openrouter.ai/api/v1",
            EgressKind::OpenaiResponses,
        ),
        (
            "openai chat mantle kind",
            "https://api.openai.com/v1",
            EgressKind::OpenaiCompatMantle,
        ),
        (
            "openai responses mantle kind",
            "https://api.openai.com/v1",
            EgressKind::OpenaiResponsesMantle,
        ),
        (
            "anthropic kind",
            "https://api.openai.com/v1",
            EgressKind::AnthropicApi,
        ),
        ("not a url", "opencode.ai", EgressKind::OpenaiCompat),
    ];

    let failures: Vec<String> = cases
        .iter()
        .filter_map(|&(name, base_url, kind)| {
            row_for(base_url, kind).map(|row| format!("{name}: matched {row:?}"))
        })
        .collect();

    assert_no_failures(&failures);
}

#[test]
fn rows_have_unique_host_and_kind() {
    let mut seen = HashSet::new();
    for row in ROWS {
        assert!(
            seen.insert((row.host, row.kind)),
            "duplicate row for {} / {:?}",
            row.host,
            row.kind
        );
    }
}

#[test]
fn conversation_id_value_rule() {
    let optional = Row {
        host: "optional.example",
        kind: EgressKind::OpenaiCompat,
        place: Place::BodyField("prompt_cache_key"),
        required: false,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    };
    let required = Row {
        required: true,
        place: Place::Header("x-session"),
        ..optional
    };
    let carried = mint_fallback_id();

    struct Case<'a> {
        name: &'static str,
        row: &'a Row,
        key: Option<&'a str>,
        fallback: Option<&'a str>,
        expected: Option<&'a str>,
    }
    let cases = [
        Case {
            name: "optional row with a key sends the key hash",
            row: &optional,
            key: Some(SESSION),
            fallback: None,
            expected: Some(SESSION_SHA256),
        },
        Case {
            name: "required row with a key sends the key hash, not the fallback",
            row: &required,
            key: Some(SESSION),
            fallback: Some(&carried),
            expected: Some(SESSION_SHA256),
        },
        Case {
            name: "optional row with no key sends nothing even with a fallback",
            row: &optional,
            key: None,
            fallback: Some(&carried),
            expected: None,
        },
        Case {
            name: "required row with no key sends the carried fallback verbatim",
            row: &required,
            key: None,
            fallback: Some(&carried),
            expected: Some(&carried),
        },
    ];

    let failures: Vec<String> = cases
        .iter()
        .filter_map(|case| {
            let got = conversation_id(case.row, case.key, case.fallback);
            (got.as_deref() != case.expected).then(|| format!("{}: got {got:?}", case.name))
        })
        .collect();
    assert_no_failures(&failures);
}

#[test]
fn required_row_without_any_id_mints_a_fresh_one_per_call() {
    let required = Row {
        host: "required.example",
        kind: EgressKind::OpenaiCompat,
        place: Place::Header("x-session"),
        required: true,
        yields_to_body_fields: &[],
        yields_to_headers: &[],
    };

    let first = conversation_id(&required, None, None).expect("required row sends an id");
    let second = conversation_id(&required, None, None).expect("required row sends an id");

    assert!(is_lower_hex_64(&first), "not 64 lowercase hex: {first}");
    assert!(is_lower_hex_64(&second), "not 64 lowercase hex: {second}");
    assert_ne!(first, second, "a fresh id per call");
}

#[test]
fn sha256_hex_is_lowercase_64_hex_of_the_input() {
    assert_eq!(sha256_hex(SESSION), SESSION_SHA256);
    // printf '' | sha256sum
    assert_eq!(
        sha256_hex(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}
