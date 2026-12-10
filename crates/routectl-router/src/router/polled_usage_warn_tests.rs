//! A refused poll's `quota_observation_rejected` WARN says why the body was
//! refused (variant, member path, top-level member names and types) and
//! never carries a value from the body.

use std::time::Duration;

use routectl_testkit::CapturedEvent;

use super::{ACCOUNT, anthropic_running, rfc3339_in, router};
use crate::quota::usage_body::UsageVendor;

const EVENT: &str = "quota_observation_rejected";
const DETAIL_FIELDS: [&str; 4] = [
    "body_error",
    "body_member",
    "body_members",
    "body_members_omitted",
];

/// The one rejection WARN a single refused poll of `body` writes.
fn refusal_warn(vendor: UsageVendor, body: &[u8]) -> CapturedEvent {
    let router = router();
    let generation = router.acquire_credential_generation(ACCOUNT);
    let events = routectl_testkit::capture_events(|| {
        let result = router.observe_polled_usage(ACCOUNT, vendor, body, generation);
        assert!(result.is_err(), "a refused body: {result:?}");
    });
    let mut warns: Vec<_> = events
        .into_iter()
        .filter(|e| e.field("event") == Some(EVENT))
        .collect();
    assert_eq!(warns.len(), 1, "one {EVENT} line: {warns:?}");
    warns.remove(0)
}

fn detail(event: &CapturedEvent) -> [Option<&str>; 4] {
    DETAIL_FIELDS.map(|name| event.field(name))
}

#[test]
fn a_refused_body_names_the_variant_the_member_and_the_typed_top_level_members() {
    let rows: [(&str, UsageVendor, &str, [Option<&str>; 4]); 7] = [
        (
            "array under a scoped weekly",
            UsageVendor::Anthropic,
            r#"{"five_hour": null, "seven_day": null, "seven_day_breakdown": [{"model": "opus"}]}"#,
            [
                Some("wrong_type"),
                Some("seven_day_breakdown"),
                Some("five_hour:null,seven_day:null,seven_day_breakdown:array"),
                Some("0"),
            ],
        ),
        (
            "scoped window missing its reset",
            UsageVendor::Anthropic,
            r#"{"five_hour": null, "seven_day": null, "seven_day_sonnet": {"utilization": 5}, "plan": "max"}"#,
            [
                Some("missing_member"),
                Some("seven_day_sonnet.resets_at"),
                Some("five_hour:null,plan:string,seven_day:null,seven_day_sonnet:object"),
                Some("0"),
            ],
        ),
        (
            "required weekly is a non-window object",
            UsageVendor::Anthropic,
            r#"{"five_hour": null, "seven_day": {}}"#,
            [
                Some("missing_member"),
                Some("seven_day.utilization"),
                Some("five_hour:null,seven_day:object"),
                Some("0"),
            ],
        ),
        (
            "required member absent",
            UsageVendor::Anthropic,
            r#"{"five_hour": null, "limits": []}"#,
            [
                Some("missing_member"),
                Some("seven_day"),
                Some("five_hour:null,limits:array"),
                Some("0"),
            ],
        ),
        (
            "codex window absent",
            UsageVendor::Codex,
            r#"{"rate_limit": {"secondary_window": null}, "plan_type": "plus"}"#,
            [
                Some("missing_member"),
                Some("rate_limit.primary_window"),
                Some("plan_type:string,rate_limit:object"),
                Some("0"),
            ],
        ),
        (
            "not json",
            UsageVendor::Anthropic,
            "<html>sign in</html>",
            [Some("not_json"), None, None, None],
        ),
        (
            "top level is an array",
            UsageVendor::Anthropic,
            "[]",
            [Some("wrong_type"), None, None, None],
        ),
    ];
    for (name, vendor, body, expected) in rows {
        let warn = refusal_warn(vendor, body.as_bytes());

        assert_eq!(warn.field("reason"), Some("MalformedBody"), "row: {name}");
        assert_eq!(detail(&warn), expected, "row: {name}");
    }
}

#[test]
fn a_window_model_refusal_is_named_window_with_its_reason_and_member() {
    let body = format!(
        r#"{{"five_hour": {{"utilization": 3, "resets_at": null}}, "seven_day": {{"utilization": 1, "resets_at": "{}"}}}}"#,
        rfc3339_in(Duration::from_hours(48))
    );

    let warn = refusal_warn(UsageVendor::Anthropic, body.as_bytes());

    assert_eq!(warn.field("reason"), Some("InvalidStarted"));
    assert_eq!(
        detail(&warn),
        [
            Some("window"),
            Some("five_hour"),
            Some("five_hour:object,seven_day:object"),
            Some("0"),
        ]
    );
}

#[test]
fn no_value_from_a_refused_body_reaches_the_warn() {
    let sentinels = ["SENTINEL-sk-ant-value", "77.123", "2031-01-02T03:04:05Z"];
    let body = r#"{
      "five_hour": null,
      "seven_day": {"utilization": 77.123, "resets_at": "SENTINEL-sk-ant-value"},
      "extra_usage": {"monthly_limit": 77.123, "note": "SENTINEL-sk-ant-value"},
      "expires_at": "2031-01-02T03:04:05Z",
      "token": "SENTINEL-sk-ant-value"
    }"#;

    let warn = refusal_warn(UsageVendor::Anthropic, body.as_bytes());

    assert_eq!(
        detail(&warn),
        [
            Some("invalid_timestamp"),
            Some("seven_day.resets_at"),
            Some(
                "expires_at:string,extra_usage:object,five_hour:null,seven_day:object,token:string"
            ),
            Some("0"),
        ],
        "the fixture reaches the refusal it plants values around"
    );
    for (field, value) in &warn.fields {
        for sentinel in sentinels {
            assert!(
                !value.contains(sentinel),
                "{field}={value:?} carries {sentinel}"
            );
        }
    }
    for sentinel in sentinels {
        assert!(
            !warn.message.contains(sentinel),
            "message carries {sentinel}"
        );
    }
}

#[test]
fn a_hostile_member_name_reaches_the_warn_only_as_question_marks() {
    let body = r#"{"five_hour": null, "seven_day": null, "seven_day_\u001b[31m\n,a:b.c=d e\u00e9body_error=x": 5}"#;
    let expected_name = "seven_day_??31m??a?b?c?d?e?body_error?x";

    let warn = refusal_warn(UsageVendor::Anthropic, body.as_bytes());

    assert_eq!(warn.field("body_member"), Some(expected_name));
    assert_eq!(
        warn.field("body_members"),
        Some(format!("five_hour:null,seven_day:null,{expected_name}:number").as_str())
    );
    let body_error_fields = warn
        .fields
        .iter()
        .filter(|(k, _)| k == "body_error")
        .count();
    assert_eq!(body_error_fields, 1);
}

#[test]
fn an_oversized_name_is_cut_and_a_long_member_list_is_capped() {
    let long_name = "b".repeat(1_000);
    let extra: Vec<String> = (0..40).map(|i| format!(r#""m{i:02}": null"#)).collect();
    let body = format!(
        r#"{{"{long_name}": null, "five_hour": null, "seven_day": null, "seven_day_x": 5, {}}}"#,
        extra.join(", ")
    );

    let warn = refusal_warn(UsageVendor::Anthropic, body.as_bytes());

    let listed = warn.field("body_members").expect("a member list");
    let names: Vec<&str> = listed.split(',').collect();
    assert_eq!(names.len(), 32);
    assert_eq!(names[0], format!("{}~:null", "b".repeat(64)));
    assert_eq!(names[1], "five_hour:null");
    assert_eq!(names[31], "m29:null");
    assert_eq!(warn.field("body_members_omitted"), Some("12"));
}

#[test]
fn a_meter_refusal_warn_carries_no_body_detail() {
    let router = router();
    let generation = router.acquire_credential_generation(ACCOUNT);
    let resets_at = rfc3339_in(Duration::from_hours(2));
    router
        .observe_polled_usage(
            ACCOUNT,
            UsageVendor::Anthropic,
            &anthropic_running(50, &resets_at),
            generation,
        )
        .expect("accepted");

    let events = routectl_testkit::capture_events(|| {
        let result = router.observe_polled_usage(
            ACCOUNT,
            UsageVendor::Anthropic,
            &anthropic_running(10, &resets_at),
            generation,
        );
        assert!(result.is_err(), "a contradicting body: {result:?}");
    });

    let warns: Vec<_> = events
        .iter()
        .filter(|e| e.field("event") == Some(EVENT))
        .collect();
    let [warn] = warns.as_slice() else {
        panic!("one {EVENT} line: {events:?}");
    };
    assert_eq!(warn.field("reason"), Some("Contradictory"));
    assert_eq!(detail(warn), [None; 4]);
}
