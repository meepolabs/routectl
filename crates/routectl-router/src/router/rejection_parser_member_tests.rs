//! The conditions under which a localized rejection names a carried member
//! the generic arm may remove: each condition alone refuses.

use routectl_core::capability::SignalTier;

use super::{LocalizedPath, RejectionKind, member_refused_by};

/// One row's edit of the grounded localization.
type Flip = fn(&mut LocalizedPath<'static>);

/// A localization meeting every condition: a grounded member refusal,
/// self-identifying, of the field itself, at a member rather than an element.
fn grounded() -> LocalizedPath<'static> {
    LocalizedPath {
        raw: "messages.1.content.0.caller",
        segments: vec!["messages", "content", "caller"],
        ends_in_index: false,
        tier: SignalTier::SelfIdentifying,
        kind: RejectionKind::UnsupportedField,
        presupposes_presence: true,
        replacements: Vec::new(),
        limit: None,
        echoed: None,
        is_effort: false,
        levels: 0,
        extra_member: true,
    }
}

/// Mutation checks, one per conjunct of `member_refused_by`: drop the
/// `extra_member` check -> red on "template not grounded"; drop the tier
/// check -> red on "inferred tier"; drop the kind check -> red on "refused
/// value"; drop the `ends_in_index` check -> red on "array element".
#[test]
fn each_parser_fact_alone_refuses_a_member_repair() {
    let control = member_refused_by(&grounded()).expect("control: the grounded row names a member");
    assert_eq!(
        control.segments().collect::<Vec<_>>(),
        ["messages", "content", "caller"],
        "control: the index-free path",
    );
    let rows: [(&str, Flip); 4] = [
        ("template not grounded", |l| l.extra_member = false),
        ("inferred tier", |l| l.tier = SignalTier::Inferred),
        ("refused value", |l| l.kind = RejectionKind::InvalidValue),
        ("array element", |l| {
            l.raw = "messages.1.content.0";
            l.segments = vec!["messages", "content"];
            l.ends_in_index = true;
        }),
    ];
    for (name, flip) in rows {
        let mut localized = grounded();
        flip(&mut localized);

        let named = member_refused_by(&localized);

        assert!(named.is_none(), "{name}");
    }
}

/// The committed Bedrock Mantle Responses refusals of a sampling parameter,
/// each `(case, the parameter it refuses)`.
const MANTLE_RESPONSES_REFUSALS: [(&str, &str); 4] = [
    ("unsupported-parameter-temperature-mantle", "temperature"),
    ("unsupported-parameter-top-p-mantle", "top_p"),
    (
        "unsupported-parameter-presence-penalty-mantle",
        "presence_penalty",
    ),
    (
        "unsupported-parameter-frequency-penalty-mantle",
        "frequency_penalty",
    ),
];

const OPENAI_RESPONSES: &str = "openai-responses";
const OPENAI_COMPAT: &str = "openai-compat";

/// The status and verbatim body of the committed `openai-responses/<case>`.
fn responses_fixture(case: &str) -> (u16, routectl_core::UpstreamBody) {
    let file = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/rejections/openai-responses")
        .join(format!("{case}.json"));
    let fixture: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).expect("fixture reads"))
            .expect("fixture parses");
    let status = u16::try_from(fixture["status"].as_u64().expect("status")).expect("u16");
    let body = fixture["body"].as_str().expect("body").to_string();
    (status, routectl_core::UpstreamBody::new(body))
}

fn segments(path: &super::RawPath) -> Vec<&str> {
    path.segments().collect()
}

/// Each captured Mantle Responses `Unsupported parameter` refusal names the
/// member it refuses, as a member the generic arm may remove, at a location
/// the refusal presupposes the body carried; the same body reads the same
/// way on openai-compat, where the grammar was first grounded.
///
/// Mutation check: return `None` for every `error.param` other than the
/// effort one in `localize_responses` -> red on every row.
#[test]
fn every_mantle_responses_unsupported_parameter_capture_names_its_member() {
    for (case, param) in MANTLE_RESPONSES_REFUSALS {
        let (status, body) = responses_fixture(case);

        let member = super::refused_member(
            OPENAI_RESPONSES,
            crate::router::field_repair::direct_egress(OPENAI_RESPONSES),
            status,
            body.parsed(),
        );
        let located = super::rejected_wire_path(
            OPENAI_RESPONSES,
            crate::router::field_repair::direct_egress(OPENAI_RESPONSES),
            status,
            body.parsed(),
        );

        assert_eq!(member.as_ref().map(segments), Some(vec![param]), "{case}");
        let located = located.unwrap_or_else(|| panic!("{case}: the path is located"));
        assert!(located.presupposes_presence, "{case}");
        assert_eq!(
            super::refused_member(
                OPENAI_COMPAT,
                crate::router::field_repair::direct_egress(OPENAI_COMPAT),
                status,
                body.parsed()
            )
            .as_ref()
            .map(segments),
            Some(vec![param]),
            "{case}: the openai-compat reading of the same body",
        );
    }
}

/// `Unknown parameter: '<path>'.` refuses the member at `path`, indices left out,
/// on both OpenAI formats when `error.param` names the same path, and on Chat
/// without a `param` too. Any other text, or another `param`, refuses none.
///
/// Mutation check: drop the unknown-parameter template from
/// `unsupported_parameter` -> red.
#[test]
fn the_unknown_parameter_template_names_its_member() {
    const PATH: &str = "input[1].content[0].zz_note";
    let exact = format!("Unknown parameter: '{PATH}'.");
    let member = Some(vec!["input", "content", "zz_note"]);
    let rows = [
        ("same param", exact.clone(), Some(PATH), [&member, &member]),
        ("no param", exact.clone(), None, [&member, &None]),
        (
            "another param",
            exact.clone(),
            Some("input[1].zz_note"),
            [&None, &None],
        ),
        (
            "no closing period",
            format!("Unknown parameter: '{PATH}'"),
            Some(PATH),
            [&None, &None],
        ),
        (
            "more after it",
            format!("{exact} Try again."),
            Some(PATH),
            [&None, &None],
        ),
        (
            "text before it",
            format!("Error. {exact}"),
            Some(PATH),
            [&None, &None],
        ),
    ];
    for (name, message, param, expected) in rows {
        let mut error = serde_json::json!({"code": "unknown_parameter", "message": message,
            "type": "invalid_request_error"});
        if let Some(param) = param {
            error["param"] = param.into();
        }
        let body =
            routectl_core::UpstreamBody::new(serde_json::json!({"error": error}).to_string());
        for (kind, expected) in [OPENAI_COMPAT, OPENAI_RESPONSES].into_iter().zip(expected) {
            let egress = crate::router::field_repair::direct_egress(kind);

            let refused = super::refused_member(kind, egress, 400, body.parsed());

            assert_eq!(
                refused.as_ref().map(segments),
                *expected,
                "{name} on {kind}"
            );
        }
    }
}

/// The three wordings that refuse a parameter name the same member on each
/// OpenAI format: the client's own, or the effort. Where `error.param` names
/// another member than the message, none is refused.
///
/// Mutation check: drop any one template from `unsupported_parameter` -> red.
#[test]
fn every_wording_of_a_refused_parameter_names_the_same_member() {
    let wordings: [fn(&str) -> String; 3] = [
        |name| format!("Unsupported parameter: '{name}' is not supported with this model."),
        |name| format!("Unknown parameter: '{name}'."),
        |name| format!("Unrecognized request argument supplied: {name}"),
    ];
    let own = |name: &'static str| (name, name, Some(vec![name]));
    // (format, what the message names, `error.param`, the refused member)
    let rows = [
        (OPENAI_COMPAT, own("zz_own")),
        (OPENAI_RESPONSES, own("zz_own")),
        (OPENAI_COMPAT, own("reasoning_effort")),
        (
            OPENAI_RESPONSES,
            (
                "reasoning.effort",
                "reasoning.effort",
                Some(vec!["output_config", "effort"]),
            ),
        ),
        (OPENAI_COMPAT, ("zz_own", "zz_other", None)),
        (OPENAI_RESPONSES, ("zz_own", "zz_other", None)),
        (OPENAI_COMPAT, ("reasoning_effort", "zz_other", None)),
        (OPENAI_RESPONSES, ("reasoning.effort", "zz_other", None)),
    ];
    for (kind, (named, param, expected)) in rows {
        for wording in wordings {
            let message = wording(named);
            let body = routectl_core::UpstreamBody::new(
                serde_json::json!({"error": {"message": message, "param": param,
                    "type": "invalid_request_error", "code": null}})
                .to_string(),
            );
            let egress = crate::router::field_repair::direct_egress(kind);

            let refused = super::refused_member(kind, egress, 400, body.parsed());

            assert_eq!(
                refused.as_ref().map(segments),
                expected,
                "{message} param {param} on {kind}"
            );
        }
    }
}

/// On openai-responses a parameter other than the effort one localizes only
/// when the message is exactly the unsupported-parameter template naming the
/// same parameter `error.param` names. Each row breaks that one condition.
///
/// Mutation checks: accept the template whatever parameter it names
/// (`templated == param` -> `true`) -> red on "template names another
/// parameter"; read `error.param` with the code alone (drop the template
/// requirement) -> red on "code without the template".
#[test]
fn a_responses_member_localizes_only_by_the_template_naming_its_param() {
    let body = |message: &str, param: Option<&str>| {
        routectl_core::UpstreamBody::new(
            serde_json::json!({"error": {
                "code": "unsupported_parameter",
                "message": message,
                "param": param,
                "type": "invalid_request_error",
            }})
            .to_string(),
        )
    };
    let template =
        |name: &str| format!("Unsupported parameter: '{name}' is not supported with this model.");
    let control = body(&template("top_p"), Some("top_p"));
    assert_eq!(
        super::refused_member(
            OPENAI_RESPONSES,
            crate::router::field_repair::direct_egress(OPENAI_RESPONSES),
            400,
            control.parsed()
        )
        .as_ref()
        .map(segments),
        Some(vec!["top_p"]),
        "control: the template naming its own param localizes",
    );
    let rows = [
        (
            "template names another parameter",
            body(&template("temperature"), Some("top_p")),
        ),
        (
            "code without the template",
            body("top_p is not available here", Some("top_p")),
        ),
        ("template without a param", body(&template("top_p"), None)),
        (
            "template missing its closing period",
            body(
                "Unsupported parameter: 'top_p' is not supported with this model",
                Some("top_p"),
            ),
        ),
    ];
    for (name, body) in rows {
        assert_eq!(
            super::rejected_wire_path(
                OPENAI_RESPONSES,
                crate::router::field_repair::direct_egress(OPENAI_RESPONSES),
                400,
                body.parsed()
            ),
            None,
            "{name}",
        );
    }
}

/// A located Responses refusal of any member but the effort field is never
/// laid to a routectl edit: the declared-edit revert and its warning act on
/// it nowhere. The effort field there, and the same member refusal on
/// openai-compat, still may be.
///
/// Mutation check: set `may_name_an_edit` to `true` for every kind in
/// `rejected_wire_path` -> red on the Responses member row.
#[test]
fn only_the_effort_field_of_a_responses_refusal_may_name_a_routectl_edit() {
    let (status, member) = responses_fixture("unsupported-parameter-top-p-mantle");
    let (effort_status, effort) = responses_fixture("reasoning-effort-minimal-unsupported-mantle");
    let rows = [
        ("responses member", OPENAI_RESPONSES, status, &member, false),
        (
            "responses effort",
            OPENAI_RESPONSES,
            effort_status,
            &effort,
            true,
        ),
        ("compat member", OPENAI_COMPAT, status, &member, true),
    ];
    for (name, kind, status, body, may) in rows {
        let located = super::rejected_wire_path(
            kind,
            crate::router::field_repair::direct_egress(kind),
            status,
            body.parsed(),
        )
        .unwrap_or_else(|| panic!("{name}: premise, the path is located"));

        assert_eq!(located.may_name_an_edit, may, "{name}");
    }
}
