//! How often one reply logs a wrong shape it was not refused for.

use super::*;

fn reasons(events: &[(&str, ReplyDefect)]) -> Vec<String> {
    let lines = routectl_testkit::capture_events(|| {
        let mut tolerated = ToleratedDefects::default();
        for (event_type, defect) in events {
            tolerated.warn("p", event_type, defect);
        }
    });
    lines
        .iter()
        .map(|line| {
            let field = |name| line.field(name).expect("a field");
            format!("{} {}", field("event_type"), field("reason"))
        })
        .collect()
}

#[test]
fn a_defect_is_logged_once_per_event_type_and_reason() {
    let (a, b) = (
        || ReplyDefect::at("a", "missing"),
        || ReplyDefect::at("b", "missing"),
    );

    let logged = reasons(&[("x", a()), ("x", a()), ("x", b()), ("y", a()), ("x", b())]);

    assert_eq!(logged, ["x a: missing", "x b: missing", "y a: missing"]);
}

#[test]
fn a_reply_of_ever_new_defects_logs_a_bounded_number() {
    let events: Vec<_> = (0..500)
        .map(|n| ("x", ReplyDefect::whole("bad").within(&format!("m{n}"))))
        .collect();

    assert_eq!(reasons(&events).len(), MAX_TOLERATED_LINES);
}
