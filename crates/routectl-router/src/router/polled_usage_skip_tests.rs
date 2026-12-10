//! An accepted Anthropic poll that skipped a `seven_day_<x>` member under the
//! non-window rule says so: one `usage_body_member_skipped` INFO per distinct
//! sanitized member name per store, naming the member and its own inner
//! member names with their JSON types, never a value.

use std::time::Duration;

use routectl_testkit::CapturedEvent;

use super::{ACCOUNT, rfc3339_in, router};
use crate::quota::usage_body::UsageVendor;

const EVENT: &str = "usage_body_member_skipped";
const DETAIL_FIELDS: [&str; 4] = ["vendor", "member", "members", "members_omitted"];

/// An Anthropic body with running 5-hour and weekly windows plus `extra`, one
/// or more raw `"name": value` pairs.
fn anthropic_with(extra: &str) -> Vec<u8> {
    format!(
        r#"{{"five_hour": {{"utilization": 42, "resets_at": "{}"}}, "seven_day": {{"utilization": 17, "resets_at": "{}"}}, {extra}}}"#,
        rfc3339_in(Duration::from_hours(2)),
        rfc3339_in(Duration::from_hours(48)),
    )
    .into_bytes()
}

/// Poll `body` once on `router`, expect it accepted, and return the skip
/// lines it wrote.
fn poll_skip_lines(router: &super::super::Router, body: &[u8]) -> Vec<CapturedEvent> {
    let generation = router.acquire_credential_generation(ACCOUNT);
    routectl_testkit::capture_events(|| {
        let result = router.observe_polled_usage(ACCOUNT, UsageVendor::Anthropic, body, generation);
        assert!(result.is_ok(), "an accepted body: {result:?}");
    })
    .into_iter()
    .filter(|event| event.field("event") == Some(EVENT))
    .collect()
}

fn detail(event: &CapturedEvent) -> [Option<&str>; 4] {
    DETAIL_FIELDS.map(|name| event.field(name))
}

#[test]
fn a_skipped_member_is_logged_with_its_sanitized_name_and_typed_inner_members() {
    let long_inner = "c".repeat(1_000);
    let many_inner: Vec<String> = (0..40).map(|i| format!(r#""m{i:02}": null"#)).collect();
    let many_listed: Vec<String> = (0..32).map(|i| format!("m{i:02}:null")).collect();
    let rows: [(&str, String, [Option<String>; 4]); 4] = [
        (
            "breakdown object holding rows",
            r#""seven_day_breakdown": {"rows": [], "total": 3, "label": "x", "on": true, "next": null, "sub": {}}"#.into(),
            [
                Some("anthropic".into()),
                Some("seven_day_breakdown".into()),
                Some("label:string,next:null,on:boolean,rows:array,sub:object,total:number".into()),
                Some("0".into()),
            ],
        ),
        (
            "empty object",
            r#""seven_day_empty": {}"#.into(),
            [
                Some("anthropic".into()),
                Some("seven_day_empty".into()),
                Some(String::new()),
                Some("0".into()),
            ],
        ),
        (
            "hostile member and inner names",
            r#""seven_day_\u001b[31m\n,a:b.c=d e\u00e9": {"x\u001b,members=y:z": 1}"#.into(),
            [
                Some("anthropic".into()),
                Some("seven_day_??31m??a?b?c?d?e?".into()),
                Some("x??members?y?z:number".into()),
                Some("0".into()),
            ],
        ),
        (
            "oversized inner name and inner list",
            format!(
                r#""seven_day_wide": {{"{long_inner}": null, {}}}"#,
                many_inner.join(", ")
            ),
            [
                Some("anthropic".into()),
                Some("seven_day_wide".into()),
                Some(format!(
                    "{}~:null,{}",
                    "c".repeat(64),
                    many_listed[..31].join(",")
                )),
                Some("9".into()),
            ],
        ),
    ];
    for (name, extra, expected) in rows {
        let router = router();

        let lines = poll_skip_lines(&router, &anthropic_with(&extra));

        let [line] = lines.as_slice() else {
            panic!("row: {name}: one {EVENT} line: {lines:?}");
        };
        assert_eq!(
            detail(line),
            expected.each_ref().map(Option::as_deref),
            "row: {name}"
        );
    }
}

#[test]
fn a_skipped_member_name_is_logged_once_and_a_new_name_again() {
    let router = router();
    let breakdown = anthropic_with(r#""seven_day_breakdown": {"rows": []}"#);
    let other = anthropic_with(r#""seven_day_report": {"total": 1}"#);

    let first = poll_skip_lines(&router, &breakdown);
    let repeat = poll_skip_lines(&router, &breakdown);
    let new_name = poll_skip_lines(&router, &other);

    assert_eq!(first.len(), 1, "the first skip logs: {first:?}");
    assert!(
        repeat.is_empty(),
        "a repeated name stays silent: {repeat:?}"
    );
    let [line] = new_name.as_slice() else {
        panic!("a new name logs once: {new_name:?}");
    };
    assert_eq!(line.field("member"), Some("seven_day_report"));
}

#[test]
fn concurrent_polls_skipping_one_member_write_one_line() {
    const THREADS: usize = 32;
    let router = router();
    let body = anthropic_with(r#""seven_day_racing": {"rows": []}"#);
    let barrier = std::sync::Barrier::new(THREADS);

    let lines: usize = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                scope.spawn(|| {
                    let generation = router.acquire_credential_generation(ACCOUNT);
                    routectl_testkit::capture_events(|| {
                        barrier.wait();
                        let _ = router.observe_polled_usage(
                            ACCOUNT,
                            UsageVendor::Anthropic,
                            &body,
                            generation,
                        );
                    })
                    .iter()
                    .filter(|event| event.field("event") == Some(EVENT))
                    .count()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a polling thread"))
            .sum()
    });

    assert_eq!(lines, 1);
}

#[test]
fn no_value_from_a_skipped_member_reaches_the_line() {
    let sentinels = ["SENTINEL-sk-ant-value", "77.123", "2031-01-02T03:04:05Z"];
    let body = anthropic_with(
        r#""seven_day_breakdown": {"note": "SENTINEL-sk-ant-value", "percent": 77.123, "at": "2031-01-02T03:04:05Z", "rows": [{"token": "SENTINEL-sk-ant-value"}]}"#,
    );
    let router = router();

    let lines = poll_skip_lines(&router, &body);

    let [line] = lines.as_slice() else {
        panic!("one {EVENT} line: {lines:?}");
    };
    assert_eq!(
        line.field("members"),
        Some("at:string,note:string,percent:number,rows:array"),
        "the fixture reaches the skip it plants values around"
    );
    for (field, value) in &line.fields {
        for sentinel in sentinels {
            assert!(
                !value.contains(sentinel),
                "{field}={value:?} carries {sentinel}"
            );
        }
    }
    for sentinel in sentinels {
        assert!(
            !line.message.contains(sentinel),
            "message carries {sentinel}"
        );
    }
}

#[test]
fn a_scoped_window_renamed_inside_is_dropped_from_the_report_and_logged() {
    let router = router();
    let generation = router.acquire_credential_generation(ACCOUNT);
    let body = anthropic_with(&format!(
        r#""seven_day_opus": {{"used_pct": 98, "reset": "{}"}}"#,
        rfc3339_in(Duration::from_hours(48))
    ));

    let mut accepted = None;
    let events = routectl_testkit::capture_events(|| {
        accepted =
            Some(router.observe_polled_usage(ACCOUNT, UsageVendor::Anthropic, &body, generation));
    });

    let accepted = accepted
        .expect("the poll ran")
        .expect("the body is accepted as complete");
    let windows: Vec<(u64, Option<&str>)> = accepted
        .windows
        .iter()
        .map(|w| (w.length_secs, w.scope.as_deref()))
        .collect();
    assert_eq!(windows, vec![(18_000, None), (604_800, None)]);
    let lines: Vec<_> = events
        .iter()
        .filter(|event| event.field("event") == Some(EVENT))
        .collect();
    let [line] = lines.as_slice() else {
        panic!("one {EVENT} line: {events:?}");
    };
    assert_eq!(
        detail(line),
        [
            Some("anthropic"),
            Some("seven_day_opus"),
            Some("reset:string,used_pct:number"),
            Some("0"),
        ]
    );
}
